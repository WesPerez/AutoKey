//! Only this layer translates a planned transition into a key sequence.
use super::*;

#[derive(Debug, PartialEq)]
pub(super) enum MoveOutcome {
    Complete,
    Missed(Move),
    Unconfirmed(Move),
}

impl Worker {
    fn jump_down(&self, held: &mut Held, round: &mut RoundInput, movement: Move) -> Result<()> {
        let jump = self.options.jump.context("未设置跳跃键")?;
        self.check(true)?;
        held.press(self, keys::DOWN)?;
        round.recovery_sent(movement);
        self.wait(38, true)?;
        round.check_manual(self.options)?;
        self.check(true)?;
        held.press(self, jump)?;
        self.wait(55, true)?;
        held.release(jump)?;
        held.release(keys::DOWN)
    }

    pub(super) fn act(
        &mut self,
        mut m: Move,
        scene: &Scene,
        tap: u64,
        round: &mut RoundInput,
        lift_context: Option<support::FailedLift>,
    ) -> Result<MoveOutcome> {
        let (p, q) = scene.pair().context(SceneLost("移动前标记丢失"))?;
        round.check_manual(self.options)?;
        let mut held = Held::new();
        self.event(
            "nav_key",
            format!("owner={} move={m:?} tap_ms={tap}", held.owner),
        );
        let key = m.action.key();
        let rising = matches!(m.action, Action::Climb | Action::Ascend | Action::Lift(_));
        self.status(match m.action {
            Action::Lift(_) => "使用绳索 · 确认最高平台落点",
            Action::Climb => "跳起抓绳 · 持续按住 ↑",
            Action::Ascend => "已挂绳 · 沿绳向上脱困",
            Action::Descend => "沿绳下降 · 持续按住 ↓",
            Action::JumpDown => "按住 ↓ 并点跳跃键 · 确认下一层落点",
            Action::Edge(_) => "走到缺口，等待落地",
            Action::Walk(keys::LEFT) => "向左移动",
            Action::Walk(_) => "向右移动",
        });
        match m.action {
            Action::JumpDown => self.jump_down(&mut held, round, m)?,
            Action::Climb => {
                let retry = self
                    .state
                    .lock()
                    .failures
                    .iter()
                    .any(|old| old.same_passage(m));
                let jump = self.options.jump.context("未设置跳跃键")?;
                self.check(true)?;
                held.press(self, jump)?;
                self.wait(if retry { 70 } else { 38 }, true)?;
                round.check_manual(self.options)?;
                self.check(true)?;
                held.press(self, key)?;
                round.recovery_sent(m);
                self.wait(35, true)?;
                held.release(jump)?;
            }
            Action::Descend | Action::Ascend => {
                self.check(true)?;
                held.press(self, key)?;
                round.recovery_sent(m);
            }
            Action::Lift(_) | Action::Walk(_) | Action::Edge(_) => {
                self.check(true)?;
                held.press(self, key)?;
                round.recovery_sent(m);
                if matches!(m.action, Action::Lift(_)) {
                    // Record the guard after the skill key was sent. If the
                    // following wait or map read fails, retry handoff keeps
                    // independent keys stopped.
                    round.failed_lift = Some(
                        lift_context
                            .unwrap_or_else(|| support::FailedLift::from_scene(scene, p, m)),
                    );
                }
                self.wait(
                    if matches!(m.action, Action::Lift(_)) {
                        55
                    } else {
                        tap
                    },
                    true,
                )?;
                held.release(key)?;
                if m.walking() {
                    return Ok(MoveOutcome::Complete);
                }
            }
        }
        let mut start = Instant::now();
        let mut corrected = false;
        let mut rest = None;
        let mut landing: Option<Landing> = None;
        let mut crossing = tracking::Crossing::default();
        let mut previous = p;
        let mut last = p;
        let mut y_range = (p.1, p.1);
        let mut progress = Instant::now();
        let origin = scene.terrain.footing(p);
        let destination = scene.terrain.on(m.to);
        let mut unanchored_frames = 0u8;
        let mut unanchored_since: Option<Instant> = None;
        loop {
            let tick = Instant::now();
            self.wait(self.options.moving, true)?;
            round.check_manual(self.options)?;
            let mut s = self
                .read(if held.keys.is_empty() {
                    MapRead::Moving
                } else {
                    MapRead::Strict
                })?
                .context(SceneLost("移动时地图丢失，已松键"))?;
            round.check_manual(self.options)?;
            if !s.terrain.consistent_with(&scene.terrain)
                && is_transient_unanchored(scene.frame, &scene.terrain, &s, q)
            {
                // Translucent compact minimaps can briefly lose anchored
                // landmark matching while holding a vertical key. Confirm over
                // a short bounded window instead of dropping the player
                // mid-rope, while still aborting immediately on real map or
                // target changes.
                let now = Instant::now();
                let since = *unanchored_since.get_or_insert(now);
                if tick.elapsed() < Duration::from_millis(500)
                    && unanchored_frames < TRANSIENT_UNANCHORED_FRAMES
                    && now.duration_since(since) < TRANSIENT_UNANCHORED_WINDOW
                    && now.duration_since(start).as_millis() < self.options.timeout as u128
                {
                    unanchored_frames += 1;
                    if unanchored_frames == 1 {
                        self.event(
                            "nav_recover",
                            format!(
                                "reason=transient_unanchored move={m:?} shelves={} player={:?}",
                                s.terrain.shelves.len(),
                                s.player
                            ),
                        );
                    }
                    continue;
                }
            }
            ensure!(
                scene.frame == s.frame && s.terrain.consistent_with(&scene.terrain),
                SceneLost("目标或地图改变，已松键")
            );
            unanchored_frames = 0;
            unanchored_since = None;
            ensure!(
                tick.elapsed() < Duration::from_millis(500),
                RouteExhausted("识图过慢，已松键")
            );
            let at = Instant::now();
            if held.keys.is_empty()
                && matches!(m.action, Action::Lift(_) | Action::JumpDown)
                && ((matches!(m.action, Action::Lift(_))
                    && crossing.waiting(&mut s, p, q, m.to, at)?)
                    || self
                        .target
                        .as_ref()
                        .is_some_and(|t| t.settling(&s, m.to, at)))
            {
                ensure!(
                    at.duration_since(start).as_millis() < self.options.timeout as u128,
                    RouteExhausted("等待紫点复核超时，已松键")
                );
                rest = None;
                self.status("黄点越过目标，等待落稳后复核");
                landing = None;
                continue;
            }
            let (now, goal) = s.pair().context(SceneLost("移动时标记丢失，已松键"))?;
            ensure!(near(q, goal), SceneLost("目标或地图改变，已松键"));
            y_range = (y_range.0.min(now.1), y_range.1.max(now.1));
            if now.1.abs_diff(last.1) >= 2 {
                last = now;
                progress = at;
            }
            let support = scene.terrain.footing(now);
            let fresh_support = s.terrain.footing(now);
            // On dark maps the support band extends beyond the landing
            // band. A lift or a drop can pause inside that extra space.
            // Start a fresh stability interval only after falling back in.
            let at_height = now.1.abs_diff(m.to.1) <= plan::Terrain::LANDING_TOLERANCE;
            let above_landing = matches!(m.action, Action::Lift(_) | Action::JumpDown)
                && support == destination
                && now.1 < m.to.1
                && !at_height;
            if !above_landing
                && support.is_some()
                && fresh_support.is_some()
                && support == scene.terrain.footing(previous)
                && previous.0.abs_diff(now.0) <= 2
            {
                if let Some(check) = &mut landing {
                    check.observe(now.1, rising, at);
                } else {
                    landing = Some(Landing::at(now.1, at));
                }
            } else {
                landing = None;
            }
            previous = now;
            let stable = landing.as_ref().is_some_and(|v| {
                if support == destination && scene.terrain.anchored && scene.terrain.dark {
                    v.reached(m, at)
                } else {
                    v.ready(at)
                }
            });
            let expected = support == destination
                && ((at_height && now.0.abs_diff(m.to.0) <= 6)
                    || matches!(m.action, Action::Edge(_)));
            let minimum = if rising { 320 } else { 180 };
            let elapsed = at.duration_since(start).as_millis() as u64;
            let idle_ms = at.duration_since(progress).as_millis();
            let stalled = elapsed >= self.options.timeout || idle_ms >= 950;
            if m.action == Action::JumpDown && !corrected && !s.tracked {
                let middle = Rest::observe(&mut rest, &s, at)
                    .and_then(Contact::rope)
                    .filter(|r| {
                        Some(r.upper) == s.terrain.footing(p) && Some(r.lower) == s.terrain.on(m.to)
                    })
                    .map(|r| s.terrain.down_rope(r));
                let descent = if stable && stalled && support == origin {
                    s.terrain.descent(now, m.to)
                } else {
                    middle
                };
                if let Some(descent) =
                    descent.filter(|d| d.attempts(&self.state.lock().failures) < Move::ROPE_LIMIT)
                {
                    self.event(
                        "nav_recover",
                        format!("reason=drop_caught_rope from={p:?} at={now:?} next={descent:?}"),
                    );
                    self.status("下跳挂绳，沿绳下降并复核落点");
                    m = descent;
                    held.press(self, keys::DOWN)?;
                    corrected = true;
                    start = Instant::now();
                    progress = start;
                    last = now;
                    y_range = (now.1, now.1);
                    landing = None;
                    continue;
                }
            } else {
                rest = None;
            }
            // A verified different floor is a usable starting point.
            if stable && ((support != origin && elapsed >= minimum) || stalled) {
                if support == origin && !corrected {
                    if let Some(ms) = motion::edge_correction(&s, m, p, now, tap) {
                        self.event(
                            "nav_recover",
                            format!(
                                "reason=edge_short from={p:?} at={now:?} to={:?} tap_ms={ms}",
                                m.to
                            ),
                        );
                        held.press(self, key)?;
                        self.wait(ms, true)?;
                        held.release(key)?;
                        corrected = true;
                        start = Instant::now();
                        progress = start;
                        last = now;
                        y_range = (now.1, now.1);
                        landing = None;
                        continue;
                    }
                }
                if matches!(m.action, Action::Climb | Action::Ascend | Action::Descend) {
                    held.release(key)?;
                }
                self.event(
                    "nav_land",
                    format!(
                        "observed={now:?} expected={:?} duration_ms={elapsed} matched={expected} y_range={y_range:?} idle_ms={idle_ms}",
                        m.to
                    ),
                );
                return Ok(if expected {
                    MoveOutcome::Complete
                } else {
                    MoveOutcome::Missed(m)
                });
            }
            if stalled {
                // End the key sequence before reviewing an unsupported stop.
                // Keep the original round, deadline, map lock and failed passage.
                let review = (!corrected || m.action == Action::Descend)
                    && !s.tracked
                    && support.is_none()
                    && fresh_support.is_none();
                self.event(
                    "nav_stall",
                    format!("from={p:?} observed={now:?} expected={m:?} review={review} y_range={y_range:?} idle_ms={idle_ms} duration_ms={elapsed}"),
                );
                if review {
                    if matches!(m.action, Action::Climb | Action::Ascend | Action::Descend) {
                        held.release(key)?;
                    }
                    self.vision.review_transition(m, &s);
                    return Ok(MoveOutcome::Unconfirmed(m));
                }
                return Err(RouteExhausted("未能确认落脚点，已松键").into());
            }
        }
    }
}
