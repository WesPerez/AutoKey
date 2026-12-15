//! Once a fixed target is confirmed and movement starts, its diamond can
//! vanish under the larger yellow marker. Only bridge that local occlusion.
//! Never extrapolate a missing player, or start from a remembered goal.
use super::*;

pub(super) struct Target {
    frame: Rect,
    point: Point,
    last: Point,
    obscured: Option<Instant>,
    closest: i32,
}
impl Target {
    pub fn begin(scene: &Scene, point: Point, last: Point) -> Option<Self> {
        (scene.terrain.anchored && scene.pair().is_some()).then_some(Self {
            frame: scene.frame,
            point,
            last,
            obscured: None,
            closest: i32::MAX,
        })
    }
    pub fn observe(&mut self, scene: &mut Scene, now: Instant) {
        let Some(p) = scene.player else {
            return;
        };
        if !scene.terrain.anchored || scene.frame != self.frame || scene.ambiguous {
            return;
        }
        let q = self.point;
        let scale = scene.frame[2] as f32 / 414.;
        let radius = (12.0 * scale).ceil() as i32;
        let distance = |a: Point| ((a.0 - q.0).pow(2) + (a.1 - q.1).pow(2)) as f32;
        let d = distance(p).sqrt().round() as i32;
        let previous = distance(self.last).sqrt().round() as i32;
        let seen = scene.goal;
        if d > radius || seen.is_some_and(|g| !near(g, q)) {
            self.obscured = None;
            self.closest = i32::MAX;
            self.last = p;
            return;
        }
        // Limit slips to measurement noise and cap both distance and time.
        // During a fall a few reviews may precede the first supported frame.
        let reached_from_outside = previous > d
            && previous <= (55. * scale).ceil() as i32
            && (p.0 - self.last.0).abs() <= (17. * scale).ceil() as i32;
        self.last = p;
        if self.obscured.is_none() && !reached_from_outside {
            return;
        }
        let start = self.obscured.get_or_insert(now);
        self.closest = self.closest.min(d);
        if now.saturating_duration_since(*start) > Duration::from_millis(1450)
            || d > self.closest + 2
        {
            return;
        }
        if seen != Some(q) {
            scene.goal = Some(q);
            scene.tracked = true;
        }
    }
}
