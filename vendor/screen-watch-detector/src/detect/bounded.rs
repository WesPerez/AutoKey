//! Full-resolution fallback with correlation upper bounds.
//! Kept separate from the upstream coarse search for review and updates.
use super::*;

#[derive(Debug, Clone, PartialEq)]
pub(super) struct BoundedSamples {
    /// Sorted by descending `|pixel - mean|`: `(x, y, centered_f64)`.
    coords: Vec<(u32, u32, f64)>,
    energy: f64,
    blocks: Vec<BoundedBlock>,
    residual_energy: f64,
}

#[derive(Debug, Clone, PartialEq)]
struct BoundedBlock {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    sum: f64,
}

impl BoundedSamples {
    fn new(template: &GrayFrame) -> Self {
        let mean = template.mean_and_energy().0 as f64;
        let mut positions: Vec<_> = (0..template.pixels.len() as u32).collect();
        let energy = template
            .pixels
            .iter()
            .map(|v| (*v as f64 - mean).powi(2))
            .sum();
        positions.sort_unstable_by(|a, b| {
            (template.pixels[*b as usize] as f64 - mean)
                .abs()
                .total_cmp(&(template.pixels[*a as usize] as f64 - mean).abs())
        });
        let coords = positions
            .into_iter()
            .map(|p| {
                let x = p % template.width;
                let y = p / template.width;
                (x, y, template.pixels[p as usize] as f64 - mean)
            })
            .collect();
        let mut blocks = Vec::new();
        let mut residual_energy = energy;
        // Project onto disjoint rectangles. Integral sums give a cheap upper
        // bound before touching individual template pixels (no heuristic cut).
        let grid = 4.min(template.width).min(template.height);
        for row in 0..grid {
            for col in 0..grid {
                let (x, y) = (col * template.width / grid, row * template.height / grid);
                let (right, bottom) = (
                    (col + 1) * template.width / grid,
                    (row + 1) * template.height / grid,
                );
                let mut sum = 0.0;
                for ty in y..bottom {
                    for tx in x..right {
                        sum += template.pixel(tx, ty) as f64 - mean;
                    }
                }
                residual_energy -= sum * sum / ((right - x) * (bottom - y)) as f64;
                blocks.push(BoundedBlock {
                    x,
                    y,
                    width: right - x,
                    height: bottom - y,
                    sum,
                });
            }
        }
        Self {
            coords,
            energy,
            blocks,
            residual_energy: residual_energy.max(0.0),
        }
    }
}

pub(super) fn find_template_above_threshold(
    frame_cache: &GrayFrameCache,
    template: &GrayFrame,
    threshold: f32,
) -> Option<TemplateMatch> {
    let frame = frame_cache.full();
    if template.width > frame.width || template.height > frame.height {
        return None;
    }
    if super::correlation::worthwhile(frame, template, threshold) {
        return super::correlation::search(frame_cache, template, threshold, None);
    }
    let integral = frame_cache.integral_for_factor(1.0)?;
    let samples = template
        .bounded_samples
        .get_or_init(|| Box::new(BoundedSamples::new(template)));
    let stats = template.mean_and_energy();
    let fw = frame.width as usize;
    // Two-stage cascade: a tiny prefix (<= 16 samples) eliminates ~99%+ of
    // non-matching windows with minimal memory traffic before running the
    // deeper Cauchy-Schwarz projection on surviving chunks.
    let filter = Projection::prepare_coords(&samples.coords, fw, samples.energy, threshold);
    // Defer full offsets allocation unless a candidate survives projection screening.
    let mut offsets: Vec<(usize, f64)> = Vec::new();
    let width = (frame.width - template.width + 1) as usize;
    let mut candidates = vec![true; width];
    let mut best: Option<TemplateMatch> = None;
    let tw = template.width as usize;
    let th = template.height as usize;
    let count_f64 = (tw * th) as f64;
    let inv_count_f64 = 1.0 / count_f64;
    let int_stride = integral.width as usize + 1;
    let sum_slice = &integral.sum;
    let sq_slice = &integral.sum_sq;
    for y in 0..=frame.height - template.height {
        if cancelled() {
            return None;
        }
        let r0 = y as usize * int_stride;
        let r1 = (y as usize + th) * int_stride;
        if let Some(filter) = &filter {
            filter.screen_row(frame, y, &mut candidates, |x| {
                let x1 = x as usize;
                let x2 = x1 + tw;
                let s = sum_slice[r1 + x2] + sum_slice[r0 + x1]
                    - sum_slice[r0 + x2]
                    - sum_slice[r1 + x1];
                let sq = sq_slice[r1 + x2] + sq_slice[r0 + x1]
                    - sq_slice[r0 + x2]
                    - sq_slice[r1 + x1];
                let mean = s * inv_count_f64;
                let energy = (sq - s * mean).max(0.0);
                (mean as f32, energy as f32)
            });
        }
        'position: for x in 0..=frame.width - template.width {
            if x % 64 == 0 && cancelled() {
                return None;
            }
            if !candidates[x as usize] {
                continue;
            }
            let cutoff = best
                .as_ref()
                .map_or(threshold, |hit| hit.score)
                .max(threshold) as f64;
            let x1 = x as usize;
            let x2 = x1 + tw;
            let s = sum_slice[r1 + x2] + sum_slice[r0 + x1]
                - sum_slice[r0 + x2]
                - sum_slice[r1 + x1];
            let sq = sq_slice[r1 + x2] + sq_slice[r0 + x1]
                - sq_slice[r0 + x2]
                - sq_slice[r1 + x1];
            let mean = (s * inv_count_f64) as f32;
            let energy = (sq - s * (s * inv_count_f64)).max(0.0) as f32;
            if energy <= f32::EPSILON {
                continue;
            }
            let denominator = (samples.energy * energy as f64).sqrt();
            let (mut dot, mut remaining_t, mut remaining_f) = (0.0, samples.energy, energy as f64);
            // Conservative slack accounts for f32 statistics and summation.
            let slack = denominator * 1e-4 + 1e-5;
            if samples.residual_energy < samples.energy * 0.6 {
                let (mut projected_dot, mut residual_f) = (0.0, energy as f64);
                for block in &samples.blocks {
                    let count = (block.width * block.height) as f64;
                    let sum = integral.region_sum(
                        &integral.sum,
                        x + block.x,
                        y + block.y,
                        block.width,
                        block.height,
                    ) - mean as f64 * count;
                    projected_dot += block.sum * sum / count;
                    residual_f -= sum * sum / count;
                }
                if projected_dot + (samples.residual_energy * residual_f.max(0.0)).sqrt() + slack
                    < cutoff * denominator
                {
                    continue 'position;
                }
            }
            if offsets.is_empty() {
                offsets = samples
                    .coords
                    .iter()
                    .map(|&(cx, cy, t)| (cy as usize * fw + cx as usize, t))
                    .collect();
            }
            let base = (y * frame.width + x) as usize;
            for (i, &(offset, t)) in offsets.iter().enumerate() {
                let f = frame.pixels[base + offset] as f64 - mean as f64;
                dot += t * f;
                remaining_t -= t * t;
                remaining_f -= f * f;
                if i % 16 == 15
                    && dot + (remaining_t.max(0.0) * remaining_f.max(0.0)).sqrt() + slack
                        < cutoff * denominator
                {
                    continue 'position;
                }
            }
            // Re-score each survivor in raster order for consistent rounding.
            let score = normalized_cross_correlation(frame, template, stats, x, y, Some(integral));
            if score >= threshold && best.as_ref().is_none_or(|hit| score > hit.score) {
                best = Some(TemplateMatch {
                    score,
                    box_xyxy: [x, y, x + template.width, y + template.height],
                    scale: 1.0,
                });
                if score >= PERFECT_SCORE_THRESHOLD {
                    return best;
                }
            }
        }
    }
    best
}

// Evaluate one Cauchy-Schwarz bound for consecutive windows together.
// Contiguous frame reads let the compiler vectorize the otherwise scattered
// per-window sample loop. Survivors still take the original f64 score path.
pub(super) struct Projection {
    samples: Vec<(usize, f32)>,
    remaining: f32,
    cutoff: f32,
    early_len: usize,
    early_remaining: f32,
}

impl Projection {
    pub(super) fn prepare_coords(
        coords: &[(u32, u32, f64)],
        frame_width: usize,
        energy: f64,
        threshold: f32,
    ) -> Option<Self> {
        if !(0.45..=1.0).contains(&threshold) || energy <= 0.01 {
            return None;
        }
        let mut remaining = energy;
        let mut samples = Vec::new();
        let stop = energy
            * (threshold as f64 * threshold as f64
                - if threshold == 1.0 { 0.006 } else { 0.115 });
        for &(cx, cy, value) in coords.iter().take(2048) {
            remaining -= value * value;
            samples.push((cy as usize * frame_width + cx as usize, value as f32));
            if remaining < stop {
                let early_len = if samples.len() >= 24 {
                    16.min(samples.len() / 2)
                } else {
                    0
                };
                let early_remaining = if early_len > 0 {
                    let used_t: f64 = samples[..early_len]
                        .iter()
                        .map(|&(_, v)| f64::from(v) * f64::from(v))
                        .sum();
                    (energy - used_t).max(0.0) as f32
                } else {
                    0.0
                };
                return Some(Self {
                    samples,
                    remaining: remaining.max(0.) as f32,
                    cutoff: (threshold - 0.002) * energy.sqrt() as f32,
                    early_len,
                    early_remaining,
                });
            }
        }
        None
    }

    pub(super) fn prepare(offsets: &[(usize, f64)], energy: f64, threshold: f32) -> Option<Self> {
        if !(0.45..=1.0).contains(&threshold) || energy <= 0.01 {
            return None;
        }
        // A perfect score can be ruled out from just a few high-energy
        // samples. Spend the larger projection budget only on lower cutoffs.
        let mut remaining = energy;
        let mut samples = Vec::new();
        // Lower thresholds need more samples before the bound is useful.
        // Keep a fixed work limit and round outwards for f32 accumulation.
        for &(offset, value) in offsets.iter().take(2048) {
            remaining -= value * value;
            samples.push((offset, value as f32));
            if remaining
                < energy
                    * (threshold as f64 * threshold as f64
                        - if threshold == 1.0 { 0.006 } else { 0.115 })
            {
                let early_len = if samples.len() >= 24 {
                    16.min(samples.len() / 2)
                } else {
                    0
                };
                let early_remaining = if early_len > 0 {
                    let used_t: f64 = samples[..early_len]
                        .iter()
                        .map(|&(_, v)| f64::from(v) * f64::from(v))
                        .sum();
                    (energy - used_t).max(0.0) as f32
                } else {
                    0.0
                };
                return Some(Self {
                    samples,
                    remaining: remaining.max(0.) as f32,
                    cutoff: (threshold - 0.002) * energy.sqrt() as f32,
                    early_len,
                    early_remaining,
                });
            }
        }
        None
    }

    pub(super) fn screen_row(
        &self,
        frame: &GrayFrame,
        y: u32,
        candidates: &mut [bool],
        stats: impl Fn(u32) -> (f32, f32),
    ) {
        const N: usize = 32;
        let remaining = self.remaining;
        let cutoff = self.cutoff;
        let early_len = self.early_len;
        let early_remaining = self.early_remaining;
        let row_base = y as usize * frame.width as usize;
        for (chunk, out) in candidates.chunks_exact_mut(N).enumerate() {
            if chunk % 2 == 0 && cancelled() {
                return;
            }
            let mut means = [0f32; N];
            let mut energies = [0f32; N];
            for i in 0..N {
                (means[i], energies[i]) = stats((chunk * N + i) as u32);
            }
            let mut dot = [0f32; N];
            let mut used = [0f32; N];
            let base = row_base + chunk * N;
            let first_slice = if early_len > 0 {
                &self.samples[..early_len]
            } else {
                &self.samples[..]
            };
            for &(offset, t) in first_slice {
                let row = &frame.pixels[base + offset..base + offset + N];
                for i in 0..N {
                    let v = row[i] - means[i];
                    dot[i] += t * v;
                    used[i] += v * v;
                }
            }
            if early_len > 0 {
                let mut any_alive = false;
                for i in 0..N {
                    let energy = energies[i];
                    let residual = (energy * 1.0005 + 0.0001 - used[i]).max(0.);
                    let alive = energy < 0.01
                        || dot[i] + (early_remaining * residual).sqrt() >= cutoff * energy.sqrt();
                    out[i] = alive;
                    any_alive |= alive;
                }
                if !any_alive {
                    continue;
                }
                for &(offset, t) in &self.samples[early_len..] {
                    let row = &frame.pixels[base + offset..base + offset + N];
                    for i in 0..N {
                        let v = row[i] - means[i];
                        dot[i] += t * v;
                        used[i] += v * v;
                    }
                }
            }
            for i in 0..N {
                let energy = energies[i];
                // Round outward for mean rounding and f32 accumulation.
                let residual = (energy * 1.0005 + 0.0001 - used[i]).max(0.);
                out[i] = energy < 0.01
                    || dot[i] + (remaining * residual).sqrt() >= cutoff * energy.sqrt();
            }
        }
    }
}
