//! Once a fixed target is confirmed and movement starts, its diamond can
//! vanish under the larger yellow marker. Only bridge that local occlusion.
//! Never extrapolate a missing player, or start from a remembered goal.
use super::*;

// A missing map or a player covering the old diamond is not evidence
// that the target disappeared. A different visible target can arm directly.
pub(super) fn next_target(old: Point, frame: Option<&Scene>, absent: &mut u8) -> bool {
    if let Some(s) = frame.filter(|s| !s.ambiguous && !s.tracked) {
        if let Some(p) = s.player {
            if let Some(q) = s.goal {
                *absent = 0;
                return !near(old, q);
            }
            let radius = (s.frame[2] as i32 * 12 / 414).max(8);
            if (p.0 - old.0).abs() > radius || (p.1 - old.1).abs() > radius {
                *absent += 1;
                return *absent >= 2;
            }
        }
    }
    *absent = 0;
    false
}

pub(super) struct Target {
    frame: Rect,
    point: Point,
    last: Point,
    obscured: Option<Instant>,
    closest: i32,
    progress: Option<Instant>,
}
impl Target {
    pub fn begin(scene: &Scene, point: Point, last: Point) -> Option<Self> {
        (scene.terrain.anchored && scene.pair().is_some()).then_some(Self {
            frame: scene.frame,
            point,
            last,
            obscured: None,
            closest: i32::MAX,
            progress: None,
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
            self.progress = None;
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
        // Allow a slow final approach only while making recent progress.
        // Never refresh the deadline on a stationary or oscillating marker.
        let age = now.saturating_duration_since(*start);
        let closing = self
            .progress
            .is_some_and(|t| now.saturating_duration_since(t) <= Duration::from_millis(550));
        if age > Duration::from_millis(2400)
            || (age > Duration::from_millis(1450) && (!closing || !near(p, q)))
            || d > self.closest.saturating_add(2)
        {
            return;
        }
        if d < self.closest {
            self.closest = d;
            self.progress = Some(now);
        }
        if seen != Some(q) {
            scene.goal = Some(q);
            scene.tracked = true;
        }
    }
}
