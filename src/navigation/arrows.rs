//! Detect gradient arrows independently of the hue of their head or tail.
//! All coordinates are local to the supplied image, in physical pixels.
use super::vision::Rect;
use crate::direction::{DOWN, LEFT, RIGHT, UP};
use image::RgbaImage;

mod rotation;
pub(super) use rotation::Confirmation;

const SIDE: usize = 32;
const MAX_CANDIDATES: usize = 64;

#[derive(Debug, Clone, Copy)]
pub(super) struct Arrow {
    pub key: u16,
    /// Clockwise degrees from the positive x-axis. A long arrow has no
    /// answer until its motion has been observed across several frames.
    pub angle: Option<f32>,
    pub bounds: Rect,
    pub score: u8,
    pub margin: u8,
}
impl Arrow {
    fn x(&self) -> u32 {
        self.bounds[0] + self.bounds[2] / 2
    }
    fn y(&self) -> u32 {
        self.bounds[1] + self.bounds[3] / 2
    }
    fn size(&self) -> u32 {
        let extent = self.bounds[2].max(self.bounds[3]);
        // A spinning arrow has a longer stem than its stationary neighbours.
        // Compare their icon sizes, not the length of the extended stem.
        if self.angle.is_some() {
            extent * 3 / 4
        } else {
            extent
        }
    }
    fn same_symbol(&self, other: &Self) -> bool {
        match (self.angle, other.angle) {
            (Some(_), Some(_)) => true,
            (None, None) => self.key == other.key,
            _ => false,
        }
    }
    fn overlaps(&self, other: &Self) -> bool {
        let reach = self.size().min(other.size()) * 2 / 5;
        self.x().abs_diff(other.x()) <= reach && self.y().abs_diff(other.y()) <= reach
    }
}
#[derive(Debug, Clone, Copy)]
pub(super) struct Sequence(pub [Arrow; 4]);
impl Sequence {
    pub fn keys(self) -> [u16; 4] {
        self.0.map(|a| a.key)
    }
    pub fn text(self) -> String {
        self.keys()
            .map(|k| match k {
                LEFT => "←",
                RIGHT => "→",
                UP => "↑",
                DOWN => "↓",
                _ => "?",
            })
            .join("  ")
    }
    pub fn min_score(self) -> u8 {
        self.0.iter().map(|a| a.score).min().unwrap_or(0)
    }
    pub fn rotating(self) -> bool {
        self.0.iter().any(|a| a.angle.is_some())
    }
    pub fn agrees(self, other: Self) -> bool {
        self.0.iter().zip(other.0).all(|(a, b)| {
            a.same_symbol(&b)
                && a.x().abs_diff(b.x()) <= a.size() / 2
                && a.y().abs_diff(b.y()) <= a.size() * 2 / 3
                && a.size().abs_diff(b.size()) <= a.size() / 2
        })
    }
    pub fn offset(&mut self, x: u32, y: u32) {
        for a in &mut self.0 {
            a.bounds[0] += x;
            a.bounds[1] += y;
        }
    }
    pub fn region(self, (width, height): (u32, u32)) -> Rect {
        let pad = self.0.iter().map(Arrow::size).max().unwrap_or(0);
        let (mut l, mut t, mut r, mut b) = (width, height, 0, 0);
        for a in self.0 {
            let [x, y, w, h] = a.bounds;
            l = l.min(x.saturating_sub(pad));
            t = t.min(y.saturating_sub(pad));
            r = r.max((x + w + pad).min(width));
            b = b.max((y + h + pad).min(height));
        }
        [l, t, r - l, b - t]
    }
}
#[derive(Debug, Default)]
pub(super) struct Detection {
    pub sequence: Option<Sequence>,
    pub candidates: Vec<Arrow>,
    pub conflict: Option<&'static str>,
    pub native_band: Option<Rect>,
    pub components: usize,
    pub best_rejected: u8,
}

fn compatible(row: &[Arrow]) -> bool {
    let size = row.iter().map(Arrow::size).sum::<u32>() / row.len() as u32;
    let ymin = row.iter().map(Arrow::y).min().unwrap();
    let ymax = row.iter().map(Arrow::y).max().unwrap();
    if ymax - ymin > size
        || row
            .iter()
            .any(|a| a.size() * 10 < size * 6 || a.size() * 10 > size * 14)
    {
        return false;
    }
    let mut min_gap = u32::MAX;
    let mut max_gap = 0;
    for pair in row.windows(2) {
        let gap = pair[1].x() - pair[0].x();
        min_gap = min_gap.min(gap);
        max_gap = max_gap.max(gap);
    }
    // A pair near the center can be much closer than the outer icons.
    // Allow the wider ratio only with strong, well-separated orientations.
    let strong = row.iter().all(|a| a.score >= 82 && a.margin >= 10);
    min_gap * 10 >= size * 13
        && max_gap <= size * 7
        && (10 * max_gap <= 27 * min_gap || (strong && 10 * max_gap <= 33 * min_gap))
}
impl Detection {
    pub fn reason(&self) -> &'static str {
        if let Some(reason) = self.conflict {
            reason
        } else if self.sequence.is_some_and(Sequence::rotating) {
            "rotating"
        } else if self.sequence.is_some() {
            "matched"
        } else if self.components == 0 {
            "no_components"
        } else if self.candidates.is_empty() {
            "shape_or_gradient"
        } else if self.candidates.len() < 4 {
            "incomplete"
        } else {
            "row_geometry"
        }
    }
    // Always include the full width to retain potential competing symbols.
    fn candidate_band(&self, (w, h): (u32, u32), max_size: u32) -> Option<Rect> {
        let size = self.candidates.iter().map(Arrow::size).max()?;
        let top = self.candidates.iter().map(Arrow::y).min()?;
        let bottom = self.candidates.iter().map(Arrow::y).max()?;
        let y = top.saturating_sub(2 * size);
        let height = h.min(bottom + 2 * size) - y;
        (size <= max_size && bottom - top <= size && u64::from(w) * u64::from(height) <= 1_200_000)
            .then_some([0, y, w, height])
    }
    pub(super) fn same_row(&self) -> bool {
        let row = &self.candidates;
        if row.len() != 4 {
            return false;
        }
        let size = row.iter().map(Arrow::size).sum::<u32>() / 4;
        let y = row.iter().map(Arrow::y).min().unwrap();
        row.iter()
            .all(|a| a.y() - y <= size && a.size() * 10 >= 6 * size && a.size() * 10 <= 14 * size)
            && row
                .windows(2)
                .all(|p| (size..=size * 7).contains(&(p[1].x() - p[0].x())))
    }
    fn resolve(&mut self) {
        self.candidates
            .sort_by_key(|a| std::cmp::Reverse((a.score, a.margin)));
        let mut selected: Vec<Arrow> = Vec::new();
        for a in self.candidates.drain(..) {
            if let Some(old) = selected.iter().find(|b| b.overlaps(&a)) {
                if !old.same_symbol(&a) && old.score - a.score <= 5 {
                    self.conflict = Some("orientation_conflict");
                }
            } else {
                selected.push(a);
            }
        }
        selected.sort_by_key(Arrow::x);
        self.candidates = selected;
        if self.conflict.is_some() {
            return;
        }
        // Do not choose an arbitrary subsequence from a row of five or more,
        // or a preferred row from two plausible prompts.
        for (index, a) in self.candidates.iter().enumerate() {
            let mut row = [*a; 4];
            let mut n = 1;
            for b in &self.candidates[index + 1..] {
                if b.x() - a.x() > a.size() * 18 {
                    break;
                }
                if b.y().abs_diff(a.y()) > a.size().max(b.size())
                    || a.size().max(b.size()) * 10 > a.size().min(b.size()) * 17
                {
                    continue;
                }
                if n == 4 {
                    if compatible(&row) && b.x() - row[3].x() <= a.size() * 7 {
                        self.conflict = Some("extra_symbol");
                    }
                    break;
                }
                row[n] = *b;
                n += 1;
            }
            if n == 4 && compatible(&row) {
                // A plausible extra symbol at either end makes the entire row
                // ambiguous, even when the first four gaps fail the ratio test.
                if self.candidates.iter().any(|extra| {
                    !row.iter().any(|known| extra.overlaps(known))
                        && row.iter().any(|known| {
                            let size = known.size().max(extra.size());
                            size * 10 <= 17 * known.size().min(extra.size())
                                && known.y().abs_diff(extra.y()) <= size
                                && known.x().abs_diff(extra.x()) <= 7 * size
                        })
                }) {
                    self.conflict = Some("extra_symbol");
                }
                if self.sequence.is_some() {
                    self.conflict.get_or_insert("multiple_rows");
                }
                self.sequence = Some(Sequence(row));
            }
        }
        if self.conflict.is_some() {
            self.sequence = None;
        }
    }
}

// An analytic arrow silhouette, oriented up then rotated into four directions.
// The widening head, the two exposed shoulders and the narrow stem all matter.
const fn silhouettes() -> [[u32; 4]; SIDE] {
    let mut masks = [[0u32; 4]; SIDE];
    let mut y = 0;
    while y < SIDE {
        let mut x = 0usize;
        while x < SIDE {
            let offset = (2 * x + 1).abs_diff(SIDE);
            if (y < 20 && offset * 100 <= 10 * SIDE + 82 * (2 * y + 1))
                || (y >= 20 && offset <= SIDE / 2)
            {
                masks[y][0] |= 1 << x;
                masks[x][1] |= 1 << (SIDE - 1 - y);
                masks[SIDE - 1 - y][2] |= 1 << (SIDE - 1 - x);
                masks[SIDE - 1 - x][3] |= 1 << y;
            }
            x += 1;
        }
        y += 1;
    }
    masks
}
const MASKS: [[u32; 4]; SIDE] = silhouettes();
const KEYS: [u16; 4] = [UP, RIGHT, DOWN, LEFT];

// Keep each chroma mask in the upper bits for scoring after the flood fill.
// Test all cuts on the same sampled pixel so the compiler can process a row
// in parallel. Only the native candidate band uses the dimmer cuts.
fn levels<const BYTES: usize>(out: &mut [u8], row: &[u8], refine: bool) {
    let pixels = row.as_chunks::<BYTES>().0;
    debug_assert_eq!(out.len(), pixels.len());
    let convert = |pixel: &[u8; BYTES]| {
        let [r, g, b, a] = [pixel[0], pixel[1], pixel[2], pixel[3]];
        let high = r.max(g).max(b);
        let chroma = high - r.min(g).min(b);
        let cut = |h, c| u8::from((a != 0) & (high >= h) & (chroma >= c));
        let mask = if refine {
            cut(82, 60) | (cut(125, 92) << 1) | (cut(140, 115) << 2) | (cut(110, 65) << 3)
        } else {
            cut(133, 81)
                | (cut(155, 101) << 1)
                | (cut(177, 139) << 2)
                | (if BYTES == 4 { cut(165, 120) << 3 } else { 0 })
        };
        mask | (mask << 4)
    };
    // Flat backgrounds are common. Collapse only identical groups from
    // this row, including alpha. Mixed groups still evaluate every sample.
    let (blocks, tail) = out.as_chunks_mut::<16>();
    let (source, rest) = pixels.as_chunks::<16>();
    for (dst, block) in blocks.iter_mut().zip(source) {
        if block.iter().all(|p| p == &block[0]) {
            dst.fill(convert(&block[0]));
        } else {
            for i in 0..16 {
                dst[i] = convert(&block[i]);
            }
        }
    }
    for (v, pixel) in tail.iter_mut().zip(rest) {
        *v = convert(pixel);
    }
}

#[derive(Default)]
pub(super) struct Detector {
    levels: Vec<u8>,
    stack: Vec<usize>,
}
impl Detector {
    /// Flood one horizontal span at a time, using a one-pixel sentinel border.
    /// This keeps scratch storage bounded even for large solid backgrounds.
    fn component(&mut self, first: usize, stride: usize, bit: u8) -> (Rect, usize) {
        let (mut l, mut t, mut r, mut b, mut area) = (usize::MAX, usize::MAX, 0, 0, 0);
        self.stack.clear();
        self.stack.push(first);
        while let Some(k) = self.stack.pop() {
            if self.levels[k] & bit == 0 {
                continue;
            }
            let mut start = k;
            while self.levels[start - 1] & bit != 0 {
                start -= 1;
            }
            let mut end = k;
            while self.levels[end + 1] & bit != 0 {
                end += 1;
            }
            let row = k / stride;
            l = l.min(start % stride);
            r = r.max(end % stride);
            t = t.min(row);
            b = b.max(row);
            area += end - start + 1;
            for level in &mut self.levels[start..=end] {
                *level &= !bit;
            }
            for base in [start - stride, start + stride] {
                let mut inside = false;
                for j in base - 1..=base + (end - start) + 1 {
                    let hit = self.levels[j] & bit != 0;
                    if hit && !inside {
                        self.stack.push(j);
                    }
                    inside = hit;
                }
            }
        }
        (
            [
                (l - 1) as u32,
                (t - 1) as u32,
                (r - l + 1) as u32,
                (b - t + 1) as u32,
            ],
            area,
        )
    }
    fn classify(
        &self,
        im: &RgbaImage,
        bounds: Rect,
        bit: u8,
        stride: usize,
        step: usize,
        result: &mut Detection,
    ) {
        let [l, t, w, h] = bounds.map(|v| v as usize);
        let mut overlap = [0u32; 4];
        let mut union = [0u32; 4];
        for (y, shapes) in MASKS.iter().enumerate() {
            let row = (t + 1 + (2 * y + 1) * h / (2 * SIDE)) * stride + l + 1;
            let mut mask = 0u32;
            for x in 0..SIDE {
                let col = (2 * x + 1) * w / (2 * SIDE);
                if self.levels[row + col] & (bit << 4) != 0 {
                    mask |= 1 << x;
                }
            }
            for d in 0..4 {
                overlap[d] += (mask & shapes[d]).count_ones();
                union[d] += (mask | shapes[d]).count_ones();
            }
        }
        let scores = std::array::from_fn::<_, 4, _>(|d| (1000 * overlap[d]) / union[d]);
        let mut order = [0, 1, 2, 3];
        order.sort_unstable_by_key(|&d| std::cmp::Reverse(scores[d]));
        let d = order[0];
        let score = scores[d];
        let margin = score - scores[order[1]];
        let bounds = [l * step, t * step, w * step, h * step].map(|k| k as u32);
        let delta = |y0: usize| {
            let mut rgb = [0i32; 3];
            for y in y0..y0 + 4 {
                for x in 13..19 {
                    let (u, v) = match d {
                        0 => (x, y),
                        1 => (31 - y, x),
                        2 => (31 - x, 31 - y),
                        _ => (y, 31 - x),
                    };
                    let px = (l + (2 * u + 1) * w / 64) * step;
                    let py = (t + (2 * v + 1) * h / 64) * step;
                    let pixel = im[(px as u32, py as u32)].0;
                    for j in 0..3 {
                        rgb[j] += i32::from(pixel[j]);
                    }
                }
            }
            rgb.map(|v| v / 24)
        };
        // With a softened or stretched icon both rotations may score well.
        // Only accept the tighter margin for a very close silhouette and
        // a strong gradient from tip to stem.
        let regular = score >= 770 && margin >= 60;
        let softened = score >= 810 && margin >= 36;
        if regular || softened {
            let head = delta(5);
            let tail = delta(25);
            let gradient: i32 = head.iter().zip(tail).map(|(a, b)| (a - b).pow(2)).sum();
            if gradient >= if regular { 70 * 70 } else { 115 * 115 } {
                result.candidates.push(Arrow {
                    bounds,
                    key: KEYS[d],
                    angle: None,
                    score: (score / 10) as u8,
                    margin: (margin / 10) as u8,
                });
                return;
            }
        }
        result.best_rejected = result.best_rejected.max((score / 10) as u8);
    }
    pub fn read(&mut self, im: &RgbaImage) -> Detection {
        let (w, h) = im.dimensions();
        if u64::from(w) * u64::from(h) <= 1_200_000 {
            return self.native(im);
        }
        let coarse = self.search(im, 2, false);
        // A two-pixel sample grid can lose a shoulder and reverse the
        // apparent tip. Require a native read for ambiguous spinning icons.
        let rotating = coarse.candidates.iter().any(|a| a.angle.is_some());
        let recheck_angle = rotating
            && (coarse.conflict == Some("orientation_conflict")
                || coarse
                    .candidates
                    .iter()
                    .any(|a| a.angle.is_some() && a.margin < 14));
        if (coarse.conflict.is_some()
            && !(rotating && coarse.conflict == Some("orientation_conflict")))
            || (coarse.sequence.is_some() && !recheck_angle)
            || !(1..=4).contains(&coarse.candidates.len())
        {
            return coarse;
        }
        // If subsampling lost an edge on a small icon, revisit just the
        // candidate band at native resolution. Keep the full width so extra
        // symbols and missing end arrows are visible. Never guess a direction.
        let Some([_, y, _, height]) = coarse.candidate_band((w, h), 240) else {
            return coarse;
        };
        let band = image::imageops::crop_imm(im, 0, y, w, height).to_image();
        let mut details = self.native(&band);
        details.native_band = Some([0, y, w, height]);
        for a in &mut details.candidates {
            a.bounds[1] += y;
        }
        details.components += coarse.components;
        if details.sequence.is_none() && coarse.conflict.is_some() && details.conflict.is_none() {
            details.conflict = coarse.conflict;
        }
        if let Some(seq) = &mut details.sequence {
            seq.offset(0, y);
            if !coarse
                .candidates
                .iter()
                .all(|old| seq.0.iter().any(|a| a.overlaps(old) && a.same_symbol(old)))
            {
                details.conflict = Some("scale_conflict");
                details.sequence = None;
            }
        }
        details
    }
    fn native(&mut self, im: &RgbaImage) -> Detection {
        let mut found = self.search(im, 1, false);
        // Small translucent arrows can lose their tails at a fixed colour
        // cutoff. Revisit only a plausible row in this same captured frame.
        if found.conflict.is_some() || !(1..=3).contains(&found.candidates.len()) {
            return found;
        }
        let Some(rect @ [_, y, w, height]) = found.candidate_band(im.dimensions(), 48) else {
            return found;
        };
        let band = image::imageops::crop_imm(im, 0, y, w, height).to_image();
        let extra = self.search(&band, 1, true);
        found.native_band = Some(rect);
        found.components += extra.components;
        found.best_rejected = found.best_rejected.max(extra.best_rejected);
        found.conflict = extra.conflict;
        if found.candidates.len() + extra.candidates.len() > MAX_CANDIDATES {
            found.conflict = Some("candidate_limit");
            return found;
        }
        for mut a in extra.candidates {
            a.bounds[1] += y;
            if found
                .candidates
                .iter()
                .any(|b| b.overlaps(&a) && !b.same_symbol(&a))
            {
                found.conflict = Some("orientation_conflict");
            }
            found.candidates.push(a);
        }
        found.resolve();
        if found.sequence.is_some() && found.candidates.len() != 4 {
            found.sequence = None;
            found.conflict = Some("extra_symbol");
        }
        found.check_coverage(im);
        found
    }

    fn scan_components(
        &mut self,
        im: &RgbaImage,
        step: usize,
        bit: u8,
        allow_long: bool,
        result: &mut Detection,
    ) {
        let cols = im.width() as usize / step;
        let rows = im.height() as usize / step;
        let stride = cols + 2;
        let mut at = 0;
        while let Some(first) = super::vision::next_component(&self.levels, at, bit) {
            at = first + 1;
            let (bounds @ [x, y, w, h], count) = self.component(first, stride, bit);
            if x == 0
                || y == 0
                || x + w >= cols as u32
                || y + h >= rows as u32
                || w.max(h) * step as u32 > 240
            {
                continue;
            }
            let area = (w * h) as usize;
            let regular = w.min(h) * step as u32 >= 16
                && w.max(h) * 10 <= w.min(h) * 16
                && (31 * area..=81 * area).contains(&(count * 100));
            let long = allow_long
                && w.min(h) >= 7
                && w.min(h) * step as u32 >= 12
                && w.max(h) * 10 <= w.min(h) * 27
                && (29 * area..=64 * area).contains(&(count * 100));
            if !regular && !long {
                continue;
            }
            result.components += 1;
            if result.components > 2048 || result.candidates.len() >= MAX_CANDIDATES {
                result.conflict = Some("candidate_limit");
                result.candidates.clear();
                return;
            }
            if long {
                if let Some(arrow) = self.long_arrow(im, bounds, stride, step, bit) {
                    result.candidates.push(arrow);
                    continue;
                }
            }
            if regular {
                self.classify(im, bounds, bit, stride, step, result);
            }
        }
    }

    fn search(&mut self, im: &RgbaImage, step: usize, refine: bool) -> Detection {
        let mut result = Detection::default();
        let (w, h) = im.dimensions();
        if w < 80 || h < 16 {
            return result;
        }
        let (cols, rows) = (w as usize / step, h as usize / step);
        let stride = cols + 2;
        self.levels.resize((rows + 2) * stride, 0);
        // The flood fill needs a zero border. Every interior byte is
        // overwritten, including masked pixels and sub-threshold colors.
        self.levels[..stride].fill(0);
        self.levels[(rows + 1) * stride..].fill(0);
        for (line, row) in self.levels[stride..]
            .chunks_exact_mut(stride)
            .take(rows)
            .zip(im.as_raw().chunks_exact(w as usize * 4).step_by(step))
        {
            line[0] = 0;
            line[stride - 1] = 0;
            let out = &mut line[1..stride - 1];
            if step == 2 {
                levels::<8>(out, row, refine);
            } else {
                levels::<4>(out, row, refine);
            }
        }
        for bit in [2u8, 4, 1, 8] {
            if bit == 8 && !refine {
                if step != 1 || result.candidates.len() < 2 {
                    break;
                }
                result.resolve();
                if result.conflict.is_some() || !(2..=3).contains(&result.candidates.len()) {
                    break;
                }
            }
            // Look for long arrows on a hue-independent cut even when the
            // other symbols make up a static row. A fifth symbol must veto it.
            self.scan_components(im, step, bit, bit == 4 && !refine, &mut result);
            if result.conflict.is_some() {
                return result;
            }
        }
        if result.sequence.is_none() && result.conflict.is_none() {
            result.resolve();
        }
        if !refine && result.conflict.is_none() && result.sequence.is_none() {
            self.find_rotating(im, step, &mut result);
        }
        result.check_coverage(im);
        result
    }
}
impl Detection {
    fn check_coverage(&mut self, im: &RgbaImage) {
        // Captured pixels belonging to a covering window are deliberately
        // made transparent. Even a small hole can change an arrow's tip.
        let row = self.sequence.or_else(|| {
            let four: [Arrow; 4] = self.candidates.as_slice().try_into().ok()?;
            (self.conflict.is_none() && self.same_row()).then_some(Sequence(four))
        });
        if let Some(sequence) = row {
            let [l, t, w, h] = sequence.region(im.dimensions());
            if !crate::image_match::visible_rect(im, [l, t, w, h]) {
                self.conflict = Some("masked_prompt");
                self.sequence = None;
            }
        }
    }
}
#[cfg(test)]
pub(super) mod tests;
