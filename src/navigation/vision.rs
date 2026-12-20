use super::plan::{Action, Move, Terrain};
use image::RgbaImage;
pub type Point = (i32, i32);
pub type Rect = [u32; 4];
#[derive(Default, Debug, Clone, PartialEq)]
pub struct Scene {
    pub frame: Rect,
    pub player: Option<Point>,
    pub goal: Option<Point>,
    pub ambiguous: bool,
    pub tracked: bool,
    pub terrain: Terrain,
}
fn edge(p: [u8; 4]) -> bool {
    let [r, g, b, a] = p;
    a > 0 && r >= 168 && g >= 177 && b >= 181 && r.abs_diff(b) < 46
}

// Skip empty spans in both marker and arrow masks. Each flood fill clears
// bits, so inspect the current mask again before starting the next component.
#[inline]
pub(super) fn next_component(mask: &[u8], mut at: usize, bit: u8) -> Option<usize> {
    let bits = u64::from_ne_bytes([bit; 8]);
    while at + 8 <= mask.len() {
        let word = u64::from_le_bytes(mask[at..at + 8].try_into().unwrap()) & bits;
        if word != 0 {
            return Some(at + word.trailing_zeros() as usize / 8);
        }
        at += 8;
    }
    (at..mask.len()).find(|&i| mask[i] & bit != 0)
}

#[derive(Default)]
struct Markers {
    player: Option<Point>,
    goal: Option<Point>,
    ambiguous: bool,
}
impl Markers {
    fn add(&mut self, kind: u8, point: Point) {
        if kind == 1 {
            self.ambiguous |= self.player.replace(point).is_some();
        } else if let Some((x, y)) = self.goal {
            self.ambiguous |= (x - point.0).abs() > 5 || (y - point.1).abs() > 5;
        } else {
            self.goal = Some(point);
        }
    }
}

// A player can cut one tip off a hollow diamond. The bounding box then
// moves away from the player. Use the axis through the two opposite tips
// only when a third tip and the remaining outline support that centre.
fn diamond_center(pixels: &[usize], stride: usize, bounds: [usize; 4], center: Point) -> Point {
    let [l, t, r, b] = bounds;
    let horizontal = r - l > b - t;
    let (start, end, axis, mid) = if horizontal {
        (l, r, center.0, center.1)
    } else {
        (t, b, center.1, center.0)
    };
    let radius = (end - start) as i32 / 2;
    let coords = |k: usize| {
        let (x, y) = (k % stride, k / stride);
        if horizontal {
            (x, y as i32)
        } else {
            (y, x as i32)
        }
    };
    // Both extremes exist by construction, as the bounds came from this component.
    let mut low = i32::MAX;
    let mut high = i32::MIN;
    for &k in pixels {
        let (a, c) = coords(k);
        if a == start || a == end {
            low = low.min(c);
            high = high.max(c);
        }
    }
    let cross = (low + high + 1) / 2;
    if high - low > 2 || cross == mid {
        return center;
    }
    let mut third = false;
    for &k in pixels {
        let (a, c) = coords(k);
        let offset = (a as i32 - axis).abs();
        let depth = (c - cross).abs();
        if !(radius * 3 / 4..=radius + 1).contains(&(offset + depth)) {
            return center;
        }
        third |= offset <= 1 && depth >= radius - 1;
    }
    if !third {
        center
    } else if horizontal {
        (axis, cross)
    } else {
        (cross, axis)
    }
}

// The workshop's position marker has a pale circular rim and the goal has
// a diamond rim. Probe a band instead of one pixel to allow for resampling.
fn outlined(im: &RgbaImage, [ox, oy, w, h]: Rect, point: Point, kind: u8, size: usize) -> bool {
    let scale = (w as f32 / 414.).max(0.45);
    if !(5.0..=20.0).contains(&(size as f32 / scale)) {
        return false;
    }
    let mut hits = 0;
    for (u, v) in [(1., 0.), (0.924, 0.383), (0.707, 0.707), (0.383, 0.924)] {
        let norm = if kind == 1 { 1. } else { u + v };
        for (a, b) in [(u, v), (-v, u), (-u, -v), (v, -u)] {
            let observed = (if kind == 1 { 8..=13 } else { 9..=15 }).any(|radius| {
                let dx = (radius as f32 * a * scale / norm).round() as i32;
                let sy = if w < 235 { scale } else { h as f32 / 175. };
                let dy = (radius as f32 * b * sy / norm).round() as i32;
                let (x, y) = (point.0 + dx, point.1 + dy);
                if x < 2 || x + 2 >= w as i32 || y < 2 || y + 2 >= h as i32 {
                    return false;
                }
                let [r, g, b, _] = im[(ox + x as u32, oy + y as u32)].0;
                let lo = r.min(g).min(b);
                lo > 90 && r.max(g).max(b) - lo < 60
            });
            hits += usize::from(observed);
        }
    }
    hits >= 9
}
// A title panel or tooltip can itself have a long white border. Find a few
// distinct frames before deciding which one actually contains a map.
fn borders(im: &RgbaImage, known_size: bool) -> Vec<Rect> {
    let (w, h) = im.dimensions();
    let mut found: Vec<Rect> = Vec::new();
    let hit = |x, y| edge(im.get_pixel(x, y).0);
    for top in 0..h.saturating_sub(60) {
        let mut x = 0;
        while x < w {
            while x < w && !hit(x, top) {
                x += 1;
            }
            let start = x;
            while x < w && hit(x, top) {
                x += 1;
            }
            if x - start < 130 {
                continue;
            }
            let mid = (x + start) / 2;
            // Skip solid panels and consecutive rows of the same thick border.
            if found
                .iter()
                .any(|&[a, b, c, _]| b.abs_diff(top) <= 6 && (a + c / 2).abs_diff(mid) <= 24)
                || (1..=8).filter(|i| hit(mid, top + 7 * i)).count() >= 7
            {
                continue;
            }
            for bot in top + 60..h.min(top + x - start + 42) {
                if !hit(mid, bot) || !hit(mid - 40, bot) || !hit(mid + 40, bot) {
                    continue;
                }
                let side = |at: u32| {
                    (at.saturating_sub(23)..w.min(at + 24))
                        .filter(|&col| {
                            (1..=8)
                                .filter(|i| hit(col, top + (bot - top) * i / 9))
                                .count()
                                >= 7
                        })
                        .min_by_key(|col| {
                            if x - start < 235 {
                                col.abs_diff(at)
                            } else {
                                *col
                            }
                        })
                };
                if let (Some(l), Some(r)) = (side(start), side(x - 1)) {
                    if r < l + 145 {
                        continue;
                    }
                    if (l + 16..r - 16).step_by(4).filter(|&k| hit(k, bot)).count() as u32 * 400
                        < (r - l - 32) * 86
                    {
                        continue;
                    }
                    let frame = [l, top, r - l + 1, bot - top + 1];
                    if known_size && frame == [0, 0, w, h] {
                        return vec![frame];
                    }
                    found.push(frame);
                    if found.len() >= 8 {
                        return found;
                    }
                    break;
                }
            }
        }
    }
    found
}
#[derive(Default)]
pub struct Vision {
    mask: Vec<u8>,
    queue: Vec<usize>,
    previous: Option<(u32, u32, Terrain)>,
    border_count: usize,
    covered_count: usize,
}

/// Bounded diagnostics on failed frames only. Keep aggregate counts, never
/// pixel values. The odd stride avoids repeatedly sampling the same column.
pub(super) fn sample_quality(im: &RgbaImage) -> String {
    let mut samples = 0;
    let mut dark = 0;
    let mut masked = 0;
    let stride = (im.as_raw().len() / 4 / 4096) | 1;
    for p in im.as_raw().chunks_exact(4).step_by(stride) {
        samples += 1;
        if p[3] == 0 {
            masked += 1;
        } else if p[0].max(p[1]).max(p[2]) <= 8 {
            dark += 1;
        }
    }
    format!("samples={samples} dark_samples={dark} masked_samples={masked}")
}
impl Vision {
    pub fn miss(&self, im: &RgbaImage) -> String {
        let reason = if self.border_count == 0 {
            "no_border"
        } else if self.covered_count == self.border_count {
            "masked_map"
        } else {
            "no_map_features"
        };
        format!(
            "reason={reason} size={:?} borders={} covered={} {}",
            im.dimensions(),
            self.border_count,
            self.covered_count,
            sample_quality(im)
        )
    }
    pub fn forget_terrain(&mut self) {
        self.previous = None;
    }

    // A full search after releasing a stalled key must not erase the
    // strand the player just covered. Preserve only that connection. The
    // next frame still needs the same registered ledges and marker overlap.
    pub(super) fn review_transition(&mut self, step: Move, last: &Scene) {
        let strand = last.pair().and_then(|(p, _)| {
            let r = last.terrain.hanging_rope(p)?;
            let end = match step.action {
                Action::Climb | Action::Ascend => r.upper,
                Action::Descend => r.lower,
                _ => return None,
            };
            (!last.tracked && r.x.abs_diff(step.to.0) <= 1 && last.terrain.on(step.to) == Some(end))
                .then_some(r)
        });
        self.retain_strand(strand);
    }

    pub(super) fn retain_strand(&mut self, strand: Option<super::plan::Rope>) {
        if let (Some(r), Some((_, _, map))) = (strand, self.previous.as_mut()) {
            map.ropes.retain(|&old| old == r);
        } else {
            self.forget_terrain();
        }
    }
    // A pasted crop may be missing the left margin. Require the three
    // remaining edges plus registered terrain. Never use this for live input.
    pub(super) fn clipped_sample(&mut self, im: &RgbaImage) -> Option<Scene> {
        let (w, h) = im.dimensions();
        if !(245..=700).contains(&w) || !(90..=360).contains(&h) {
            return None;
        }
        let horizontal = |y| (0..w - 25).step_by(4).all(|x| edge(im[(x, y)].0));
        let top = (0..h - 89).find(|&y| horizontal(y))?;
        let bottom = (top + 89..h).find(|&y| horizontal(y))?;
        let height = bottom - top + 1;
        let right =
            (w - 24..w).find(|&x| (1..=8).all(|i| edge(im[(x, top + height * i / 9)].0)))?;
        let width = (height * 418 + 79) / 158;
        let pad = width.checked_sub(right + 1)?;
        if !(1..=12).contains(&pad) {
            return None;
        }
        let mut view = RgbaImage::from_pixel(width, height, image::Rgba([0, 0, 0, 255]));
        image::imageops::replace(&mut view, im, pad as i64, -(top as i64));
        let mut scene = self.read_region(&view, [0, 0, width, height], None)?;
        if !scene.terrain.anchored || scene.player.is_none() {
            return None;
        }
        let shift = |x: i32| (x - pad as i32).max(0);
        for r in &mut scene.terrain.ropes {
            r.x = shift(r.x)
        }
        for s in &mut scene.terrain.shelves {
            s.l = shift(s.l);
            s.r = shift(s.r)
        }
        for p in [&mut scene.player, &mut scene.goal].into_iter().flatten() {
            p.0 = shift(p.0)
        }
        scene.frame = [0, top, right + 1, height];
        Some(scene)
    }
    pub fn read(&mut self, im: &RgbaImage) -> Option<Scene> {
        let previous = self.previous.take();
        let mut best: Option<Scene> = None;
        let mut best_rank = 0;
        let known_size = previous
            .as_ref()
            .is_some_and(|(w, h, _)| (*w, *h) == im.dimensions());
        let frames = borders(im, known_size);
        self.border_count = frames.len();
        self.covered_count = 0;
        for frame in frames {
            let prior = previous
                .as_ref()
                .filter(|(w, h, _)| frame == [0, 0, *w, *h] && known_size)
                .map(|(_, _, t)| t);
            let Some(s) = self.read_region(im, frame, prior) else {
                self.covered_count += 1;
                continue;
            };
            if s.terrain.shelves.is_empty() && s.player.is_none() && s.goal.is_none() {
                continue;
            }
            let rank = if s.terrain.anchored {
                3
            } else if !s.terrain.shelves.is_empty() && s.player.is_some() {
                2
            } else {
                1
            };
            if rank > best_rank {
                best = Some(s);
                best_rank = rank;
            } else if rank == best_rank {
                // Never prefer the panel that happens to have a purple dot.
                if let Some(prior) = best.as_mut() {
                    prior.ambiguous = true;
                }
            }
        }
        let mut s = best?;
        let [_, _, w, h] = s.frame;
        // Faint strands can appear and disappear behind a moving background.
        // Only blend scores for the same physical connection on matching maps.
        if let Some((pw, ph, old)) = previous {
            if (pw, ph) == (w, h) && s.terrain.consistent_with(&old) {
                if s.terrain.anchored
                    && !s.ambiguous
                    && old.shelves.len() == s.terrain.shelves.len()
                {
                    // Registered geometry is stable. Keep an observed connection
                    // only while a marker overlaps its column and vertical span.
                    let radius = (w as i32 * 14 / 414).max(6);
                    for r in &old.ropes {
                        if old.shelves[r.upper] != s.terrain.shelves[r.upper]
                            || old.shelves[r.lower] != s.terrain.shelves[r.lower]
                        {
                            continue;
                        }
                        if s.terrain.ropes.iter().any(|a| {
                            a.upper == r.upper && a.lower == r.lower && (a.x - r.x).abs() <= 3
                        }) {
                            continue;
                        }
                        if [s.player, s.goal].into_iter().flatten().any(|(x, y)| {
                            (x - r.x).abs() <= radius
                                && y >= old.shelves[r.upper].y - radius
                                && y <= old.shelves[r.lower].y + radius
                        }) {
                            s.terrain.ropes.push(*r);
                        }
                    }
                }
                for r in &mut s.terrain.ropes {
                    if let Some(a) = old.ropes.iter().find(|a| {
                        (a.x - r.x).abs() <= 3
                            && (old.shelves[a.upper].y - s.terrain.shelves[r.upper].y).abs() <= 3
                            && (old.shelves[a.lower].y - s.terrain.shelves[r.lower].y).abs() <= 3
                    }) {
                        r.score = ((u16::from(a.score) * 3 + u16::from(r.score) + 2) / 4) as u8;
                    }
                }
            }
        }
        self.previous = (!s.ambiguous).then(|| (w, h, s.terrain.clone()));
        Some(s)
    }
    fn read_region(
        &mut self,
        im: &RgbaImage,
        frame: Rect,
        prior: Option<&Terrain>,
    ) -> Option<Scene> {
        let [x, y, w, h] = frame;
        let mut s = Scene {
            frame,
            ..Default::default()
        };
        let stride = w as usize;
        let mut all = Markers::default();
        let mut workshop = Markers::default();
        let mut small_goal = Markers::default();
        self.mask.resize((w * h) as usize, 0);
        for (j, line) in self.mask.chunks_exact_mut(stride).enumerate() {
            let offset = ((y as usize + j) * im.width() as usize + x as usize) * 4;
            let row = &im.as_raw()[offset..offset + stride * 4];
            // Even a masked border invalidates the frame. Test alpha separately
            // so that the colour classification loop has no early exits.
            if row.chunks_exact(4).any(|pixel| pixel[3] == 0) {
                return None;
            }
            if j < 4 || j + 4 >= h as usize {
                line.fill(0);
                continue;
            }
            line[..4].fill(0);
            line[stride - 4..].fill(0);
            for (out, pixel) in line[4..stride - 4]
                .iter_mut()
                .zip(row[16..].chunks_exact(4))
            {
                let (r, g, b) = (pixel[0], pixel[1], pixel[2]);
                let yellow = (r >= 172) & (g > 164) & (b < 80) & (r.saturating_sub(b) > 110);
                let purple = (r >= 172)
                    & (b >= 193)
                    & (g < 157)
                    & (b.saturating_sub(g) > 75)
                    & (r.saturating_sub(g) > 58);
                *out = u8::from(yellow) | (u8::from(purple) << 1);
            }
        }
        let mut at = 0;
        while let Some(first) = next_component(&self.mask, at, 3) {
            at = first + 1;
            let kind = self.mask[first];
            let mut l = stride;
            let mut r = 0;
            let mut t = h as usize;
            let mut b = 0;
            self.mask[first] = 0;
            self.queue.clear();
            self.queue.push(first);
            let mut idx = 0;
            while idx < self.queue.len() {
                let k = self.queue[idx];
                idx += 1;
                let (i, j) = (k % stride, k / stride);
                l = l.min(i);
                r = r.max(i);
                t = t.min(j);
                b = b.max(j);
                for row in [k - stride, k, k + stride] {
                    for n in row - 1..=row + 1 {
                        if self.mask[n] == kind {
                            self.mask[n] = 0;
                            self.queue.push(n);
                        }
                    }
                }
            }
            let (dx, dy) = (r - l + 1, b - t + 1);
            // Resampling a small diamond can leave just 20-21 colour pixels.
            // Only the outlined, registered-map pass can accept that footprint.
            let small_diamond = kind == 2 && dx == 6 && dy == 6 && idx >= 20;
            if (idx < 22 && !small_diamond)
                || dx.min(dy) < 6
                || dx.max(dy) > 42
                || dx.max(dy) * 10 > 17 * dx.min(dy)
            {
                continue;
            }
            let pt = (((l + r).div_ceil(2)) as i32, ((t + b).div_ceil(2)) as i32);
            let fill = idx * 100 / (dx * dy);
            if (kind == 1 && (56..=95).contains(&fill) && dx.max(dy) <= 30)
                || (kind == 2 && (13..80).contains(&fill))
            {
                if idx < 22 {
                    if outlined(im, frame, pt, kind, dx.max(dy)) {
                        small_goal.add(kind, pt);
                    }
                    continue;
                }
                let point = if kind == 2 && dx != dy && fill < 40 {
                    diamond_center(&self.queue, stride, [l, t, r, b], pt)
                } else {
                    pt
                };
                all.add(kind, point);
                if !workshop.ambiguous && outlined(im, frame, point, kind, dx.max(dy)) {
                    workshop.add(kind, point);
                }
            }
        }
        let crossing = all
            .player
            .filter(|_| !all.ambiguous)
            .zip(prior)
            .map(|(player, old)| (player, all.goal, old));
        s.terrain = Terrain::detect(im, frame, [workshop.player, workshop.goal], crossing);
        // A weak candidate must not establish the terrain or hide a portal.
        if s.terrain.marker_overlap > 0 {
            if let Some(pt) = small_goal.goal {
                workshop.add(2, pt);
                workshop.ambiguous |= small_goal.ambiguous;
            }
        }
        let chosen = if s.terrain.anchored { workshop } else { all };
        s.player = chosen.player;
        s.goal = chosen.goal;
        s.ambiguous = chosen.ambiguous;
        Some(s)
    }
}
