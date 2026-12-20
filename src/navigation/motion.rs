//! Feedback from released horizontal pulses. No key is held during review.
use super::*;

#[derive(Default)]
pub(super) struct Motion {
    pulse: Option<Pulse>,
    speed: Option<f32>, // observed pixels per millisecond of input
    stride: u64,
    retry: Option<(Move, u64)>,
    misses: u8,
    reversals: u8,
    last_direction: Option<u16>,
    turn: Option<Point>,
}
struct Pulse {
    from: Point,
    action: Move,
    ms: u64,
    released: Instant,
    rope_approach: bool,
    last: Option<(Point, Instant)>,
}
#[derive(Debug, PartialEq)]
pub(super) enum Feedback {
    Wait,
    Ready,
    Blocked(Move),
    Oscillating,
    Unstable,
}

// A tap may reach the lip but stop short of crossing it. Only top up a
// measured advance, from the same stable floor toward the same clear landing.
pub(super) fn edge_correction(
    scene: &Scene,
    step: Move,
    from: Point,
    at: Point,
    tap: u64,
) -> Option<u64> {
    let Action::Edge(key) = step.action else {
        return None;
    };
    let map = &scene.terrain;
    if !map.dark || !map.anchored || scene.tracked || scene.pair()?.0 != at {
        return None;
    }
    let row = map.footing(from)?;
    let shelf = map.shelves[row];
    let lower = map.shelves[map.on(step.to)?];
    let sign = if key == keys::LEFT { -1 } else { 1 };
    let lip = if sign < 0 { shelf.l } else { shelf.r };
    let moved = (at.0 - from.0) * sign;
    let left = (step.to.0 - at.0) * sign;
    if map.footing(at) != Some(row)
        || at.1.abs_diff(from.1) > 1
        || moved < 2
        || at.0.abs_diff(lip) > 2
        || !(1..=5).contains(&left)
        || lower.y <= shelf.y + 9
        || !lower.safe(step.to.0)
    {
        return None;
    }
    Some((tap * left as u64 / moved as u64).clamp(25, 120))
}
impl Motion {
    pub fn end_segment(&mut self) {
        self.pulse = None;
        self.clear_turns();
        self.misses = 0;
        self.retry = None;
    }
    fn clear_turns(&mut self) {
        self.turn = None;
        self.reversals = 0;
        self.last_direction = None;
    }
    pub fn tap(&mut self, m: Move, p: Point, options: Options, continuous: bool) -> u64 {
        let base = options.tap.max(self.stride);
        let distance = m.to.0.abs_diff(p.0) as f32;
        let mut tap = base;
        if continuous {
            // Reserve room for coasting. Short corrections should not inherit
            // the long press learned on an unresponsive stretch.
            let speed = self.speed.unwrap_or(4.0 / options.tap as f32);
            let edge = matches!(m.action, Action::Edge(_));
            let brake = if edge {
                0.
            } else {
                (speed * 22.).clamp(1., 3.)
            };
            tap = (((distance - brake) / speed).round() as u64)
                .clamp(20, if edge { base.max(160) } else { base });
        }
        if let Some((old, ms)) = self.retry.take() {
            if old.same_passage(m) {
                tap = tap.max(ms);
                // After two stationary braking pulses, reuse an effective
                // stride from this run before declaring a blocked passage.
                if continuous && self.misses == 2 {
                    tap = tap.max(options.tap.min(70)).max(self.stride.min(120));
                }
            } else {
                self.misses = 0;
            }
        }
        tap
    }
    pub fn released(
        &mut self,
        m: Move,
        p: Point,
        ms: u64,
        released: Instant,
        next: Option<Action>,
    ) {
        self.pulse = Some(Pulse {
            from: p,
            action: m,
            ms,
            released,
            rope_approach: matches!(next, Some(Action::Climb | Action::Descend)),
            last: None,
        });
    }
    pub fn observe(&mut self, p: Point, continuous: bool, now: Instant) -> Feedback {
        let Some(w) = self.pulse.as_mut() else {
            return Feedback::Ready;
        };
        let delta = p.0 - w.from.0;
        let age = now.duration_since(w.released).as_millis();
        let stationary = delta == 0 && p.1.abs_diff(w.from.1) <= 1;
        let remaining = w.action.to.0 - p.0;
        let braking = continuous
            && (remaining.abs() <= 8.max(delta.abs() + 2)
                || (remaining > 0) != (w.action.action.key() == keys::RIGHT)
                || p.1.abs_diff(w.from.1) > 3);
        if w.last.is_none_or(|(point, _)| point != p) {
            w.last = Some((p, now));
        }
        let still = now.duration_since(w.last.unwrap().1).as_millis();
        // A final pixel of coasting after a brief pause can carry the
        // player past the strand during takeoff. Only wait longer at its mouth.
        let settle_ms = if w.rope_approach && remaining.abs() <= 2 {
            160
        } else {
            85
        };
        if braking && still < settle_ms && age >= 800 {
            return Feedback::Unstable;
        }
        if (stationary && age < 155) || (braking && still < settle_ms) {
            return Feedback::Wait;
        }
        let w = self.pulse.take().unwrap();
        if stationary {
            self.misses += 1;
            if self.misses >= 3 {
                self.misses = 0;
                return Feedback::Blocked(Move { to: p, ..w.action });
            }
            self.retry = Some((w.action, (w.ms + w.ms.div_ceil(2)).min(120.max(w.ms))));
            return Feedback::Ready;
        }
        self.misses = 0;
        // Count turns by the observed footprint, not by the planner's
        // changing destination. Several pulses can make up one leg.
        if self
            .turn
            .is_some_and(|at| at.0.abs_diff(p.0) > 16 || at.1.abs_diff(p.1) > 4)
        {
            self.clear_turns();
        }
        let direction = w.action.action.key();
        if self
            .last_direction
            .replace(direction)
            .is_some_and(|last| last != direction)
        {
            self.turn.get_or_insert(w.from);
            self.reversals += 1;
        }
        if (1..=48).contains(&delta.abs())
            && (delta > 0) == (w.action.action.key() == keys::RIGHT)
            && p.1.abs_diff(w.from.1) <= 4
        {
            self.stride = self.stride.max(w.ms);
            if continuous {
                let sample = delta.unsigned_abs() as f32 / w.ms as f32;
                self.speed = Some(
                    self.speed
                        .map_or(sample, |v| v * 0.65 + sample.clamp(v * 0.5, v * 2.) * 0.35),
                );
            }
        }
        if self.reversals >= 3 {
            self.clear_turns();
            return Feedback::Oscillating;
        }
        Feedback::Ready
    }
}

// Stable geometry and a clear horizontal segment allow reuse. Never cache a
// transition across frames at the entrance, or a prediction while airborne.
#[derive(Default)]
pub(super) struct Corridor {
    saved: Option<(Scene, Vec<Move>)>,
}
impl Corridor {
    pub fn route(
        &mut self,
        scene: &Scene,
        failures: &[Move],
        options: Options,
    ) -> Option<Vec<Move>> {
        let (p, q) = scene.pair()?;
        if let Some((old, path)) = &self.saved {
            let m = path[0];
            if old.frame == scene.frame
                && old.goal == Some(q)
                && old.terrain == scene.terrain
                && scene.terrain.footing(p) == old.player.and_then(|a| old.terrain.footing(a))
                && (m.to.0 > p.0) == (m.action.key() == keys::RIGHT)
                && m.to.0.abs_diff(p.0) > 3
            {
                return Some(path.clone());
            }
        }
        self.saved = None;
        let path = scene.plan_with_jump(failures, options.jump.is_some(), options.rope)?;
        if path.first().is_some_and(|m| m.walking()) {
            self.saved = Some((scene.clone(), path.clone()));
        }
        Some(path)
    }
}
