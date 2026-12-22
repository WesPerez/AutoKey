use super::vision::{Point, Rect, Scene};
use crate::direction::{DOWN, LEFT, RIGHT, UP};
use image::RgbaImage;
use std::{cmp::Reverse, collections::BinaryHeap};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shelf {
    pub l: i32,
    pub r: i32,
    pub y: i32,
}
impl Shelf {
    const TOLERANCE: i32 = 2;
    // Signed clearance of the marker centre. A negative value is outside.
    pub(super) fn margin(self, x: i32) -> i32 {
        (x - self.l).min(self.r - x)
    }
    pub(super) fn safe(self, x: i32) -> bool {
        self.margin(x) >= 3
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rope {
    pub x: i32,
    pub upper: usize,
    pub lower: usize,
    pub score: u8,
}
#[derive(Default, Clone, Debug, PartialEq)]
pub struct Terrain {
    pub shelves: Vec<Shelf>,
    pub ropes: Vec<Rope>,
    pub dark: bool,
    pub anchored: bool,
    // Scaled footprint for occlusion and split-floor clearance. Never support.
    pub marker_overlap: i32,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Action {
    Walk(u16),
    Edge(u16),
    Climb,
    // Recovery from a confirmed mid-rope stop. Unlike Climb, the player is
    // already attached, so pressing Jump first could detach them.
    Ascend,
    Descend,
    JumpDown,
    Lift(u16),
}
impl Action {
    pub fn key(self) -> u16 {
        match self {
            Self::Walk(key) | Self::Edge(key) | Self::Lift(key) => key,
            Self::Climb | Self::Ascend => UP,
            Self::Descend | Self::JumpDown => DOWN,
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Move {
    pub action: Action,
    pub to: Point,
}
impl Move {
    pub fn walking(self) -> bool {
        matches!(self.action, Action::Walk(_))
    }
    pub fn attempts(self, failures: &[Self]) -> usize {
        failures.iter().filter(|m| m.same_passage(self)).count()
    }
    pub const ROPE_LIMIT: usize = 2;
    pub fn same_passage(self, other: Self) -> bool {
        (self.action == other.action
            || matches!(
                (self.action, other.action),
                (Action::Ascend, Action::Climb) | (Action::Climb, Action::Ascend)
            ))
            && self.to.0.abs_diff(other.to.0) <= 5
            && self.to.1.abs_diff(other.to.1) <= 5
    }
}
impl Terrain {
    pub(super) const LANDING_TOLERANCE: u32 = 3;

    // The search band permits a moving marker to be assigned to a shelf
    // before it has landed. It must not, by itself, authorize collection.
    pub(super) fn at_target(&self, player: Point, goal: Point) -> bool {
        self.footing(player).is_some_and(|row| {
            self.on(goal) == Some(row)
                && player.0.abs_diff(goal.0) <= 3
                && (!self.anchored
                    || !self.dark
                    || player.1.abs_diff(self.shelves[row].y) <= Self::LANDING_TOLERANCE)
        })
    }
    fn walk_cost(&self, a: i32, b: i32) -> i32 {
        (a - b).abs() * if self.dark { 22 } else { 8 }
    }
    pub(super) fn consistent_with(&self, other: &Self) -> bool {
        if self.anchored != other.anchored || self.dark != other.dark || other.shelves.is_empty() {
            return false;
        }
        let matched = other
            .shelves
            .iter()
            .filter(|s| {
                self.shelves.iter().any(|t| {
                    (s.y - t.y).abs() <= 3 && (s.l - t.l).abs() <= 8 && (s.r - t.r).abs() <= 8
                })
            })
            .count();
        4 * matched >= 3 * self.shelves.len().max(other.shelves.len())
    }
    pub fn detect(
        im: &RgbaImage,
        [ox, oy, w, h]: Rect,
        markers: [Option<Point>; 2],
        crossing: Option<(Point, Option<Point>, &Self)>,
    ) -> Self {
        if let Some(known) = Self::registered(im, [ox, oy, w, h], markers)
            .or_else(|| Self::ruins(im, [ox, oy, w, h], markers))
            .or_else(|| Self::forest(im, [ox, oy, w, h], markers))
            .or_else(|| Self::compact(im, [ox, oy, w, h], markers))
        {
            return known;
        }
        let pixel = |x: i32, y: i32| im[(ox + x as u32, oy + y as u32)].0;
        let mut map = Self::default();
        for dark in [false, true] {
            map.dark = dark;
            let mut rows = Vec::<Shelf>::new();
            for y in 17..h as i32 - if dark { 11 } else { 5 } {
                // A descending or climbing player can cover a short piece of
                // a connected ledge. Only bridge the observed footprints if a
                // single old shelf extended beyond them on BOTH sides.
                let standing_y = y - if dark { 15 } else { 12 };
                let covered = crossing.and_then(|((px, py), goal, old)| {
                    if old.dark != dark || old.anchored || (py - y).abs() > 11 {
                        return None;
                    }
                    let (mut l, mut r) = (px - 11, px + 11);
                    // An adjacent diamond's lower tip can obscure the next few
                    // pixels. Only join touching silhouettes on this same row.
                    if let Some((gx, gy)) = goal.filter(|&(_, gy)| (gy - standing_y).abs() <= 3) {
                        let radius = (18 - (gy - y).abs()).clamp(0, 8);
                        if gx + radius >= l - 1 && gx - radius <= r + 1 {
                            l = l.min(gx - radius);
                            r = r.max(gx + radius);
                        }
                    }
                    old.shelves
                        .iter()
                        .any(|s| (s.y - standing_y).abs() <= 3 && s.l < l && s.r > r)
                        .then_some((l, r))
                });
                let mut left = 0;
                let mut last = -20;
                let mut n = 0;
                for x in 5..w as i32 - 4 {
                    let [r, g, b, _] = pixel(x, y);
                    let (r, g, b) = (r as i32, g as i32, b as i32);
                    let yes = if dark {
                        r > 28 && r > b + 7 && g > b + 5 && r >= g - 22 && g < 160 && r < 164
                    } else {
                        g > 185 && g < 220 && b > 139 && b < 177 && r > 125 && r < 165
                    };
                    if yes {
                        if n == 0 {
                            left = x;
                        }
                        last = x;
                        n += 1;
                    }
                    if n != 0 && (x - last > if dark { 5 } else { 15 } || x == w as i32 - 5) {
                        if x < w as i32 - 5 && covered.is_some_and(|(l, r)| last >= l - 1 && x <= r)
                        {
                            continue;
                        }
                        if n >= if dark { 21 } else { 28 } && n * 100 > (last - left) * 58 {
                            let row = Shelf {
                                l: left,
                                r: last,
                                y: standing_y,
                            };
                            if let Some(old) = rows.iter_mut().rev().find(|s| {
                                row.y - s.y <= if dark { 7 } else { 3 }
                                    && s.l <= row.r
                                    && s.r >= row.l
                            }) {
                                if row.r - row.l > old.r - old.l {
                                    *old = row
                                }
                            } else {
                                rows.push(row)
                            }
                        }
                        n = 0;
                    }
                }
            }
            if !rows.is_empty() {
                rows.sort_by_key(|s| s.y);
                if rows.len() > 48 {
                    return Self::default();
                }
                map.shelves = rows;
                break;
            }
        }
        let sum = |x, y| {
            let [r, g, b, _] = pixel(x, y);
            r as i32 + g as i32 + b as i32
        };
        for (i, a) in map.shelves.iter().enumerate() {
            let mut prev = -10;
            for x in a.l.max(6)..=a.r.min(w as i32 - 7) {
                if x - prev < 6 {
                    continue;
                }
                let Some((j, b)) = map.below(i, x) else {
                    continue;
                };
                let (start, end) = if map.dark {
                    (a.y + 21, b.y + 5)
                } else {
                    (a.y + 20, b.y - 17)
                };
                if end - start < 6 || end >= h as i32 {
                    continue;
                }
                let mut votes = 0;
                for y in start..=end {
                    if map.dark {
                        let mid = sum(x, y);
                        let d = sum(x - 4, y).min(sum(x + 4, y)) - mid;
                        if d >= 7 && mid < 160 {
                            votes += 1;
                        }
                    } else {
                        let [r, g, b, _] = pixel(x, y);
                        if r > 180
                            && (124..=210).contains(&g)
                            && b < 150
                            && r.saturating_sub(g) > 32
                            && g.saturating_sub(b) > 44
                        {
                            votes += 1;
                        }
                    }
                }
                if votes * 100 >= (end - start + 1) * if map.dark { 50 } else { 68 } {
                    let cx = if map.dark { x } else { x + 1 };
                    if map.ropes.len() >= 96 {
                        return Self::default();
                    }
                    map.ropes.push(Rope {
                        x: cx,
                        upper: i,
                        lower: j,
                        score: (votes * 100 / (end - start + 1)) as u8,
                    });
                    prev = x;
                }
            }
        }
        map
    }
    pub(super) fn below(&self, i: usize, x: i32) -> Option<(usize, Shelf)> {
        self.shelves
            .iter()
            .copied()
            .enumerate()
            .filter(|(_, s)| s.y > self.shelves[i].y + 9 && x >= s.l && x <= s.r)
            .min_by_key(|(_, s)| s.y)
    }
    pub(super) fn on(&self, (x, y): Point) -> Option<usize> {
        self.shelves
            .iter()
            .enumerate()
            .filter(|(_, s)| {
                s.margin(x) >= -Shelf::TOLERANCE && (s.y - y).abs() <= if self.dark { 5 } else { 3 }
            })
            .min_by_key(|(_, s)| (s.y - y).abs())
            .map(|(i, _)| i)
    }
    // The search band is wider than the landing band. Inside a credible
    // strand, a near-endpoint marker can still be attached to the rope.
    pub(super) fn footing(&self, at: Point) -> Option<usize> {
        let row = self.on(at)?;
        if self.dark
            && self.anchored
            && self.shelves[row].y.abs_diff(at.1) > Self::LANDING_TOLERANCE
            && self
                .ropes
                .iter()
                .any(|r| (row == r.upper || row == r.lower) && self.inside_strand(r, at))
        {
            return None;
        }
        Some(row)
    }
    fn inside_strand(&self, r: &Rope, at: Point) -> bool {
        r.score >= 36
            && r.x.abs_diff(at.0) <= 3
            && self.shelves[r.upper].y < at.1
            && at.1 < self.shelves[r.lower].y
    }
    // Only a registered map can support recovery without a visible floor.
    // Ambiguous columns, near-floor dots and disconnected strands do not
    // establish which key would lead to a safe landing.
    pub(super) fn hanging_rope(&self, at: Point) -> Option<Rope> {
        if !self.dark || !self.anchored || self.footing(at).is_some() {
            return None;
        }
        let mut ropes = self.ropes.iter().filter(|r| self.inside_strand(r, at));
        let rope = *ropes.next()?;
        ropes.next().is_none().then_some(rope)
    }
    pub(super) fn down_rope(&self, rope: Rope) -> Move {
        Move {
            action: Action::Descend,
            to: (rope.x, self.shelves[rope.lower].y),
        }
    }
    pub(super) fn descent(&self, at: Point, target: Point) -> Option<Move> {
        if !self.dark {
            return None;
        }
        let upper = self.footing(at)?;
        let lower = self.on(target)?;
        self.ropes
            .iter()
            .filter(|r| {
                r.score >= 36
                    && r.upper == upper
                    && r.lower == lower
                    && r.x.abs_diff(at.0) <= 3
                    && at.1 >= self.shelves[upper].y
            })
            .min_by_key(|r| r.x.abs_diff(at.0))
            .map(|r| self.down_rope(*r))
    }
}
impl Scene {
    // The marked centre can miss a ledge that still catches the player.
    // Reserve one marker-core radius when checking the vertical corridor.
    // This margin never qualifies a point as standing or ready to collect.
    pub(super) fn clearance(&self) -> i32 {
        if self.terrain.anchored && self.terrain.dark {
            ((self.frame[2] * 6 + 207) / 414).clamp(4, 10) as i32
        } else {
            Shelf::TOLERANCE
        }
    }

    // On a registered compact map the marker can cover both ends of a
    // broken line. Do not infer a clear shaft or join the two walkable rows.
    fn split_at(&self, shelf: Shelf, x: i32) -> bool {
        let width = 2 * self.terrain.marker_overlap;
        if width == 0 || !(-width..0).contains(&shelf.margin(x)) {
            return false;
        }
        self.terrain.shelves.iter().any(|other| {
            shelf.y == other.y
                && if x > shelf.r {
                    x < other.l && other.l - shelf.r <= width
                } else {
                    x > other.r && shelf.l - other.r <= width
                }
        })
    }

    pub(super) fn split_floor(&self, (x, y): Point) -> bool {
        self.terrain
            .shelves
            .iter()
            .any(|s| s.y.abs_diff(y) <= 2 && self.split_at(*s, x))
    }

    pub(super) fn blocks_column(&self, shelf: Shelf, x: i32) -> bool {
        shelf.margin(x) >= -self.clearance() || self.split_at(shelf, x)
    }

    fn floor_below(&self, (x, y): Point) -> Option<(usize, Shelf)> {
        let (i, floor) = self
            .terrain
            .shelves
            .iter()
            .copied()
            .enumerate()
            .filter(|(_, s)| s.y > y && self.blocks_column(*s, x))
            .min_by_key(|(_, s)| s.y)?;
        (floor.margin(x) >= 0).then_some((i, floor))
    }

    pub fn pair(&self) -> Option<(Point, Point)> {
        (!self.ambiguous).then_some((self.player?, self.goal?))
    }

    /// Preview can predict a fall. Execution only uses plan() after observing support.
    #[cfg(test)]
    pub fn preview_path(&self, failures: &[Move]) -> Option<(Option<Point>, Vec<Move>)> {
        self.preview_with_jump(failures, true, None)
    }
    pub fn preview_with_jump(
        &self,
        failures: &[Move],
        can_jump: bool,
        rope: Option<u16>,
    ) -> Option<(Option<Point>, Vec<Move>)> {
        let ((x, y), _) = self.pair()?;
        if self.terrain.footing((x, y)).is_some() {
            return Some((None, self.plan_with_jump(failures, can_jump, rope)?));
        }
        let (_, support) = self.floor_below((x, y))?;
        let mut projected = self.clone();
        let landing = (x, support.y);
        projected.player = Some(landing);
        Some((
            Some(landing),
            projected.plan_with_jump(failures, can_jump, rope)?,
        ))
    }
    #[cfg(test)]
    pub fn plan(&self, failures: &[Move]) -> Option<Vec<Move>> {
        self.plan_with_jump(failures, true, None)
    }
    pub fn plan_with_jump(
        &self,
        failures: &[Move],
        can_jump: bool,
        rope: Option<u16>,
    ) -> Option<Vec<Move>> {
        self.route_with_cost(failures, can_jump, rope, None)
            .map(|(_, path)| path)
    }

    // Only evaluated after stable rope contact. Compare the full route via
    // each endpoint, excluding a U-turn on the strand we are still on.
    pub(super) fn rope_exit(
        &self,
        strand: Rope,
        failures: &[Move],
        can_jump: bool,
        rope: Option<u16>,
        tried: &[Move],
    ) -> Option<Move> {
        let (p, _) = self.pair()?;
        let t = &self.terrain;
        if self.tracked || t.hanging_rope(p) != Some(strand) {
            return None;
        }
        let mut projected = self.clone();
        let up = Move {
            action: Action::Ascend,
            to: (strand.x, t.shelves[strand.upper].y),
        };
        [t.down_rope(strand), up]
            .into_iter()
            .filter(|step| step.attempts(failures) < Move::ROPE_LIMIT && step.attempts(tried) == 0)
            .filter(|step| {
                let row = if step.action == Action::Ascend {
                    strand.upper
                } else {
                    strand.lower
                };
                t.footing(step.to) == Some(row) && t.shelves[row].margin(strand.x) >= 0
            })
            .min_by_key(|step| {
                projected.player = Some(step.to);
                let cost = projected
                    .route_with_cost(failures, can_jump, rope, Some(strand))
                    .map(|(cost, _)| cost);
                // Prefer a through route. If none survives, get off the rope
                // at the nearer verified endpoint before planning again.
                (
                    cost.is_none(),
                    cost.unwrap_or_default() + 6 * (step.to.1 - p.1).abs(),
                )
            })
    }

    fn route_with_cost(
        &self,
        failures: &[Move],
        can_jump: bool,
        rope: Option<u16>,
        exclude: Option<Rope>,
    ) -> Option<(i32, Vec<Move>)> {
        let (p, q) = self.pair()?;
        let t = &self.terrain;
        let from = t.footing(p)?;
        let to = t.on(q)?;
        // A failed step blocks crossing that point in that direction, even
        // after walking away. Approaching it or moving away is still legal.
        let blocked = |row: usize, a: i32, b: i32| {
            let key = if a < b { RIGHT } else { LEFT };
            failures.iter().any(|m| {
                m.action == Action::Walk(key)
                    && t.on(m.to) == Some(row)
                    && if a < b {
                        a <= m.to.0 && m.to.0 < b
                    } else {
                        b < m.to.0 && m.to.0 <= a
                    }
            })
        };
        if from == to {
            if p.0.abs_diff(q.0) <= 3 {
                return Some((0, vec![]));
            }
            // A failed direction key cannot be cured by leaving solid ground
            // to approach a same-platform target through a loop.
            let key = if p.0 < q.0 { RIGHT } else { LEFT };
            return (!blocked(from, p.0, q.0)).then(|| {
                (
                    t.walk_cost(p.0, q.0),
                    vec![Move {
                        action: Action::Walk(key),
                        to: (q.0, t.shelves[to].y),
                    }],
                )
            });
        }
        // Vertices are real entrances, exits and landings. There are no edges through voids.
        let mut nodes = vec![(from, p.0), (to, q.0)];
        let mut transitions = Vec::new();
        for r in &t.ropes {
            // Keep the strand in the terrain for drop-mouth clearance.
            if r.score < 36 || Some(*r) == exclude {
                continue;
            }
            let k = nodes.len();
            nodes.extend([(r.upper, r.x), (r.lower, r.x)]);
            let height = (t.shelves[r.lower].y - t.shelves[r.upper].y).abs();
            for (a, b, action, cost) in [
                (k, k + 1, Action::Descend, 240),
                (k + 1, k, Action::Climb, 320),
            ] {
                if action == Action::Climb && !can_jump {
                    continue;
                }
                let passage = Move {
                    action,
                    to: (r.x, t.shelves[nodes[b].0].y),
                };
                let attempts = passage.attempts(failures);
                if attempts < Move::ROPE_LIMIT {
                    // Once, retry a direct grab from a confirmed entrance
                    // before paying for a lift and multiple drops. The second
                    // miss still closes this passage for the whole round.
                    let direct_retry = t.anchored
                        && action == Action::Climb
                        && r.lower == from
                        && r.upper == to
                        && r.x.abs_diff(p.0) <= 2
                        && r.score >= 50;
                    let penalty = if direct_retry {
                        0
                    } else {
                        attempts as i32 * 8000
                    };
                    let time = cost + 6 * height + 12 * (100 - r.score as i32) + penalty;
                    transitions.push((a, b, action, time));
                    if nodes[a].0 == from {
                        // A single pixel below a registered floor is still
                        // normal standing jitter. Prefer alignment unless
                        // the dot is attached or walking proved ineffective.
                        let attached = action == Action::Descend
                            && p.1 > t.shelves[from].y + 1
                            && t.descent(p, passage.to) == Some(passage);
                        let stuck = p.0.abs_diff(r.x) <= 2 && blocked(from, p.0, r.x);
                        if attached || stuck {
                            transitions.push((0, b, action, time));
                        }
                    }
                }
            }
        }
        for (i, s) in t.shelves.iter().enumerate() {
            for (edge, dx) in [(s.l, -1), (s.r, 1)] {
                let (start, land) = if t.dark {
                    (edge - dx * 2, edge + dx * 3)
                } else {
                    // Sample at the current marker's phase for discrete-step maps.
                    let x = if dx < 0 {
                        edge + (p.0 - edge).rem_euclid(14)
                    } else {
                        edge - (edge - p.0).rem_euclid(14)
                    };
                    (x, x + dx * 14)
                };
                if let Some((j, lower)) = self.floor_below((land, s.y + 9)) {
                    if t.dark && !lower.safe(land) {
                        continue;
                    }
                    if t.shelves.iter().any(|other| {
                        (other.y - s.y).abs() <= 9 && (other.l..=other.r).contains(&land)
                    }) {
                        continue;
                    }
                    if failures.iter().any(|m| {
                        matches!(m.action, Action::Edge(_))
                            && (m.to.0 - land).abs() < 6
                            && (m.to.1 - t.shelves[j].y).abs() < 6
                    }) {
                        continue;
                    }
                    let k = nodes.len();
                    nodes.extend([(i, start), (j, land)]);
                    transitions.push((
                        k,
                        k + 1,
                        Action::Edge(if dx < 0 { LEFT } else { RIGHT }),
                        // Walking off depends on momentum and the estimated edge.
                        // Prefer a nearby verified drop column on continuous maps.
                        180 + 2 * (lower.y - s.y) + if t.dark && can_jump { 300 } else { 0 },
                    ));
                }
            }
        }
        // Continuous maps support dropping through a platform. The discrete
        // demo has solid floors. Scan each useful column once, top to bottom.
        // A ledge too narrow to land on still blocks skipping to a lower one.
        let jump_down = can_jump && t.dark;
        // A missed lift rules out that top shelf, including neighbouring
        // columns. Other tops remain usable from their own safe columns.
        let failed_tops: Vec<_> = failures
            .iter()
            .filter(|m| matches!(m.action, Action::Lift(_)))
            .filter_map(|m| t.on(m.to))
            .collect();
        if rope.is_some() || jump_down {
            let mut columns: Vec<_> = nodes.iter().map(|&(_, x)| x).collect();
            for r in t.ropes.iter().filter(|r| r.score >= 36) {
                columns.extend([r.x - 5, r.x + 5]);
            }
            let outside = (self.clearance() + 1).max(4);
            for s in &t.shelves {
                columns.extend([
                    s.l - outside,
                    s.l + 4,
                    (s.l + s.r) / 2,
                    s.r - 4,
                    s.r + outside,
                ]);
            }
            columns.sort_unstable();
            columns.dedup();
            let mut rows: Vec<_> = t.shelves.iter().copied().enumerate().collect();
            rows.sort_unstable_by_key(|(_, s)| s.y);
            for x in columns {
                let mut highest = None;
                let mut previous: Option<(usize, Shelf)> = None;
                for &(row, s) in &rows {
                    if !self.blocks_column(s, x) {
                        continue;
                    }
                    // A higher lip can catch a lift even if the centre is
                    // just outside it. The clearance loop blocks uncertain
                    // tops without treating them as safe landing endpoints.
                    if let Some(key) = rope {
                        let (top, high) = *highest.get_or_insert((row, s));
                        if high.safe(x)
                            && s.safe(x)
                            && s.y > high.y + 9
                            && !failed_tops.contains(&top)
                        {
                            let k = nodes.len();
                            nodes.extend([(row, x), (top, x)]);
                            transitions.push((
                                k,
                                k + 1,
                                Action::Lift(key),
                                // Break ties in favour of lifting immediately
                                // instead of walking one pixel before the lift.
                                490 + 3 * (s.y - high.y) + i32::from(row == from && x != p.0),
                            ));
                        }
                    }
                    if let Some((upper, above)) = previous {
                        if jump_down
                            && above.safe(x)
                            && s.safe(x)
                            && s.y > above.y + 9
                            // Down + jump at a rope mouth can attach to the
                            // rope instead of dropping through the floor.
                            && !t.ropes.iter().any(|r| {
                                r.score >= 36 && r.upper == upper && r.x.abs_diff(x) <= 4
                            })
                            && !failures.iter().any(|m| {
                                m.action == Action::JumpDown
                                    && m.to.1.abs_diff(s.y) <= 5
                                    && (s.l..=s.r).contains(&m.to.0)
                                    && (above.l..=above.r).contains(&m.to.0)
                            })
                        {
                            let k = nodes.len();
                            nodes.extend([(upper, x), (row, x)]);
                            // Break equal-cost ties in favour of a drop with
                            // room to brake on both floors. Do not move off
                            // an already safe column to gain extra clearance.
                            let margin = above.margin(x).min(s.margin(x));
                            let near_edge = i32::from(margin < 6 && !(upper == from && x == p.0));
                            let aligned = upper == from
                                && above.safe(p.0)
                                && s.safe(p.0)
                                && !t.ropes.iter().any(|r| {
                                    r.score >= 36 && r.upper == upper && r.x.abs_diff(p.0) <= 4
                                });
                            let correction = i32::from(aligned && x != p.0);
                            transitions.push((
                                k,
                                k + 1,
                                Action::JumpDown,
                                260 + 2 * (s.y - above.y) + near_edge + correction,
                            ));
                        }
                    }
                    previous = Some((row, s));
                }
            }
        }
        let mut edges = vec![vec![]; nodes.len()];
        for (a, b, action, cost) in transitions {
            edges[a].push((b, action, cost));
        }
        let mut order: Vec<_> = (0..nodes.len()).collect();
        order.sort_by_key(|&k| nodes[k]);
        for pair in order.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            if nodes[a].0 == nodes[b].0 {
                let cost = t.walk_cost(nodes[a].1, nodes[b].1);
                for (u, v, key) in [(a, b, RIGHT), (b, a, LEFT)] {
                    if cost == 0 || !blocked(nodes[u].0, nodes[u].1, nodes[v].1) {
                        edges[u].push((v, Action::Walk(key), cost));
                    }
                }
            }
        }
        let mut dist = vec![i32::MAX; nodes.len()];
        let mut prev = vec![(0, Action::Climb); nodes.len()];
        let mut heap = BinaryHeap::from([Reverse((0, 0usize))]);
        dist[0] = 0;
        while let Some(Reverse((cost, u))) = heap.pop() {
            if cost != dist[u] {
                continue;
            }
            if u == 1 {
                break;
            }
            for &(v, action, time) in &edges[u] {
                if cost + time < dist[v] {
                    dist[v] = cost + time;
                    prev[v] = (u, action);
                    heap.push(Reverse((cost + time, v)));
                }
            }
        }
        if dist[1] == i32::MAX {
            return None;
        }
        let mut path = Vec::new();
        let mut v = 1;
        while v != 0 {
            let (u, action) = prev[v];
            let (row, x) = nodes[v];
            if nodes[u].0 != row || nodes[u].1 != x {
                path.push(Move {
                    action,
                    to: (x, t.shelves[row].y),
                });
            }
            v = u;
        }
        path.reverse();
        // Merge collinear segments before applying tolerance. Intermediate
        // connectors may sit only one pixel apart.
        let mut merged: Vec<Move> = Vec::new();
        for m in path {
            if let Some(last) = merged.last_mut() {
                if m.walking() && last.action == m.action {
                    last.to = m.to;
                    continue;
                }
            }
            merged.push(m);
        }
        // Skills require a safe actual column. Only rope and edge
        // entrances allow a short approach to be omitted.
        if merged.len() > 1
            && merged[0].walking()
            && match merged[1].action {
                Action::Climb | Action::Descend => {
                    // A failed grab from one pixel away justifies a finer
                    // approach. A blocked approach still has the direct edge.
                    let radius = if !t.anchored || !t.dark {
                        2
                    } else if merged[1].attempts(failures) == 0 {
                        1
                    } else {
                        0
                    };
                    merged[0].to.0.abs_diff(p.0) <= radius
                }
                Action::Edge(_) => merged[0].to.0.abs_diff(p.0) <= 2,
                _ => false,
            }
        {
            merged.remove(0);
        }
        (!merged.is_empty()).then_some((dist[1], merged))
    }
}
