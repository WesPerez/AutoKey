//! Overlap-save normalized correlation. Only valid, non-wrapped positions
//! are inspected. FFT scores screen candidates; the existing scorer decides
//! the threshold and winning position (including low-contrast windows).
use super::{cancelled, normalized_cross_correlation, GrayFrame, GrayFrameCache, TemplateMatch};
use rayon::prelude::*;
use rustfft::{num_complex::Complex64 as Complex, Fft, FftPlanner};

pub(super) fn worthwhile(frame: &GrayFrame, template: &GrayFrame, threshold: f32) -> bool {
    frame.pixels.len() >= 128 * 128
        && template.pixels.len() >= 1024
        && template.width.max(template.height) <= 512
        && threshold < 1.0
        && (threshold < 0.88 || template.pixels.len() >= 4096)
}

// Transpose between axes. The forward spectrum stays transposed, so the
// inverse can do the same operation without a second transpose.
fn transform(
    data: &mut [Complex],
    work: &mut [Complex],
    fft: &dyn Fft<f64>,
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
    let n = (2 * tw.max(th)).next_power_of_two().max(128);
    let (dx, dy) = (n - tw + 1, n - th + 1);
    let mut planner = FftPlanner::new();
    let forward = planner.plan_fft_forward(n);
    let inverse = planner.plan_fft_inverse(n);
    let scratch_len = [&forward, &inverse]
        .into_iter()
        .map(|fft| {
            fft.get_inplace_scratch_len()
                .max(fft.get_outofplace_scratch_len())
        })
        .max()
        .unwrap();
    let mut scratch = vec![Complex::default(); scratch_len];
    let mut work = vec![Complex::default(); n * n];
    let mut kernel = vec![Complex::default(); n * n];
    let stats = template.mean_and_energy();
    let mut drift = 0.;
    for (row, pixels) in template.pixels.chunks_exact(tw).enumerate() {
        for (column, &value) in pixels.iter().enumerate() {
            let centered = f64::from(value) - f64::from(stats.0);
            kernel[row * n + column].re = centered;
            drift += centered;
        }
    }
    transform(&mut kernel, &mut work, &*forward, &mut scratch);
    for v in &mut kernel {
        *v = v.conj() / (n * n) as f64;
    }

    // Each band owns its buffers and reads the same frame, integral and
    // kernel. Split only large scans with modest scratch space. No global
    // Rayon workers are started. Row-major tie order is preserved below.
    let rows = (h - th + 1).div_ceil(dy);
    let pool = cache
        .pool
        .as_ref()
        .filter(|_| n <= 256 && w * h >= 1_000_000 && rows >= 3);
    let bands = pool.map_or(1, |p| p.current_num_threads().min(4).min(rows));
    let scan = |band: usize, mut scratch: Vec<Complex>, mut work: Vec<Complex>| {
        // Pack adjacent real tiles into the two components. Convolution with
        // a real kernel preserves their independence, including at image edges.
        let mut tile = vec![Complex::default(); n * n];
        let mut best: Option<TemplateMatch> = None;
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
                        out.re = f64::from(v);
                    }
                    if second <= w - tw {
                        for (out, &v) in line.iter_mut().zip(&row[second..]) {
                            out.im = f64::from(v);
                        }
                    }
                }
                transform(&mut tile, &mut work, &*forward, &mut scratch);
                for (pixel, &weight) in tile.iter_mut().zip(&kernel) {
                    *pixel *= weight;
                }
                transform(&mut tile, &mut work, &*inverse, &mut scratch);
                for j in 0..dy.min(h - th + 1 - top) {
                    if cancelled() {
                        return None;
                    }
                    let y = (top + j) as u32;
                    for base in [left, second] {
                        if base > w - tw {
                            break;
                        }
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
                            let (mean, energy) = integral.window_mean_and_energy(
                                x,
                                y,
                                template.width,
                                template.height,
                            );
                            let cutoff = best.as_ref().map_or(threshold, |m| m.score);
                            if energy <= f32::EPSILON {
                                continue;
                            }
                            let z = tile[j * n + i];
                            let dot =
                                (if base == left { z.re } else { z.im }) - drift * f64::from(mean);
                            let norm = (f64::from(stats.1) * f64::from(energy)).sqrt();
                            // Outward slack for transform error and rounding to f32.
                            if dot + 1e-4 < (f64::from(cutoff) - 1e-6) * norm {
                                continue;
                            }
                            if let Some(hit) = separate_from {
                                // Use a strict double-precision comparison for uniqueness.
                                let score = separate_score(frame, template, x, y);
                                if score > f64::from(hit.score) - 0.03 + 1e-6 {
                                    return Some(TemplateMatch {
                                        score: score as f32,
                                        box_xyxy: [x, y, x + template.width, y + template.height],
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
                            }
                        }
                    }
                }
            }
        }
        best
    };
    let Some(pool) = pool else {
        return scan(0, scratch, work);
    };
    drop(work);
    drop(scratch);
    let flag = super::CANCEL.with(|slot| slot.borrow().clone());
    let best = pool.install(|| {
        (0..bands)
            .into_par_iter()
            .map(|band| {
                let job = || {
                    scan(
                        band,
                        vec![Complex::default(); scratch_len],
                        vec![Complex::default(); n * n],
                    )
                };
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
