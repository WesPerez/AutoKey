//! Only this layer translates a planned transition into a key sequence.
use super::*;

impl Worker {
    fn jump_down(&self, held: &mut Held) -> Result<()> {
        let jump = self.options.jump.context("未设置跳跃键")?;
        held.press(self, keys::DOWN)?;
        self.wait(38, true)?;
        held.press(self, jump)?;
        self.wait(55, true)?;
        held.release(jump)?;
        held.release(keys::DOWN)
    }

    pub(super) fn act(
        &mut self,
        m: Move,
        p: Point,
        q: Point,
        scene: &Scene,
        tap: u64,
    ) -> Result<bool> {
        let mut held = Held::new();
        self.event(
            "nav_key",
            format!("owner={} move={m:?} tap_ms={tap}", held.owner),
        );
        let key = m.action.key();
        let climbing = matches!(m.action, Action::Climb | Action::Descend);
        let rising = matches!(m.action, Action::Climb | Action::Lift(_));
        self.status(match m.action {
            Action::Lift(_) => "使用绳索 · 确认最高平台落点",
            Action::Climb => "跳起抓绳 · 持续按住 ↑",
            Action::Descend => "沿绳下降 · 持续按住 ↓",
            Action::JumpDown => "按住 ↓ 并点跳跃键 · 确认下一层落点",
            Action::Edge(_) => "走到缺口，等待落地",
            Action::Walk(keys::LEFT) => "向左移动",
            Action::Walk(_) => "向右移动",
        });
        match m.action {
            Action::JumpDown => self.jump_down(&mut held)?,
            Action::Climb => {
                let retry = self
                    .state
                    .lock()
                    .failures
                    .iter()
                    .any(|old| old.same_passage(m));
                let jump = self.options.jump.context("未设置跳跃键")?;
                held.press(self, jump)?;
                self.wait(if retry { 70 } else { 38 }, true)?;
                held.press(self, key)?;
                self.wait(35, true)?;
                held.release(jump)?;
            }
            Action::Descend => held.press(self, key)?,
            Action::Lift(_) | Action::Walk(_) | Action::Edge(_) => {
                held.press(self, key)?;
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
                    return Ok(true);
                }
            }
        }
        let start = Instant::now();
        let mut landing: Option<Landing> = None;
        let mut previous = p;
        let mut last = p;
        let mut progress = Instant::now();
        let origin = scene.terrain.on(p);
        let destination = scene.terrain.on(m.to);
        loop {
            let tick = Instant::now();
            self.wait(self.options.moving, true)?;
            let s = self
                .read(false)?
                .context(SceneLost("移动时地图丢失，已松键"))?;
            let (now, goal) = s
                .pair()
                .context(super::SceneLost("移动时标记丢失，已松键"))?;
            ensure!(
                near(q, goal)
                    && scene.frame == s.frame
                    && s.terrain.consistent_with(&scene.terrain),
                SceneLost("目标或地图改变，已松键")
            );
            ensure!(
                tick.elapsed() < Duration::from_millis(500),
                RouteExhausted("识图过慢，已松键")
            );
            let at = Instant::now();
            if now.1.abs_diff(last.1) >= 2 {
                last = now;
                progress = at;
            }
            let support = scene.terrain.on(now);
            if support.is_some()
                && s.terrain.on(now).is_some()
                && support == scene.terrain.on(previous)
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
            let stable = landing.as_ref().is_some_and(|v| v.ready(true, at));
            let expected =
                support == destination && (landed(m, now) || matches!(m.action, Action::Edge(_)));
            let minimum = if rising { 320 } else { 180 };
            let elapsed = at.duration_since(start).as_millis() as u64;
            let stalled =
                elapsed >= self.options.timeout || at.duration_since(progress).as_millis() >= 950;
            // A verified different floor is a usable starting point. Never
            // issue a follow-up from a flying dot, even on timeout.
            if stable && ((support != origin && elapsed >= minimum) || stalled) {
                if climbing {
                    held.release(key)?;
                }
                self.event(
                    "nav_land",
                    format!(
                        "observed={now:?} expected={:?} duration_ms={elapsed} matched={expected}",
                        m.to
                    ),
                );
                return Ok(expected);
            }
            if stalled {
                self.event(
                    "nav_stall",
                    format!("from={p:?} observed={now:?} expected={m:?}"),
                );
                return Err(RouteExhausted("未能确认落脚点，已松键").into());
            }
        }
    }
}
