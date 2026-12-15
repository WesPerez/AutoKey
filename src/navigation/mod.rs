mod arrows;
mod collection;
mod follow;
pub(crate) use follow::Continuation;
use follow::Tasks;
mod plan;
mod registration;
mod samples;
mod tracking;
mod ui;
mod vision;
#[cfg(not(test))]
use crate::workflow::platform;
use crate::{
    direction as keys,
    output_gate::OutputGate,
    window::{BindingSnapshot, WindowBinding},
};
use anyhow::{bail, ensure, Context, Result};
use parking_lot::Mutex;
use plan::Move;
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
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(default)]
struct Options {
    idle: u64,
    moving: u64,
    tap: u64,
    timeout: u64,
    virtual_key: bool,
    jump: Option<u16>,
    collect: Option<u16>,
    arrow_timeout: u64,
    arrow_gap: u64,
    follow: Option<u64>,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            idle: 200,
            moving: 40,
            tap: 55,
            timeout: 4000,
            virtual_key: false,
            jump: Some(keys::JUMP),
            collect: None,
            arrow_timeout: 4000,
            arrow_gap: 85,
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
        self.arrow_gap = self.arrow_gap.clamp(35, 1000);
        self.jump = self.jump.filter(|&k| keys::action_key(k));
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

fn preview_status(s: &Scene, can_jump: bool) -> &'static str {
    if s.ambiguous {
        "多个候选，暂停判断"
    } else if s.player.is_none() {
        "等待黄点"
    } else if s.goal.is_none() {
        "等待紫点"
    } else if let Some((landing, path)) = s.preview_with_jump(&[], can_jump) {
        match (landing, path.is_empty()) {
            (Some(_), _) => "已预估落点与路线，需等落稳",
            (None, true) => "已在目标附近",
            (None, false) => "已找到路线",
        }
    } else if !can_jump && s.preview_with_jump(&[], true).is_some() {
        "路线需要跳跃键"
    } else {
        "未找到连通路线"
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
    escape: u64,
    state: Arc<Mutex<State>>,
    vision: Vision,
    roi: Option<Rect>,
    last_preview: Option<Instant>,
    step_px: Option<f32>,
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
fn near(a: Point, b: Point) -> bool {
    (a.0 - b.0).abs() <= 5 && (a.1 - b.1).abs() <= 4
}
fn landed(m: Move, p: Point) -> bool {
    (p.1 - m.to.1).abs() <= 3 && (p.0 - m.to.0).abs() <= 6
}
// Track the last level-ground press separately from jumps, climbs and drops.
// Re-read a stationary frame before sending another key. Some clients publish
// a new marker position a frame later than the key-up.
struct Walk {
    from: Point,
    action: Move,
    ms: u64,
    reviewed: bool,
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
impl Walk {
    fn stationary(&self, p: Point) -> bool {
        p.0 == self.from.0 && p.1.abs_diff(self.from.1) <= 1
    }
    fn retry_ms(&self, next: Move) -> Option<u64> {
        (self.action.key == next.key && !next.drop && near(self.action.to, next.to))
            .then(|| (self.ms + self.ms.div_ceil(2)).min(120))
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
            !self.cancel.load(Ordering::Acquire)
                && self.gate.navigation_epoch() == self.epoch
                && self.escape == crate::hook::escape_epoch()
                && (cfg!(test) || !crate::hook::key_is_down(27)),
            "已停止寻路"
        );
        ensure!(self.binding.is_current(&self.snap), "绑定已变化，已停止");
        ensure!(
            !active || keys::focused(self.snap.target()),
            "目标失去焦点，已停止"
        );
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
        let result = self.read_frame(preview);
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
            || region.is_none()
            || self
                .last_preview
                .is_none_or(|at| at.elapsed() >= Duration::from_millis(250));
        let display = refresh.then(|| map_preview(&image, s.frame));
        let mut state = self.state.lock();
        state.elapsed = elapsed.as_secs_f32() * 1000.0;
        if let Some(display) = display {
            state.preview = Some(display);
            self.last_preview = Some(Instant::now());
        }
        if let Some([a, b, _, _]) = region {
            s.frame[0] += a;
            s.frame[1] += b;
        }
        if let Some(track) = &mut self.target {
            let observed = s.goal;
            track.observe(&mut s, Instant::now());
            if s.tracked
                && state
                    .scene
                    .as_ref()
                    .is_none_or(|old| !old.tracked || old.player != s.player)
            {
                self.event(
                    "nav_overlap",
                    format!(
                        "player={:?} observed={observed:?} locked={:?}",
                        s.player, s.goal
                    ),
                );
            }
        }
        self.roi = (!s.ambiguous
            && !s.terrain.shelves.is_empty()
            && (s.terrain.anchored || s.player.is_some()))
        .then_some(s.frame);
        let resized = region != self.roi;
        let changed = state.scene.as_ref().is_none_or(|old| {
            old.player != s.player
                || old.goal != s.goal
                || old.ambiguous != s.ambiguous
                || old.tracked != s.tracked
        });
        if resized || changed || self.frames.is_multiple_of(25) {
            self.event(
                "nav_frame",
                format!(
                    "roi={:?} capture_us={} vision_us={vision_us} player={:?} goal={:?} tracked={} ambiguous={} anchored={} shelves={} ropes={}",
                    s.frame, grabbed.as_micros(), s.player, s.goal, s.tracked, s.ambiguous,
                    s.terrain.anchored, s.terrain.shelves.len(), s.terrain.ropes.len()
                ),
            );
        }
        if resized
            || state
                .scene
                .as_ref()
                .is_some_and(|old| !s.terrain.consistent_with(&old.terrain))
        {
            self.event("nav_map", format!("{:?}", s.terrain));
        }
        state.scene = Some(s.clone());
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
                "等待其他按键释放超时"
            );
            self.wait(15, true)?;
        }
    }
    fn run(&mut self, preview: bool) -> Result<String> {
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
        if preview {
            let s = self
                .read(true)?
                .context("找不到完整地图，请保持左上角可见")?;
            self.event(
                "nav_plan",
                format!("preview={:?}", s.preview_with_jump(&[], can_jump)),
            );
            return Ok(format!(
                "{} · 仅预览，未发送按键",
                preview_status(&s, can_jump)
            ));
        }
        let follow = self.tasks.selected(self.options)?;
        self.status("请切到绑定窗口，等待紫点出现");
        let mut confirmed = None;
        let mut lease = None;
        let mut stuck = 0;
        let mut previous: Option<Point> = None;
        let mut walk: Option<Walk> = None;
        let mut stride_ms = self.options.tap;
        let mut floating_since = None;
        let mut last_plan = None;
        let mut since = None;
        let mut visited = std::collections::HashMap::new();
        let mut failures = Vec::new();
        let mut locked = None;
        let mut candidate = None;
        loop {
            let active = lease.is_some();
            ensure!(
                since.is_none_or(|v: Instant| v.elapsed() < Duration::from_secs(90)),
                "本轮超时，已停止"
            );
            self.check(active)?;
            if !keys::focused(self.snap.target()) {
                ensure!(!active, "目标失去焦点，已停止");
                candidate = None;
                confirmed = None;
                self.status("请切到绑定窗口，等待紫点出现");
                self.wait(self.options.idle, false)?;
                continue;
            }
            let scene = self.read(false)?;
            let Some((s, (p, q))) = scene.as_ref().and_then(|s| Some((s, s.pair()?))) else {
                if active {
                    if scene.as_ref().is_some_and(|s| {
                        !s.ambiguous
                            && s.goal.is_none()
                            && s.player.zip(confirmed).is_some_and(|(a, b)| near(a, b))
                    }) {
                        bail!("黄点已接近目标，紫点被遮挡或消失，已停止，未确认到达")
                    }
                    bail!("画面或目标消失，已松键")
                }
                self.status(match scene {
                    None => "未定位地图，请保持左上区域可见",
                    Some(s) if s.ambiguous => "候选不唯一，等待清晰画面",
                    Some(s) if s.player.is_none() => "等待黄点",
                    _ => "等待紫点出现",
                });
                candidate = None;
                confirmed = None;
                self.wait(self.options.idle, false)?;
                continue;
            };
            if confirmed.is_none_or(|old| !near(old, q)) {
                ensure!(!active, "紫点变化，已停止");
                candidate = None;
                confirmed = Some(q);
                self.status("确认紫点");
                self.wait(self.options.moving, false)?;
                continue;
            }
            if let Some((frame, ref terrain)) = locked {
                ensure!(
                    s.frame == frame && s.terrain.consistent_with(terrain),
                    "地图位置、尺寸或地标改变，已停止"
                );
            }
            if s.terrain.on(p).is_none() {
                candidate = None;
                if floating_since.is_none() {
                    self.event(
                        "nav_airborne",
                        format!(
                            "observed={p:?} prediction={:?}",
                            s.preview_with_jump(&failures, can_jump)
                        ),
                    );
                }
                let start = floating_since.get_or_insert_with(Instant::now);
                ensure!(
                    !active || start.elapsed() < Duration::from_millis(1500),
                    "未确认落脚点，已停止"
                );
                self.status("等待黄点落到平台");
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
            let Some(route) = s.plan_with_jump(&failures, can_jump) else {
                ensure!(
                    can_jump || s.plan(&failures).is_none(),
                    "路线需要抓绳，请先设置跳跃键"
                );
                if active {
                    bail!("路线中断，已停止")
                }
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
                self.status("两点已找到，等待可通行路线");
                self.wait(self.options.idle, false)?;
                continue;
            };
            let Some(&m) = route.first() else {
                // Starting on the target is valid. Take ownership before the
                // final check so an intervening task cannot move the player.
                if !active && self.options.collect.is_some() {
                    locked = Some((s.frame, s.terrain.clone()));
                    lease = Some(self.acquire()?);
                    since = Some(Instant::now());
                    continue;
                }
                self.wait(self.options.moving, active)?;
                let review = self.read(true)?;
                let Some((fresh, (player, goal))) = review.as_ref().and_then(|v| {
                    let pair = v.pair()?;
                    (v.frame == s.frame && v.terrain.consistent_with(&s.terrain) && near(pair.1, q))
                        .then_some((v, pair))
                }) else {
                    ensure!(!active, "到达复核时地图或目标已变化，已停止，未采集");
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
                    let Some(collect) = self.options.collect else {
                        return Ok("已到达紫点，已松键".into());
                    };
                    ensure!(
                        self.tasks.selected(self.options)? == follow,
                        "后续任务已修改，请重新确认"
                    );
                    self.collect(collect)?;
                    drop(lease);
                    if let Some(task) = follow {
                        return self.follow(task);
                    }
                    return Ok("已到达紫点，已发送采集键和四个方向".into());
                }
                continue;
            };
            if !active {
                if candidate.take().is_none_or(
                    |(frame, old, prev, ref terrain): (Rect, Move, Point, plan::Terrain)| {
                        frame != s.frame
                            || !s.terrain.consistent_with(terrain)
                            || old.key != m.key
                            || old.drop != m.drop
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
                since = Some(Instant::now());
                continue;
            }
            if let Some(last) = &mut walk {
                if !last.reviewed && last.stationary(p) {
                    last.reviewed = true;
                    self.event(
                        "nav_motion",
                        format!(
                            "stationary={p:?} tap_ms={} recheck_ms={}",
                            last.ms, self.options.moving
                        ),
                    );
                    self.wait(self.options.moving, true)?;
                    continue;
                }
            }
            let mut retry = None;
            if let Some(last) = walk.take() {
                let delta = p.0 - last.from.0;
                let dx = delta.abs();
                if last.stationary(p) {
                    retry = last.retry_ms(m);
                } else if (1..=48).contains(&dx)
                    && (delta > 0) == (last.action.key == keys::RIGHT)
                    && (p.1 - last.from.1).abs() <= 4
                {
                    // Learn a longer effective pulse for this run only. Always
                    // keep the distance estimate normalized to the user's base.
                    if last.ms > stride_ms {
                        stride_ms = last.ms;
                        self.event("nav_motion", format!("effective_ms={stride_ms} dx={delta}"));
                    }
                    if s.terrain.dark {
                        let estimate = dx as f32 * self.options.tap as f32 / last.ms as f32;
                        self.step_px = Some(
                            self.step_px
                                .map_or(estimate, |prior| prior * 0.5 + estimate * 0.5),
                        );
                    }
                }
            }
            stuck = if previous == Some(p) || retry.is_some() {
                stuck + 1
            } else {
                0
            };
            ensure!(stuck < 3, "连续三次无位移，请检查方向键或步长");
            if last_plan != Some(m) {
                self.event(
                    "nav_plan",
                    format!(
                        "route={route:?} attempts={} step_px={:?} ropes={:?}",
                        failures.len(),
                        self.step_px,
                        s.terrain.ropes
                    ),
                );
                last_plan = Some(m);
            }
            let count = visited.entry((p, m.key)).or_insert(0);
            *count += 1;
            ensure!(*count <= 4, "重复经过同一位置，已停止");
            previous = Some(p);
            self.state.lock().steps += 1;
            let start = Instant::now();
            let mut tap = self.options.tap;
            if matches!(m.key, keys::LEFT | keys::RIGHT) {
                tap = stride_ms;
                if let Some(dx) = self.step_px {
                    let limit = if m.drop { tap.max(160) } else { tap };
                    tap = ((self.options.tap as f32 * (m.to.0 - p.0).abs() as f32 / dx).round()
                        as u64)
                        .clamp(20, limit);
                }
                if !m.drop {
                    if let Some(ms) = retry {
                        tap = tap.max(ms);
                        self.event(
                            "nav_motion",
                            format!("retry={stuck} from={p:?} next={m:?} tap_ms={tap}"),
                        );
                    }
                    walk = Some(Walk {
                        from: p,
                        action: m,
                        ms: tap,
                        reviewed: false,
                    });
                }
            }
            if self.target.is_none() {
                self.target = tracking::Target::begin(s, confirmed.unwrap_or(q), p);
            }
            let outcome = self.act(m, p, q, s, tap);
            self.event(
                "nav_step",
                format!(
                    "step={} from={p:?} goal={q:?} next={m:?} duration_ms={} outcome={outcome:?}",
                    self.state.lock().steps,
                    start.elapsed().as_millis()
                ),
            );
            if !outcome? {
                failures.push(m);
                self.state.lock().failures = failures.clone();
                let alt = self
                    .state
                    .lock()
                    .scene
                    .as_ref()
                    .and_then(|obs| obs.plan_with_jump(&failures, can_jump));
                self.event(
                    "nav_replan",
                    format!(
                        "rejected={m:?} failures={} alternative={alt:?}",
                        failures.len()
                    ),
                );
                ensure!(
                    failures.len() < 8 && alt.is_some(),
                    "可用通道尝试完毕，已停止"
                );
                self.status("移动未成功，重新规划");
                self.wait(self.options.moving, true)?;
            }
        }
    }
    fn act(&mut self, m: Move, p: Point, q: Point, scene: &Scene, tap: u64) -> Result<bool> {
        let mut held = Held::new();
        self.event(
            "nav_key",
            format!("owner={} move={m:?} tap_ms={tap}", held.owner),
        );
        let vertical = matches!(m.key, keys::UP | keys::DOWN);
        self.status(match m.key {
            keys::UP => "跳起抓绳 · 持续按住 ↑",
            keys::DOWN => "沿绳下降 · 持续按住 ↓",
            _ if m.drop => "走到缺口，等待落地",
            keys::LEFT => "向左移动",
            _ => "向右移动",
        });
        if m.key == keys::UP {
            let retry = self
                .state
                .lock()
                .failures
                .iter()
                .any(|old| old.key == m.key && near(old.to, m.to));
            held.press(self, self.options.jump.context("未设置跳跃键")?)?;
            self.wait(if retry { 70 } else { 38 }, true)?;
        }
        held.press(self, m.key)?;
        let start = Instant::now();
        if m.key == keys::UP {
            self.wait(35, true)?;
            held.release(self.options.jump.context("未设置跳跃键")?)?;
        }
        if !vertical {
            self.wait(tap, true)?;
            held.release(m.key)?;
            if !m.drop {
                self.wait(self.options.moving, true)?;
                return Ok(true);
            }
        }
        // Keep the arrow down across observations. A point near the next floor
        // during a jump is not proof of landing.
        let mut landing: Option<Landing> = None;
        let mut previous = p;
        let mut last = p;
        let mut progress = Instant::now();
        loop {
            let tick = Instant::now();
            self.wait(self.options.moving, true)?;
            let s = self.read(false)?.context("移动时地图丢失，已松键")?;
            let (now, goal) = s.pair().context("移动时标记丢失，已松键")?;
            ensure!(
                near(q, goal)
                    && scene.frame == s.frame
                    && s.terrain.consistent_with(&scene.terrain),
                "目标或地图改变，已松键"
            );
            ensure!(
                tick.elapsed() < Duration::from_millis(500),
                "识图过慢，已停止"
            );
            if start.elapsed() >= Duration::from_millis(self.options.timeout)
                || progress.elapsed() >= Duration::from_millis(950)
            {
                if vertical {
                    held.release(m.key)?;
                }
                self.event(
                    "nav_stall",
                    format!(
                        "from={p:?} observed={now:?} expected={m:?} progress_age_ms={}",
                        progress.elapsed().as_millis()
                    ),
                );
                ensure!(
                    scene.terrain.on(p) == scene.terrain.on(now),
                    "未能确认落脚点，已松键"
                );
                return Ok(false);
            }
            if (now.1 - last.1).abs() >= 2 {
                last = now;
                progress = Instant::now()
            }
            let support = scene.terrain.on(now);
            let expected = landed(m, now) || (m.drop && support.is_some() && now.1 > p.1 + 9);
            let observed_at = Instant::now();
            if expected && support.is_some() && (previous.0 - now.0).abs() <= 2 {
                if let Some(check) = &mut landing {
                    check.observe(now.1, m.key == keys::UP, observed_at);
                } else {
                    landing = Some(Landing::at(now.1, observed_at));
                }
            } else {
                landing = None;
            }
            previous = now;
            let minimum = match m.key {
                keys::UP => 320,
                keys::DOWN => 180,
                _ => 120,
            };
            if let Some(stable) = landing.as_ref().filter(|v| {
                v.ready(vertical, observed_at) && start.elapsed() >= Duration::from_millis(minimum)
            }) {
                if vertical {
                    held.release(m.key)?;
                }
                self.event(
                    "nav_land",
                    format!(
                        "observed={now:?} expected={:?} hold_ms={} confirmations={} still_ms={}",
                        m.to,
                        start.elapsed().as_millis(),
                        stable.confirmations,
                        observed_at.duration_since(stable.since).as_millis()
                    ),
                );
                self.wait(self.options.moving, true)?;
                return Ok(true);
            }
        }
    }
}
#[cfg(test)]
mod tests;
