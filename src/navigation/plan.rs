use super::vision::{Point, Rect, Scene};
use crate::direction::{DOWN, LEFT, RIGHT, UP};
use image::RgbaImage;
use std::{cmp::Reverse, collections::BinaryHeap};

#[derive(Clone, Copy, Debug)]
pub struct Shelf {
    pub l: i32,
    pub r: i32,
    pub y: i32,
}
#[derive(Clone, Copy, Debug)]
pub struct Rope {
    pub x: i32,
    pub upper: usize,
    pub lower: usize,
    pub score: u8,
}
#[derive(Default, Clone, Debug)]
pub struct Terrain {
    pub shelves: Vec<Shelf>,
    pub ropes: Vec<Rope>,
    pub dark: bool,
    pub anchored: bool,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Move {
    pub key: u16,
    pub to: Point,
    pub drop: bool,
}
impl Terrain {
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
        if let Some(known) = Self::registered(im, [ox, oy, w, h], markers) {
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
    fn below(&self, i: usize, x: i32) -> Option<(usize, Shelf)> {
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
                x >= s.l - 2 && x <= s.r + 2 && (s.y - y).abs() <= if self.dark { 5 } else { 3 }
            })
            .min_by_key(|(_, s)| (s.y - y).abs())
            .map(|(i, _)| i)
    }
}
impl Scene {
    pub fn pair(&self) -> Option<(Point, Point)> {
        (!self.ambiguous).then_some((self.player?, self.goal?))
    }
    /// Preview can predict a fall. Execution only uses plan() after observing support.
    #[cfg(test)]
    pub fn preview_path(&self, failures: &[Move]) -> Option<(Option<Point>, Vec<Move>)> {
        self.preview_with_jump(failures, true)
    }
    pub fn preview_with_jump(
        &self,
        failures: &[Move],
        can_jump: bool,
    ) -> Option<(Option<Point>, Vec<Move>)> {
        let ((x, y), _) = self.pair()?;
        if self.terrain.on((x, y)).is_some() {
            return Some((None, self.plan_with_jump(failures, can_jump)?));
        }
        let support = self
            .terrain
            .shelves
            .iter()
            .filter(|s| s.l <= x && x <= s.r && s.y > y)
            .min_by_key(|s| s.y)?;
        let mut projected = self.clone();
        let landing = (x, support.y);
        projected.player = Some(landing);
        Some((Some(landing), projected.plan_with_jump(failures, can_jump)?))
    }
    pub fn plan(&self, failures: &[Move]) -> Option<Vec<Move>> {
        self.plan_with_jump(failures, true)
    }
    pub fn plan_with_jump(&self, failures: &[Move], can_jump: bool) -> Option<Vec<Move>> {
        let (p, q) = self.pair()?;
        let t = &self.terrain;
        let from = t.on(p)?;
        let to = t.on(q)?;
        if from == to && (p.0 - q.0).abs() <= 3 {
            return Some(vec![]);
        }
        // Vertices are real entrances, exits and landings. There are no edges through voids.
        let mut nodes = vec![(from, p.0), (to, q.0)];
        let mut transitions = Vec::new();
        for r in &t.ropes {
            if r.score < 36 {
                continue;
            }
            let k = nodes.len();
            nodes.extend([(r.upper, r.x), (r.lower, r.x)]);
            let height = (t.shelves[r.lower].y - t.shelves[r.upper].y).abs();
            for (a, b, key, cost) in [(k, k + 1, DOWN, 240), (k + 1, k, UP, 320)] {
                if key == UP && !can_jump {
                    continue;
                }
                let attempts = failures
                    .iter()
                    .filter(|m| {
                        m.key == key
                            && (m.to.0 - r.x).abs() <= 5
                            && (m.to.1 - t.shelves[nodes[b].0].y).abs() <= 5
                    })
                    .count();
                if attempts < 2 {
                    transitions.push((
                        a,
                        b,
                        key,
                        cost + 6 * height + 12 * (100 - r.score as i32) + attempts as i32 * 8000,
                    ));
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
                if let Some((j, lower)) = t.below(i, land) {
                    if t.shelves.iter().any(|other| {
                        (other.y - s.y).abs() <= 9 && (other.l..=other.r).contains(&land)
                    }) {
                        continue;
                    }
                    if failures.iter().any(|m| {
                        m.drop && (m.to.0 - land).abs() < 6 && (m.to.1 - t.shelves[j].y).abs() < 6
                    }) {
                        continue;
                    }
                    let k = nodes.len();
                    nodes.extend([(i, start), (j, land)]);
                    transitions.push((
                        k,
                        k + 1,
                        if dx < 0 { LEFT } else { RIGHT },
                        180 + 2 * (lower.y - s.y),
                    ));
                }
            }
        }
        let mut edges = vec![vec![]; nodes.len()];
        for (a, b, key, cost) in transitions {
            edges[a].push((b, key, cost));
        }
        let mut order: Vec<_> = (0..nodes.len()).collect();
        order.sort_by_key(|&k| nodes[k]);
        for pair in order.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            if nodes[a].0 == nodes[b].0 {
                let cost = (nodes[b].1 - nodes[a].1) * if t.dark { 22 } else { 8 };
                edges[a].push((b, RIGHT, cost));
                edges[b].push((a, LEFT, cost));
            }
        }
        let mut dist = vec![i32::MAX; nodes.len()];
        let mut prev = vec![(0, 0); nodes.len()];
        let mut heap = BinaryHeap::from([Reverse((0, 0usize))]);
        dist[0] = 0;
        while let Some(Reverse((cost, u))) = heap.pop() {
            if cost != dist[u] {
                continue;
            }
            if u == 1 {
                break;
            }
            for &(v, key, time) in &edges[u] {
                if cost + time < dist[v] {
                    dist[v] = cost + time;
                    prev[v] = (u, key);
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
            let (u, key) = prev[v];
            let (row, x) = nodes[v];
            if nodes[u].0 != row || nodes[u].1 != x {
                path.push(Move {
                    key,
                    to: (x, t.shelves[row].y),
                    drop: nodes[u].0 != row && matches!(key, LEFT | RIGHT),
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
                if !m.drop && !last.drop && matches!(m.key, LEFT | RIGHT) && last.key == m.key {
                    last.to = m.to;
                    continue;
                }
            }
            merged.push(m);
        }
        if merged.len() > 1
            && !merged[0].drop
            && matches!(merged[0].key, LEFT | RIGHT)
            && (merged[0].to.0 - p.0).abs() <= 2
            && !failures.iter().any(|m| {
                m.key == merged[1].key
                    && (m.to.0 - merged[1].to.0).abs() <= 5
                    && (m.to.1 - merged[1].to.1).abs() <= 5
            })
        {
            merged.remove(0);
        }
        (!merged.is_empty()).then_some(merged)
    }
}
