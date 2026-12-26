//! Once a fixed target is confirmed and movement starts, its diamond can
//! vanish under the larger yellow marker. Only bridge that local occlusion.
//! Never extrapolate a missing player, or start from a remembered goal.
use super::*;

// The marker outlines and minimum component sizes do not shrink in
// proportion to the map. Keep the same clearance when rearming and walking.
const MIN_MARKER_CLEARANCE: i32 = 8;

fn scaled_radius(width: u32) -> u32 {
    (12 * width).div_ceil(414)
}

// A missing map or a player covering the old diamond is not evidence
// that the target disappeared. A different visible target can arm directly.
pub(super) fn next_target(old: Point, frame: Option<&Scene>, absent: &mut u8) -> bool {
    if let Some(s) = frame.filter(|s| !s.ambiguous && !s.tracked) {
        if let Some(p) = s.player {
            if let Some(q) = s.goal {
                *absent = 0;
                return !near(old, q);
            }
            let radius = (s.frame[2] as i32 * 12 / 414)
                .max(MIN_MARKER_CLEARANCE)
                .max(s.terrain.marker_overlap);
            if (p.0 - old.0).abs() > radius || (p.1 - old.1).abs() > radius {
                *absent = absent.saturating_add(1);
                return *absent >= 2;
            }
        }
    }
    *absent = 0;
    false
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Retry {
    Movement,
    Collection,
}

// A collection key has already gone out. Only a fresh sighting after a
// real change of position on the same map can authorize a return.
pub(super) fn collection_return(old: &Scene, current: &Scene) -> bool {
    let (Some((from, goal)), Some((at, target))) = (old.pair(), current.pair()) else {
        return false;
    };
    !current.tracked
        && old.frame == current.frame
        && near(goal, target)
        && !near(from, at)
        && current.terrain.footing(at).is_some()
        && current.terrain.on(target).is_some()
        && current.terrain.consistent_with(&old.terrain)
}

// Releasing automatic input only needs a stable player on a confirmed
// platform. A hidden diamond cannot authorize navigation or collection.
#[derive(Default)]
pub(super) struct Ground(Option<(Point, Rect, plan::Shelf, Instant)>);
impl Ground {
    pub(super) fn ready(&mut self, scene: &Scene, now: Instant) -> bool {
        let prev = self.0.take();
        let Some((p, row)) = scene
            .player
            .filter(|_| !scene.ambiguous && !scene.tracked)
            .and_then(|p| Some((p, scene.terrain.footing(p)?)))
        else {
            return false;
        };
        let shelf = scene.terrain.shelves[row];
        let sample = prev
            .filter(|(at, frame, floor, _)| {
                *frame == scene.frame
                    && *floor == shelf
                    && at.0.abs_diff(p.0) <= 1
                    && at.1.abs_diff(p.1) <= 1
            })
            .unwrap_or((p, scene.frame, shelf, now));
        self.0 = Some(sample);
        now.duration_since(sample.3) >= support::LANDING_SETTLE
    }
}

// Do not turn back while the user is still walking or answering manually.
#[derive(Default)]
pub(super) struct QuietPosition {
    since: Option<(Point, Instant, [u64; 4])>,
}
impl QuietPosition {
    pub fn ready(&mut self, scene: &Scene, now: Instant, reason: Retry) -> bool {
        let stamps = [keys::LEFT, keys::RIGHT, keys::UP, keys::DOWN]
            .map(crate::release_recovery::passed_input_stamp);
        // Automatic movement can keep changing the player position until we
        // take over. Only the post-collection return requires a stationary player.
        let marker = match reason {
            Retry::Movement => scene.goal,
            Retry::Collection => scene.player,
        };
        self.observe(marker, now, stamps, reason)
    }
    fn observe(
        &mut self,
        marker: Option<Point>,
        now: Instant,
        stamps: [u64; 4],
        reason: Retry,
    ) -> bool {
        let Some(p) = marker.filter(|_| stamps.iter().all(|v| v & 1 == 0)) else {
            self.since = None;
            return false;
        };
        if let Some((at, start, old)) = self.since {
            if (at == p || (reason == Retry::Movement && near(at, p))) && stamps == old {
                return now.duration_since(start) >= Duration::from_millis(750);
            }
        }
        self.since = Some((p, now, stamps));
        false
    }
}

#[test]
fn return_needs_a_stationary_marker_and_released_arrows() {
    let mut quiet = QuietPosition::default();
    let t = Instant::now();
    let mut frame = |ms, x, stamp| {
        quiet.observe(
            Some((x, 43)),
            t + Duration::from_millis(ms),
            [stamp, 0, 0, 0],
            Retry::Collection,
        )
    };
    assert!(!frame(0, 118, 0));
    assert!(!frame(800, 116, 0));
    assert!(!frame(1600, 107, 1));
    assert!(!frame(2400, 107, 2));
    assert!(!frame(3200, 107, 4));
    assert!(!frame(3949, 107, 4));
    assert!(frame(3950, 107, 4));
}

// A lift may pass through the target floor on its way to a higher
// platform. A hidden intermediate marker can only justify waiting with
// keys released. Do not use a tracked position as a landing or arrival.
#[derive(Default)]
pub(super) struct Crossing {
    waiting_since: Option<Instant>,
    on_goal_floor: Option<(usize, Point, Instant, u8)>,
}
impl Crossing {
    pub fn waiting(
        &mut self,
        scene: &mut Scene,
        from: Point,
        goal: Point,
        to: Point,
        now: Instant,
    ) -> Result<bool> {
        if scene.goal.is_some() && !scene.tracked {
            self.waiting_since = None;
            self.on_goal_floor = None;
            return Ok(false);
        }
        if !(to.1 + 4 < goal.1 && goal.1 + 4 < from.1) {
            return Ok(false);
        }
        let radius = scaled_radius(scene.frame[2]).max(MIN_MARKER_CLEARANCE as u32);
        ensure!(
            scene.terrain.anchored
                && !scene.ambiguous
                && to.0.abs_diff(goal.0) <= radius
                && scene.goal.is_none_or(|seen| near(seen, goal)),
            SceneLost("绳索上升时未能复核途经的紫点，已松键")
        );
        let Some(player) = scene.player else {
            self.on_goal_floor = None;
            let since = *self.waiting_since.get_or_insert(now);
            ensure!(
                now.duration_since(since) < Duration::from_millis(950),
                SceneLost("绳索上升时未能复核途经的紫点，已松键")
            );
            return Ok(true);
        };
        let floor = scene
            .terrain
            .footing(player)
            .zip(scene.terrain.on(goal))
            .filter(|(at, target)| {
                at == target
                    && player.0.abs_diff(goal.0) <= radius
                    && player.1 >= scene.terrain.shelves[*target].y
                    && player.1.abs_diff(scene.terrain.shelves[*target].y)
                        <= plan::Terrain::LANDING_TOLERANCE
            });
        if let Some((row, _)) = floor {
            let sample = self
                .on_goal_floor
                .filter(|(old_row, at, _, _)| {
                    *old_row == row && at.0.abs_diff(player.0) <= 1 && at.1.abs_diff(player.1) <= 1
                })
                .map_or((row, player, now, 1), |(old_row, _, start, count)| {
                    (old_row, player, start, count.saturating_add(1))
                });
            self.on_goal_floor = Some(sample);
            if sample.3 >= 2 && now.duration_since(sample.2) >= support::LANDING_SETTLE {
                // A stable stop on the intermediate goal shelf is a usable
                // landing. Restore only the already confirmed target so the
                // normal route can replan from the observed player position.
                scene.goal = Some(goal);
                scene.tracked = true;
                self.waiting_since = None;
                return Ok(false);
            }
            ensure!(
                now.duration_since(sample.2) < Duration::from_millis(950),
                SceneLost("绳索上升时未能复核途经的紫点，已松键")
            );
            return Ok(true);
        } else {
            self.on_goal_floor = None;
        }
        let since = *self.waiting_since.get_or_insert(now);
        ensure!(
            player.0.abs_diff(goal.0) <= radius
                && player.1.abs_diff(goal.1) <= radius
                && now.duration_since(since) < Duration::from_millis(950),
            SceneLost("绳索上升时未能复核途经的紫点，已松键")
        );
        Ok(true)
    }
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
    // A released vertical skill can carry the marker past the goal before
    // settling back. Allow observation only, never a move or a collection
    // from the overshoot frame. The normal tracker must recover on return.
    pub fn settling(&self, scene: &Scene, destination: Point, now: Instant) -> bool {
        let Some(p) = scene.player else { return false };
        let radius = scaled_radius(self.frame[2]).max(MIN_MARKER_CLEARANCE as u32);
        scene.terrain.anchored
            && scene.frame == self.frame
            && !scene.ambiguous
            && scene.goal.is_none()
            && self.closest <= radius as i32
            && near(destination, self.point)
            && p.0.abs_diff(self.point.0) <= radius
            && p.1.abs_diff(self.point.1) <= scaled_radius(self.frame[2])
            && self.obscured.is_some_and(|start| {
                now.saturating_duration_since(start) < Duration::from_millis(950)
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
        // Compare squared distances before rounding. During a landing the
        // offsets (7, -2) and (7, 1) both round to 7, but 53 > 50.
        let squared = |a: Point| (a.0 - q.0).pow(2) + (a.1 - q.1).pow(2);
        let current = squared(p);
        let previous = squared(self.last);
        let d = (current as f32).sqrt().round() as i32;
        let seen = scene.goal;
        let in_range = d <= scaled_radius(self.frame[2]) as i32
            || (d <= MIN_MARKER_CLEARANCE.max(scene.terrain.marker_overlap)
                && scene
                    .terrain
                    .footing(p)
                    .is_some_and(|i| scene.terrain.on(q) == Some(i)));
        let plausible = previous <= ((55. * scale).ceil() as i32).pow(2)
            && (p.0 - self.last.0).abs() <= (17. * scale).ceil() as i32;
        let approaching = plausible && previous > current;
        self.last = p;
        if !in_range || seen.is_some_and(|g| !near(g, q)) {
            self.obscured = None;
            self.closest = i32::MAX;
            self.progress = None;
            return;
        }

        // A visible marker can establish the approach, but only a missing
        // or displaced marker needs inference. Don't spend the timeout
        // before the first occluded frame, or refresh it on a stationary dot.
        let recent = self
            .progress
            .is_some_and(|t| now.saturating_duration_since(t) <= Duration::from_millis(550));
        if seen == Some(q) {
            self.obscured = None;
            self.closest = d;
            if approaching {
                self.progress = Some(now);
            } else if !plausible || current > previous || !recent {
                self.progress = None;
            }
            return;
        }
        if self.obscured.is_none() && !approaching {
            // A vertical move may briefly pass the goal. Preserve the
            // observation window for settling(), without inferring a goal
            // while moving away.
            if !recent || !plausible {
                return;
            }
            if current > previous {
                self.obscured = (self.closest <= 3 && seen.is_none()).then_some(now);
                return;
            }
        }
        let start = self.obscured.get_or_insert(now);
        // Allow a slow final approach only while making recent progress.
        // Never refresh the deadline on a stationary or oscillating marker.
        let age = now.saturating_duration_since(*start);
        if age > Duration::from_millis(2400)
            || (age > Duration::from_millis(1450) && (!recent || !near(p, q)))
            || d > self.closest.saturating_add(2)
        {
            return;
        }
        if d < self.closest {
            self.closest = d;
            self.progress = Some(now);
        }
        scene.goal = Some(q);
        scene.tracked = true;
    }
}
