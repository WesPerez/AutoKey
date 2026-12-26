//! Long arrows have a thin stem and a pronounced shoulder. Fit their principal
//! axis before testing both possible directions of the head along that axis.
use super::{Arrow, Detection, Detector, Rect, RgbaImage, Sequence, MAX_CANDIDATES};
use crate::direction::{DOWN, LEFT, RIGHT, UP};
use std::time::{Duration, Instant};

const FIXED_CONFIRMATION: Duration = Duration::from_millis(125);
const MAX_SAMPLE_GAP: Duration = Duration::from_millis(75);

impl Detector {
    // Separate saturated symbols from the blue/cyan backdrop which can merge
    // with an arrow in an ordinary chroma mask. The lower bit is consumed by
    // the flood fill, the upper copy is retained for shape scoring.
    pub(super) fn find_rotating(&mut self, im: &RgbaImage, step: usize, found: &mut Detection) {
        let cols = im.width() as usize / step;
        let rows = im.height() as usize / step;
        let stride = cols + 2;
        for (line, row) in self.levels[stride..]
            .chunks_exact_mut(stride)
            .take(rows)
            .zip(
                im.as_raw()
                    .chunks_exact(im.width() as usize * 4)
                    .step_by(step),
            )
        {
            for (dst, p) in line[1..=cols].iter_mut().zip(row.chunks_exact(4 * step)) {
                let [r, g, b, a] = [p[0], p[1], p[2], p[3]];
                let high = r.max(g).max(b);
                *dst = u8::from(a != 0 && high >= 155 && high - g.min(b) >= 96) * 0x11;
            }
        }
        let mut extra = Detection::default();
        self.scan_components(im, step, 1, true, &mut extra);
        if extra.conflict.is_some()
            || extra.candidates.len() + found.candidates.len() > MAX_CANDIDATES
        {
            found.conflict = Some("candidate_limit");
            return;
        }
        if extra
            .candidates
            .iter()
            .chain(&found.candidates)
            .any(|a| a.angle.is_some())
        {
            found.components += extra.components;
            found.candidates.extend(extra.candidates);
            found.resolve();
        }
    }

    pub(super) fn long_arrow(
        &self,
        im: &RgbaImage,
        bounds: Rect,
        stride: usize,
        step: usize,
        bit: u8,
    ) -> Option<Arrow> {
        let [l, t, w, h] = bounds.map(|k| k as usize);
        let hit =
            |x: usize, y: usize| self.levels[(t + y + 1) * stride + l + x + 1] & (bit << 4) != 0;
        let (mut n, mut sx, mut sy, mut xx, mut xy, mut yy) = (0., 0., 0., 0., 0., 0.);
        for y in 0..h {
            for x in 0..w {
                if hit(x, y) {
                    let (x, y) = (x as f32, y as f32);
                    n += 1.;
                    sx += x;
                    sy += y;
                    xx += x * x;
                    xy += x * y;
                    yy += y * y;
                }
            }
        }
        let (cx, cy) = (sx / n, sy / n);
        xx = xx / n - cx * cx;
        yy = yy / n - cy * cy;
        xy = xy / n - cx * cy;
        // The major variance is normally about ten times the minor variance.
        let spread = (xx - yy).hypot(2. * xy);
        if spread < 0.65 * (xx + yy) || spread > 0.93 * (xx + yy) {
            return None;
        }
        let angle = (2. * xy).atan2(xx - yy) * 0.5;
        let (sin, cos) = angle.sin_cos();
        let length = (6.6 * (xx + yy + spread)).sqrt();
        let mut overlap = [0u32; 2];
        let mut union = [0u32; 2];
        let mut ends = [[0i32; 3]; 2];
        let mut pixels = [0i32; 2];
        for y in 0..h {
            for x in 0..w {
                let (dx, dy) = (x as f32 - cx, y as f32 - cy);
                let u = (dx * cos + dy * sin) / length;
                let v = (dy * cos - dx * sin).abs() / length;
                let inside = hit(x, y);
                for (i, axis) in [u, -u].into_iter().enumerate() {
                    let depth = 0.48 - axis;
                    let shape = (0.0..=1.0).contains(&depth)
                        && v <= if depth < 0.30 {
                            0.025 + depth * 0.82
                        } else {
                            0.11
                        };
                    overlap[i] += u32::from(inside && shape);
                    union[i] += u32::from(inside || shape);
                }
                if inside && u.abs() > 0.23 {
                    let end = usize::from(u > 0.);
                    let rgb = im[(((l + x) * step) as u32, ((t + y) * step) as u32)].0;
                    for (sum, c) in ends[end].iter_mut().zip(rgb) {
                        *sum += i32::from(c);
                    }
                    pixels[end] += 1;
                }
            }
        }
        let scores = [0, 1].map(|i| 100 * overlap[i] / union[i].max(1));
        let best = usize::from(scores[1] > scores[0]);
        let margin = scores[0].abs_diff(scores[1]);
        // On a half-resolution mask the shoulders may shrink to one pixel
        // and exchange head and tail. Reject a weak lead over the opposite
        // direction so the native band or a cleaner cut can settle it.
        if scores[best] < 74 || margin < 10 || pixels.contains(&0) {
            return None;
        }
        let gradient: i32 = (0..3)
            .map(|k| (ends[0][k] / pixels[0] - ends[1][k] / pixels[1]).pow(2))
            .sum();
        if gradient < 90 * 90 {
            return None;
        }
        Some(Arrow {
            bounds: bounds.map(|v| v * step as u32),
            key: 0,
            angle: Some(angle.to_degrees() + 180. * best as f32),
            score: scores[best] as u8,
            margin: margin as u8,
        })
    }
}
// Consecutive animation poses in the recordings are about 12–15 degrees
// apart. The backward part of the shake lasts just one or two such steps.
#[derive(Default)]
struct Spin {
    last: Option<f32>,
    travel: f32,
    steps: u8,
    reverse: Option<(f32, Instant)>,
    answer: Option<u16>,
}

pub(super) fn delta(from: f32, to: f32) -> f32 {
    (to - from + 180.).rem_euclid(360.) - 180.
}

impl Spin {
    fn observe(&mut self, angle: f32, now: Instant) -> Option<u16> {
        let last = self.last.replace(angle)?;
        let change = delta(last, angle);
        if change.abs() > 90. {
            *self = Self {
                last: Some(angle),
                ..Self::default()
            };
            return None;
        }
        if change.abs() < 5. {
            return self.answer;
        }
        let sign = self.travel.signum();
        if self.steps < 2 || self.travel.abs() < 35. {
            if self.travel * change < 0. {
                self.steps = 0;
                self.travel = 0.;
            }
            self.steps += 1;
            self.travel += change;
        } else if change * sign < 0. {
            // Track the turning point, including a second backwards step.
            let (peak, began) = *self.reverse.get_or_insert((last, now));
            if delta(peak, angle).abs() > 42.
                || now.duration_since(began) > Duration::from_millis(130)
            {
                *self = Self {
                    last: Some(angle),
                    ..Self::default()
                };
            }
        } else if let Some((peak, began)) = self.reverse.take() {
            let back = delta(peak, last);
            let middle = peak + back / 2.;
            let quadrant = (middle / 90.).round();
            if now.duration_since(began) <= Duration::from_millis(130)
                && (8.0..=42.0).contains(&back.abs())
                && (middle - quadrant * 90.).abs() <= 16.
                && sign * change >= 15.
                && delta(peak, angle) * sign >= 3.
            {
                self.answer =
                    Some([RIGHT, DOWN, LEFT, UP][(quadrant as i32).rem_euclid(4) as usize]);
            }
        }
        self.answer
    }
}

/// One tracker per scan. Only complete, geometrically consistent rows can
/// contribute observations. Fixed directions need 125 ms of stable evidence.
#[derive(Default)]
pub(in crate::navigation) struct Confirmation {
    anchor: Option<(Sequence, (u32, u32), Instant)>,
    slots: [Spin; 4],
    fixed_since: [Option<Instant>; 4],
}
impl Confirmation {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn observe(
        &mut self,
        mut row: Sequence,
        size: (u32, u32),
        now: Instant,
    ) -> Option<Sequence> {
        if self.anchor.is_some_and(|(anchor, old, last)| {
            size != old || !anchor.agrees(row) || now.duration_since(last) > MAX_SAMPLE_GAP
        }) {
            self.clear();
        }
        let mut ready = self.anchor.is_some();
        self.anchor.get_or_insert((row, size, now)).2 = now;
        for (index, (slot, arrow)) in self.slots.iter_mut().zip(&mut row.0).enumerate() {
            if let Some(angle) = arrow.angle {
                self.fixed_since[index] = None;
                if let Some(key) = slot.observe(angle, now) {
                    arrow.key = key;
                } else {
                    ready = false;
                }
            } else {
                let since = self.fixed_since[index].get_or_insert(now);
                if now.duration_since(*since) < FIXED_CONFIRMATION {
                    ready = false;
                }
            }
        }
        ready.then_some(row)
    }
}
