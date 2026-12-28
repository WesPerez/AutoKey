//! Overlap-save normalized correlation. Only valid, non-wrapped positions
//! are inspected. FFT scores screen candidates; the existing scorer decides
//! the threshold and winning position (including low-contrast windows).
use super::{cancelled, normalized_cross_correlation, GrayFrame, GrayFrameCache, TemplateMatch};
use rayon::prelude::*;
use rustfft::{num_complex::Complex32 as Complex, Fft, FftPlanner};
use std::cell::RefCell;
use std::sync::{Arc, OnceLock};

pub(super) fn worthwhile(frame: &GrayFrame, template: &GrayFrame, threshold: f32) -> bool {
    frame.pixels.len() >= 128 * 128
        && template.pixels.len() >= 1024
        && template.width.max(template.height) <= 512
        && threshold < 1.0
}

#[derive(Default)]
struct FftBuffers {
    tile: Vec<Complex>,
    work: Vec<Complex>,
    scratch: Vec<Complex>,
}

thread_local! {
    static FFT_BUFFERS: RefCell<FftBuffers> = RefCell::new(FftBuffers::default());
}

#[derive(Clone)]
pub(super) struct CachedFftKernel {
    n: usize,
    drift: f64,
    kernel: Arc<[Complex]>,
}

impl std::fmt::Debug for CachedFftKernel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachedFftKernel")
            .field("n", &self.n)
            .field("drift", &self.drift)
            .finish_non_exhaustive()
    }
}

struct CachedFftPlan {
    forward: Arc<dyn Fft<f32>>,
    inverse: Arc<dyn Fft<f32>>,
    scratch_len: usize,
}

fn fft_plan(n: usize) -> &'static CachedFftPlan {
    // Valid n values are powers of two in 128..=1024 (index 0..=3).
    static PLANS: [OnceLock<CachedFftPlan>; 4] = [
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
        OnceLock::new(),
    ];
    let idx = (n.trailing_zeros() as usize).saturating_sub(7);
    debug_assert!(idx < PLANS.len() && n == (128 << idx));
    PLANS[idx].get_or_init(|| {
        let mut planner = FftPlanner::<f32>::new();
        let forward = planner.plan_fft_forward(n);
        let inverse = planner.plan_fft_inverse(n);
        let scratch_len = forward
            .get_inplace_scratch_len()
            .max(forward.get_outofplace_scratch_len())
            .max(inverse.get_inplace_scratch_len())
            .max(inverse.get_outofplace_scratch_len());
        CachedFftPlan {
            forward,
            inverse,
            scratch_len,
        }
    })
}

// Transpose between axes. The forward spectrum stays transposed, so the
// inverse can do the same operation without a second transpose.
fn transform(
    data: &mut [Complex],
    work: &mut [Complex],
    fft: &dyn Fft<f32>,
    scratch: &mut [Complex],
) {
    let n = fft.len();
    fft.process_with_scratch(data, scratch);
    for top in (0..n).step_by(16) {
        for x in 0..n {
            for y in top..top + 16 {
                work[x * n + y] = data[y * n + x];
            }
        }
    }
    fft.process_outofplace_with_scratch(work, data, scratch);
}

fn cached_kernel(template: &GrayFrame) -> &CachedFftKernel {
    template.fft_kernel.get_or_init(|| {
        let (tw, th) = (template.width as usize, template.height as usize);
        let n = (2 * tw.max(th)).next_power_of_two().max(128);
        let plan = fft_plan(n);
        let mut scratch = vec![Complex::default(); plan.scratch_len];
        let mut work = vec![Complex::default(); n * n];
        let mut kernel = vec![Complex::default(); n * n];
        let stats = template.mean_and_energy();
        let mut drift = 0.0f64;
        for (row, pixels) in template.pixels.chunks_exact(tw).enumerate() {
            for (column, &value) in pixels.iter().enumerate() {
                let centered = f64::from(value) - f64::from(stats.0);
                kernel[row * n + column].re = centered as f32;
                drift += centered;
            }
        }
        transform(&mut kernel, &mut work, &*plan.forward, &mut scratch);
        let scale = 1.0f32 / (n * n) as f32;
        for v in &mut kernel {
            *v = v.conj() * scale;
        }
        Box::new(CachedFftKernel {
            n,
            drift,
            kernel: Arc::from(kernel),
        })
    })
}

pub(super) fn search(
    cache: &GrayFrameCache,
    template: &GrayFrame,
    threshold: f32,
    separate_from: Option<&super::Match>,
) -> Option<TemplateMatch> {
    if cancelled() {
        return None;
    }
    let frame = cache.full();
    let integral = cache.integral_for_factor(1.0)?;
    let (w, h) = (frame.width as usize, frame.height as usize);
    let (tw, th) = (template.width as usize, template.height as usize);
    let stats = template.mean_and_energy();
    let prepared = cached_kernel(template);
    let n = prepared.n;
    let drift = prepared.drift;
    let kernel = &*prepared.kernel;
    let plan = fft_plan(n);
    let forward = &*plan.forward;
    let inverse = &*plan.inverse;
    let scratch_len = plan.scratch_len;
    let (dx, dy) = (n - tw + 1, n - th + 1);
    // Conservative outward slack for f32 FFT accumulation relative to template
    // L2 norm and tile scale. Every survivor is verified with exact f64 NCC.
    let fft_slack = 5e-5 * (n as f64) * 255.0 * f64::from(stats.1).sqrt() + 1.0;
    let int_stride = integral.width as usize + 1;
    let sum_slice = &integral.sum;
    let sq_slice = &integral.sum_sq;
    let inv_count = 1.0 / (tw * th) as f64;
    let stats_energy = f64::from(stats.1);

    // Each band owns its buffers and reads the same frame, integral and
    // kernel. Split only large scans with modest scratch space. No global
    // Rayon workers are started. Row-major tie order is preserved below.
    let rows = (h - th + 1).div_ceil(dy);
    let pool = cache
        .pool
        .as_ref()
        .filter(|_| n <= 256 && w * h >= 1_000_000 && rows >= 3);
    let bands = pool.map_or(1, |p| p.current_num_threads().min(4).min(rows));
    let scan = |band: usize| {
        FFT_BUFFERS.with(|cell| {
            // A 1024-square transform needs 16 MiB for tile + work. Keep
            // oversized buffers local so every exit, including cancellation,
            // releases them. Discard a previous 512-square peak on downshift.
            let mut local = FftBuffers::default();
            let mut retained = cell.borrow_mut();
            let bufs = if n > 512 {
                &mut local
            } else {
                if retained.tile.capacity() > (n * n * 2).max(256 * 256) {
                    *retained = FftBuffers::default();
                }
                &mut *retained
            };
            if bufs.tile.len() < n * n {
                bufs.tile.resize(n * n, Complex::default());
            }
            if bufs.work.len() < n * n {
                bufs.work.resize(n * n, Complex::default());
            }
            if bufs.scratch.len() < scratch_len {
                bufs.scratch.resize(scratch_len, Complex::default());
            }
            let FftBuffers {
                tile,
                work,
                scratch,
            } = &mut *bufs;
            let tile = &mut tile[..n * n];
            let work = &mut work[..n * n];
            let scratch = &mut scratch[..scratch_len];
            // Pack adjacent real tiles into the two components. Convolution with
            // a real kernel preserves their independence, including at image edges.
            let mut best: Option<TemplateMatch> = None;
            let mut cutoff = threshold;
            let mut cutoff_adj = f64::from(cutoff) - 1e-5;
            let mut cutoff_sq_t = cutoff_adj * cutoff_adj * stats_energy;
            for row in (band * rows / bands)..((band + 1) * rows / bands) {
                let top = row * dy;
                for left in (0..=w - tw).step_by(2 * dx) {
                    if cancelled() {
                        return None;
                    }
                    tile.fill(Complex::default());
                    let second = left + dx;
                    for y in 0..n.min(h - top) {
                        let row = &frame.pixels[(top + y) * w..(top + y + 1) * w];
                        let line = &mut tile[y * n..(y + 1) * n];
                        for (out, &v) in line.iter_mut().zip(&row[left..]) {
                            out.re = v;
                        }
                        if second <= w - tw {
                            for (out, &v) in line.iter_mut().zip(&row[second..]) {
                                out.im = v;
                            }
                        }
                    }
                    transform(tile, work, forward, scratch);
                    for (pixel, &weight) in tile.iter_mut().zip(kernel) {
                        *pixel *= weight;
                    }
                    transform(tile, work, inverse, scratch);
                    for j in 0..dy.min(h - th + 1 - top) {
                        if cancelled() {
                            return None;
                        }
                        let y = (top + j) as u32;
                        let r0 = y as usize * int_stride;
                        let r1 = (y as usize + th) * int_stride;
                        let tile_row = &tile[j * n..];
                        for base in [left, second] {
                            if base > w - tw {
                                break;
                            }
                            let use_re = base == left;
                            for i in 0..dx.min(w - tw + 1 - base) {
                                let x = (base + i) as u32;
                                if let Some(hit) = separate_from {
                                    let [l, t, r, b] = hit.box_xyxy;
                                    if x < r
                                        && y < b
                                        && x + template.width > l
                                        && y + template.height > t
                                    {
                                        continue;
                                    }
                                }
                                let x1 = x as usize;
                                let x2 = x1 + tw;
                                let s = sum_slice[r1 + x2] + sum_slice[r0 + x1]
                                    - sum_slice[r0 + x2]
                                    - sum_slice[r1 + x1];
                                let sq = sq_slice[r1 + x2] + sq_slice[r0 + x1]
                                    - sq_slice[r0 + x2]
                                    - sq_slice[r1 + x1];
                                let mean = s * inv_count;
                                let energy = (sq - s * mean).max(0.0);
                                if energy <= f64::from(f32::EPSILON) {
                                    continue;
                                }
                                let z = tile_row[i];
                                let dot =
                                    f64::from(if use_re { z.re } else { z.im }) - drift * mean;
                                let lhs = dot + fft_slack;
                                if cutoff_adj > 0.0 {
                                    if lhs <= 0.0 || lhs * lhs < cutoff_sq_t * energy {
                                        continue;
                                    }
                                } else if lhs < cutoff_adj * (stats_energy * energy).sqrt() {
                                    continue;
                                }
                                if let Some(hit) = separate_from {
                                    // Use a strict double-precision comparison for uniqueness.
                                    let score = separate_score(frame, template, x, y);
                                    if score > f64::from(hit.score) - 0.03 + 1e-6 {
                                        return Some(TemplateMatch {
                                            score: score as f32,
                                            box_xyxy: [
                                                x,
                                                y,
                                                x + template.width,
                                                y + template.height,
                                            ],
                                            scale: 1.0,
                                        });
                                    }
                                    continue;
                                }
                                let score = normalized_cross_correlation(
                                    frame,
                                    template,
                                    stats,
                                    x,
                                    y,
                                    Some(integral),
                                );
                                if score >= threshold
                                    && best.as_ref().is_none_or(|hit| {
                                        score > hit.score
                                            || (score == hit.score
                                                && (y, x) < (hit.box_xyxy[1], hit.box_xyxy[0]))
                                    })
                                {
                                    best = Some(TemplateMatch {
                                        score,
                                        box_xyxy: [x, y, x + template.width, y + template.height],
                                        scale: 1.0,
                                    });
                                    cutoff = score;
                                    cutoff_adj = f64::from(cutoff) - 1e-5;
                                    cutoff_sq_t = cutoff_adj * cutoff_adj * stats_energy;
                                }
                            }
                        }
                    }
                }
            }
            best
        })
    };
    let Some(pool) = pool else {
        return scan(0);
    };
    let flag = super::CANCEL.with(|slot| slot.borrow().clone());
    let best = pool.install(|| {
        (0..bands)
            .into_par_iter()
            .map(|band| {
                let job = || scan(band);
                match &flag {
                    Some(cancel) => super::with_cancellation(cancel.clone(), job),
                    None => job(),
                }
            })
            .flatten()
            .max_by(|a, b| {
                a.score
                    .total_cmp(&b.score)
                    .then_with(|| b.box_xyxy[1].cmp(&a.box_xyxy[1]))
                    .then_with(|| b.box_xyxy[0].cmp(&a.box_xyxy[0]))
            })
    });
    if cancelled() {
        None
    } else {
        best
    }
}

fn separate_score(frame: &GrayFrame, template: &GrayFrame, x: u32, y: u32) -> f64 {
    let count = template.pixels.len() as f64;
    let mean = template.pixels.iter().map(|&v| f64::from(v)).sum::<f64>() / count;
    let (mut sum, mut sq, mut energy, mut dot) = (0., 0., 0., 0.);
    for j in 0..template.height {
        for i in 0..template.width {
            let t = f64::from(template.pixel(i, j)) - mean;
            let f = f64::from(frame.pixel(x + i, y + j));
            sum += f;
            sq += f * f;
            energy += t * t;
            dot += t * f;
        }
    }
    let variance = sq - sum * sum / count;
    if variance <= f64::from(f32::EPSILON) {
        return -1.;
    }
    dot / (energy * variance).sqrt()
}
