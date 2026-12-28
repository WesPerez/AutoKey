//! In a backlit stage the stationary cones dominate ordinary template matching.
//! Extract local edge energy at three depths and fit a bijection for each
//! continuous interval. Only the observations up to the current frame are used.
use super::{for_each_k_perm4, PopupRect, SlotSegment};
use crate::mushroom::vision::{button_state, ButtonState};
use image::RgbaImage;

const WIDTH: usize = 320;
const BINS: usize = 79;
const MAX_SAMPLES: usize = 320;
const IDENTITY: [usize; 4] = [0, 1, 2, 3];
type Profile = [[f32; BINS]; 3];

pub(super) struct Spotlight {
    pub(super) segment: Option<SlotSegment>,
    samples: Vec<(u32, Profile)>,
    slots: [usize; 4],
    time: u32,
    recent: [f32; 15],
    seen: usize,
    enabled: u8,
    moved: bool,
    uncertain: bool,
    resolved: bool,
    xs: [(usize, u32); WIDTH],
}

// Fixed-point bilinear luma. Only three lines need to be resident at a time.
fn coord(i: usize, n: usize, len: u32) -> (usize, u32) {
    let p = (((2 * i + 1) as u64 * len as u64 * 128 / n as u64).saturating_sub(128))
        .min((len as u64 - 1) * 256 - 1);
    ((p >> 8) as usize, p as u32 & 255)
}

fn luma(raw: &[u8], i: usize) -> u32 {
    (77 * raw[i] as u32 + 150 * raw[i + 1] as u32 + 29 * raw[i + 2] as u32 + 128) >> 8
}

impl Spotlight {
    pub(super) fn detect(frame: &RgbaImage, popup: PopupRect) -> Option<Self> {
        if popup.w < 160
            || popup.h < 100
            || popup.x + popup.w > frame.width()
            || popup.y + popup.h > frame.height()
        {
            return None;
        }
        // Four independently illuminated strips, each with darker flanks.
        let level = |cx: u32| {
            let mut sum = 0;
            for y in [33, 35, 37] {
                for x in [cx - 2, cx, cx + 2] {
                    let px = popup.x + x * popup.w / 100;
                    let py = popup.y + y * popup.h / 100;
                    sum += luma(frame.as_raw(), (py * frame.width() + px) as usize * 4);
                }
            }
            sum / 9
        };
        if !(0..4).all(|i| {
            let c = 12 + 25 * i;
            level(c) > 35 + (level(c - 9) + level(c + 9)) / 2
        }) {
            return None;
        }
        Some(Self {
            segment: None,
            samples: Vec::with_capacity(MAX_SAMPLES),
            slots: IDENTITY,
            time: 0,
            recent: [0.; 15],
            seen: 0,
            enabled: 0,
            moved: false,
            uncertain: false,
            resolved: false,
            xs: std::array::from_fn(|i| coord(i, WIDTH, popup.w)),
        })
    }

    pub(super) fn reset(&mut self) {
        self.segment = None;
        self.samples.clear();
        self.slots = IDENTITY;
        self.time = 0;
        self.seen = 0;
        self.enabled = 0;
        self.moved = false;
        self.uncertain = false;
        self.resolved = false;
    }

    pub(super) fn interrupt(&mut self) {
        self.segment = None;
        self.enabled = 0;
        // Never authorize a later window with an old, already fitted map.
        // Require another observed movement before a new decision.
        if self.resolved {
            self.resolved = false;
            self.moved = false;
            self.samples.clear();
            self.seen = 0;
        }
    }

    fn profile(&self, frame: &RgbaImage, popup: PopupRect) -> Option<(Profile, f32)> {
        let raw = frame.as_raw();
        let stride = frame.width() as usize * 4;
        let y0 = popup.y + (popup.h * 286 + 500) / 1000;
        let height = (popup.h * 58 + 50) / 100;
        let mut lines = [[0i16; WIDTH]; 3];
        let mut bands = [[0u32; WIDTH]; 3];
        for y in 8..119 {
            let (iy, t) = coord(y, 128, height);
            let start = (y0 as usize + iy) * stride + popup.x as usize * 4;
            let row = &mut lines[y % 3];
            for (out, &(x, s)) in row.iter_mut().zip(&self.xs) {
                let j = start + 4 * x;
                // Masked neighbours cannot contribute to bilinear samples.
                if raw[j + 3] == 0
                    || raw[j + 7] == 0
                    || raw[j + stride + 3] == 0
                    || raw[j + stride + 7] == 0
                {
                    return None;
                }
                let sample = |k| luma(raw, k) * (256 - s) + luma(raw, k + 4) * s;
                *out = ((sample(j) * (256 - t) + sample(j + stride) * t + 32768) >> 16) as i16;
            }
            if y < 10 {
                continue;
            }
            let band = &mut bands[if y <= 50 {
                0
            } else if y <= 92 {
                1
            } else {
                2
            }];
            let mid = &lines[(y + 2) % 3];
            for x in 2..WIDTH - 2 {
                let lap =
                    4 * mid[x] - mid[x - 1] - mid[x + 1] - lines[y % 3][x] - lines[(y + 1) % 3][x];
                band[x - 2] += (lap.abs() - 9).clamp(0, 100) as u32;
            }
        }
        let mut result = [[0.; BINS]; 3];
        let mut energy = 0.;
        for (i, band) in bands.iter().enumerate() {
            let rows = [41., 42., 26.][i];
            let mut sum = [0u32; WIDTH + 1];
            for (x, &v) in band.iter().enumerate() {
                sum[x + 1] = sum[x] + v;
            }
            if i < 2 {
                energy += (sum[298] - sum[18]) as f32 / (560. * rows);
            }
            for (j, v) in result[i].iter_mut().enumerate() {
                let x = 4 * j + 1;
                *v = (sum[(x + 25).min(WIDTH - 4)] - sum[x.saturating_sub(25)]) as f32
                    / (50. * rows);
            }
            let mean = result[i].iter().sum::<f32>() / BINS as f32;
            for v in &mut result[i] {
                *v -= mean;
            }
        }
        Some((result, energy))
    }

    pub(super) fn update(
        &mut self,
        frame: &RgbaImage,
        popup: PopupRect,
        dt: u32,
        target: usize,
    ) -> ([usize; 4], bool, bool) {
        self.segment = None;
        self.time = self.time.saturating_add(dt);
        let Some((profile, energy)) = self.profile(frame, popup) else {
            self.interrupt();
            return (self.slots, self.moved, false);
        };
        let active = button_state(frame, popup) == ButtonState::EnabledCyan;
        if !active && self.resolved {
            self.interrupt();
        }
        self.enabled = if active {
            self.enabled.saturating_add(1)
        } else {
            0
        };
        let mean = self.recent.iter().sum::<f32>() / self.recent.len() as f32;
        let gap = self.seen >= self.recent.len() && energy < 0.39 * mean;
        self.recent[self.seen % 15] = energy;
        self.seen += 1;
        if !self.resolved && (gap || self.enabled >= 2) {
            if self.samples.len() >= 8 && self.time - self.samples[0].0 >= 200 {
                let from = self.slots[target];
                let (map, quality, margin) = fit(&mut self.samples, from);
                if quality < 1.5 || margin < 0.045 {
                    self.uncertain = true;
                }
                self.slots = self.slots.map(|s| map[s]);
                self.moved |= map != IDENTITY;
                self.segment = Some(SlotSegment {
                    from: from as u8 + 1,
                    to: self.slots[target] as u8 + 1,
                    slots: self.slots.map(|s| s as u8 + 1),
                    samples: self.samples.len(),
                    span_ms: self.samples.last().unwrap().0 - self.samples[0].0,
                    quality,
                    margin,
                    trusted: !self.uncertain,
                });
            }
            self.samples.clear();
            self.resolved = self.enabled >= 2;
        } else if !gap && !self.resolved {
            if self.samples.len() == MAX_SAMPLES {
                // Keep the entire time span on a slow or stalled round.
                for j in 0..MAX_SAMPLES / 2 {
                    self.samples[j] = self.samples[j * 2];
                }
                self.samples.truncate(MAX_SAMPLES / 2);
            }
            self.samples.push((self.time, profile));
        }
        (
            self.slots,
            self.moved,
            self.resolved && self.enabled >= 2 && self.moved && !gap && !self.uncertain,
        )
    }
}

#[test]
fn masked_bilinear_neighbours_interrupt_a_backlit_observation() {
    let mut frame = image::load_from_memory(include_bytes!(
        "../../../tests/fixtures/mushroom-video-arrow.png"
    ))
    .unwrap()
    .into_rgba8();
    let popup = crate::mushroom::vision::locate_popup(&frame).unwrap();
    let tracker = Spotlight::detect(&frame, popup).unwrap();
    assert!(tracker.profile(&frame, popup).is_some());
    let x = popup.x + tracker.xs[0].0 as u32;
    let y =
        popup.y + (popup.h * 286 + 500) / 1000 + coord(8, 128, (popup.h * 58 + 50) / 100).0 as u32;
    for pos in [(x, y), (x + 1, y), (x, y + 1), (x + 1, y + 1)] {
        frame[pos][3] = 0;
        assert!(tracker.profile(&frame, popup).is_none());
        frame[pos][3] = 255;
    }
}

// Score the 16 source/destination paths once per timing hypothesis. Competing
// permutations that agree on the marked object do not reduce its confidence.
fn fit(samples: &mut [(u32, Profile)], target: usize) -> ([usize; 4], f32, f32) {
    let n = samples.len() as f32;
    let mut avg = [[0.; BINS]; 3];
    for (_, sample) in samples.iter() {
        for (a, b) in avg.iter_mut().flatten().zip(sample.iter().flatten()) {
            *a += b * 0.28 / n;
        }
    }
    let mut norm = [0f32; 3];
    for (_, sample) in samples.iter_mut() {
        for i in 0..3 {
            for (x, bg) in sample[i].iter_mut().zip(avg[i]) {
                *x -= bg;
                norm[i] += *x * *x;
            }
        }
    }
    let scale = norm.map(|s| 1. / (n * (s / (n * BINS as f32)).sqrt().max(0.35)));
    let t0 = samples[0].0;
    let duration = (samples.last().unwrap().0 - t0).max(1) as f32;
    let mut best = f32::NEG_INFINITY;
    let mut selected = IDENTITY;
    let mut scores = [f32::NEG_INFINITY; 4];
    for start in (-25..=45).step_by(10) {
        for end in (55..=115).step_by(10) {
            if end - start < 43 {
                continue;
            }
            let mut cost = [[0.; 3]; 16];
            let mut overlap = [0.; 24];
            for (t, rows) in samples.iter() {
                let p = (((t - t0) as f32 * 100. / duration - start as f32) / (end - start) as f32)
                    .clamp(0., 1.);
                let xs: [f32; 16] = std::array::from_fn(|k| {
                    9. + 20. * ((k / 4) as f32 * (1. - p) + (k % 4) as f32 * p)
                });
                for k in 0..16 {
                    let x = xs[k].round() as usize;
                    for j in 0..3 {
                        cost[k][j] += rows[j][x];
                    }
                }
                let mut idx = 0;
                for_each_k_perm4(4, |perm| {
                    let mut penalty = 0.;
                    for a in 0..4 {
                        for b in 0..a {
                            let d = (xs[4 * a + perm[a]] - xs[4 * b + perm[b]]).abs();
                            penalty += (1. - d / 12.5).max(0.);
                        }
                    }
                    overlap[idx] += penalty;
                    idx += 1;
                });
            }
            let path = cost.map(|[a, b, c]| {
                let (a, b, c) = (a * scale[0], b * scale[1], c * scale[2]);
                a.max(b).max(c) + (a + b + c) * (0.2 / 3.)
            });
            let mut idx = 0;
            for_each_k_perm4(4, |perm| {
                let value =
                    (0..4).map(|i| path[4 * i + perm[i]]).sum::<f32>() - 0.72 * overlap[idx] / n;
                idx += 1;
                scores[perm[target]] = scores[perm[target]].max(value);
                if value > best {
                    selected = perm;
                    best = value;
                }
            });
        }
    }
    scores[selected[target]] = f32::NEG_INFINITY;
    (
        selected,
        best,
        best - scores.into_iter().fold(f32::NEG_INFINITY, f32::max),
    )
}
