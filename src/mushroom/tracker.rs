//! High-speed, color-invariant 4-mushroom multi-object trajectory tracker.
//!
//! Self-calibrates a grayscale + Sobel-edge template from the live popup's 4 resting
//! slots, runs coarse-to-fine ZM-NCC + true 2D local-maxima detection,
//! and solves optimal 4-track global assignment with constant-velocity prediction,
//! vertical-arc separation, and occlusion coasting.

mod spotlight;
use super::vision::PopupRect;
#[cfg(test)]
use super::vision::SLOT_NORM_XS;
use image::RgbaImage;

pub(crate) const STAGE_W: usize = 192;
pub(crate) const STAGE_H: usize = 92;
const TPL_W: usize = 20;
const TPL_H: usize = 20;
const STAGE_Y0_NORM: f32 = 0.24;
const STAGE_Y1_NORM: f32 = 0.85;
/// Nominal anchor for the compact correlation template. High-contrast floor edges
/// are unreliable indicators of the resting row.
const REST_Y_NORM: f32 = 0.52;

/// Precomputed elliptical interior mask offsets `(tx, ty)` inside `TPL_W × TPL_H` so
/// background pixels outside the mushroom silhouette (e.g. dark backdrop vs white floor)
/// never corrupt template correlation when a mushroom arcs vertically.
fn interior_mask() -> &'static [(usize, usize)] {
    use std::sync::OnceLock;
    static MASK: OnceLock<Vec<(usize, usize)>> = OnceLock::new();
    MASK.get_or_init(|| {
        let cx = (TPL_W as f32 - 1.0) * 0.5;
        let cy = (TPL_H as f32 - 1.0) * 0.5;
        let rx = 9.5f32;
        let ry = 9.5f32;
        let mut pts = Vec::with_capacity(TPL_W * TPL_H);
        for ty in 0..TPL_H {
            let dy = (ty as f32 - cy) / ry;
            for tx in 0..TPL_W {
                let dx = (tx as f32 - cx) / rx;
                if dx * dx + dy * dy <= 1.0 {
                    pts.push((tx, ty));
                }
            }
        }
        pts
    })
}

/// One detected mushroom candidate peak in stage-buffer coordinates.
#[derive(Debug, Clone, Copy)]
struct Peak {
    x: f32,
    y: f32,
    score: f32,
}

/// State of one of the 4 tracked mushrooms.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Track {
    pub x: f32,
    pub y: f32,
    pub vx: f32,
    pub vy: f32,
    pub ax: f32,
    pub occluded_ms: u32,
}

/// A backlit interval yields a slot permutation, not pixel velocity.
#[derive(Clone, Copy, Debug)]
pub(super) struct SlotSegment {
    pub from: u8,
    pub to: u8,
    pub slots: [u8; 4],
    pub samples: usize,
    pub span_ms: u32,
    pub quality: f32,
    pub margin: f32,
    pub trusted: bool,
}

impl SlotSegment {
    pub(super) fn direction(&self) -> &'static str {
        match self.to.cmp(&self.from) {
            std::cmp::Ordering::Less => "左",
            std::cmp::Ordering::Greater => "右",
            std::cmp::Ordering::Equal => "同槽",
        }
    }
}

/// Outcome of feeding one frame into `MushroomTracker`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrackEvent {
    /// Still waiting for the shuffle to begin (or calibrating).
    WaitingMotion,
    /// Actively tracking 4 mushrooms in motion.
    Moving { current_target_slot: u8 },
    /// Motion has stopped and all 4 mushrooms have settled into resting slots.
    Settled { target_slot: u8, all_slots: [u8; 4] },
}

/// Self-calibrated 4-mushroom tracker for a single popup session (across all 4 rounds).
pub(crate) struct MushroomTracker {
    spotlight: Option<spotlight::Spotlight>,
    tpl_gray: Vec<f32>,
    tpl_edge: Vec<f32>,
    slot_xs: [f32; 4],
    rest_y: f32,
    tracks: [Track; 4],
    /// Index `0..4` into `tracks` representing Fiona (the marked target mushroom).
    target_id: usize,
    /// Calibration-frame grayscale stage used to reject static background false peaks.
    init_gray: Vec<f32>,
    prev_gray: Vec<f32>,
    /// Reusable stage-sized scratch buffers to avoid repeated large per-frame allocations.
    cur_gray: Vec<f32>,
    edge_buf: Vec<f32>,
    coarse_buf: Vec<f32>,
    cands_buf: Vec<(f32, usize, usize)>,
    peaks_buf: Vec<Peak>,
    pub(crate) in_motion: bool,
    pub(crate) motion_frames: u32,
    pub(crate) still_ms: u32,
    /// Whether at least one continuous clean stationary observation has established the
    /// current stillness baseline (prevents the first frame after motion or an interruption
    /// from crediting the preceding gap toward `still_ms`).
    still_evidence_armed: bool,
    /// Total frames processed in the current round.
    pub round_frames: u32,
    /// Last measured stage motion energy.
    pub last_motion: f32,
}

impl MushroomTracker {
    /// Initialize a new tracker from a resting popup frame and the locked initial target slot (`1..=4`).
    pub(crate) fn new(frame: &RgbaImage, popup: PopupRect, initial_target_slot: u8) -> Self {
        // Spotlight fitting never uses the full 2-D templates or NCC buffers.
        if let Some(spotlight) = spotlight::Spotlight::detect(frame, popup) {
            let slot_xs = popup.slot_xs_in(STAGE_W as u32);
            let rest_y =
                (REST_Y_NORM - STAGE_Y0_NORM) * STAGE_H as f32 / (STAGE_Y1_NORM - STAGE_Y0_NORM);
            let tracks = slot_xs.map(|x| Track {
                x,
                y: rest_y,
                vx: 0.,
                vy: 0.,
                ax: 0.,
                occluded_ms: 0,
            });
            return Self {
                spotlight: Some(spotlight),
                slot_xs,
                rest_y,
                tracks,
                target_id: initial_target_slot.clamp(1, 4) as usize - 1,
                tpl_gray: Vec::new(),
                tpl_edge: Vec::new(),
                init_gray: Vec::new(),
                prev_gray: Vec::new(),
                cur_gray: Vec::new(),
                edge_buf: Vec::new(),
                coarse_buf: Vec::new(),
                cands_buf: Vec::new(),
                peaks_buf: Vec::new(),
                in_motion: false,
                motion_frames: 0,
                still_ms: 0,
                still_evidence_armed: false,
                round_frames: 0,
                last_motion: 0.,
            };
        }
        let mut cur_gray = vec![0.0f32; STAGE_W * STAGE_H];
        let mut edge_buf = vec![0.0f32; STAGE_W * STAGE_H];
        let vw = STAGE_W - TPL_W + 1;
        let vh = STAGE_H - TPL_H + 1;
        let mut coarse_buf = vec![-1.0f32; ((vw + 1) / 2) * ((vh + 1) / 2)];
        let mut cands_buf = Vec::with_capacity(48);
        let mut peaks_buf = Vec::with_capacity(8);
        extract_stage_gray_into(frame, popup, &mut cur_gray);
        compute_sobel_mag_into(&cur_gray, STAGE_W, STAGE_H, &mut edge_buf);
        let slot_xs = popup.slot_xs_in(STAGE_W as u32);

        // Self-calibrate canonical mushroom template by averaging the 3 unmarked resting slots
        // (excluding the initially marked slot so its bright halo/eyes/arrow never pollute the template).
        let mask = interior_mask();
        let target_id = initial_target_slot.clamp(1, 4) as usize - 1;
        let rest_y =
            (REST_Y_NORM - STAGE_Y0_NORM) * STAGE_H as f32 / (STAGE_Y1_NORM - STAGE_Y0_NORM);
        let build_template = |centers: &[(f32, f32); 4]| -> (Vec<f32>, Vec<f32>) {
            let mut tg = vec![0.0f32; mask.len()];
            let mut te = vec![0.0f32; mask.len()];
            for (idx, &(cx, cy)) in centers.iter().enumerate() {
                if idx == target_id {
                    continue;
                }
                let x0 = (cx.round() as isize - (TPL_W as isize / 2))
                    .clamp(0, (STAGE_W - TPL_W) as isize) as usize;
                let y0 = (cy.round() as isize - (TPL_H as isize / 2))
                    .clamp(0, (STAGE_H - TPL_H) as isize) as usize;
                for (mi, &(tx, ty)) in mask.iter().enumerate() {
                    let src = (y0 + ty) * STAGE_W + x0 + tx;
                    tg[mi] += cur_gray[src] / 3.0;
                    te[mi] += edge_buf[src] / 3.0;
                }
            }
            normalize_zero_mean_unit(&mut tg);
            normalize_zero_mean_unit(&mut te);
            (tg, te)
        };
        let init_centers = std::array::from_fn(|i| (slot_xs[i], rest_y));
        let (mut tpl_gray, mut tpl_edge) = build_template(&init_centers);

        // Refine initial resting positions with one peak pass on the calibration frame.
        let mut tracks = std::array::from_fn(|i| Track {
            x: slot_xs[i],
            y: rest_y,
            vx: 0.0,
            vy: 0.0,
            ax: 0.0,
            occluded_ms: 0,
        });
        // Refine initial resting positions by matching each expected slot to its nearest strong peak,
        // then re-extracting the canonical template at the exact aligned resting centers.
        detect_peaks_into(
            &cur_gray,
            &edge_buf,
            &tpl_gray,
            &tpl_edge,
            0.30,
            |_, _, _| false,
            &mut coarse_buf,
            &mut cands_buf,
            &mut peaks_buf,
        );
        let mut matched_all = true;
        let mut refined = [(0.0f32, 0.0f32); 4];
        for i in 0..4 {
            let best_for_slot = peaks_buf
                .iter()
                .filter(|p| (p.x - slot_xs[i]).abs() < 18.0 && (p.y - rest_y).abs() < 12.0)
                .max_by(|a, b| a.score.total_cmp(&b.score));
            if let Some(p) = best_for_slot {
                refined[i] = (p.x, p.y);
            } else {
                matched_all = false;
                break;
            }
        }
        if matched_all {
            for i in 0..4 {
                tracks[i].x = refined[i].0;
                tracks[i].y = refined[i].1;
            }
            let (rg, re) = build_template(&refined);
            tpl_gray = rg;
            tpl_edge = re;
        }
        let refined_xs = [tracks[0].x, tracks[1].x, tracks[2].x, tracks[3].x];
        let refined_y = (tracks[0].y + tracks[1].y + tracks[2].y + tracks[3].y) * 0.25;

        Self {
            spotlight: None,
            tpl_gray,
            tpl_edge,
            slot_xs: refined_xs,
            rest_y: refined_y,
            tracks,
            target_id,
            init_gray: cur_gray.clone(),
            prev_gray: cur_gray.clone(),
            cur_gray,
            edge_buf,
            coarse_buf,
            cands_buf,
            peaks_buf,
            in_motion: false,
            motion_frames: 0,
            still_ms: 0,
            still_evidence_armed: false,
            round_frames: 0,
            last_motion: 0.0,
        }
    }

    /// Reset round state before the next shuffle round starts, anchoring the target at `slot` (`1..=4`).
    pub(crate) fn begin_next_round(
        &mut self,
        frame: &RgbaImage,
        popup: PopupRect,
        current_target_slot: u8,
    ) {
        for i in 0..4 {
            self.tracks[i] = Track {
                x: self.slot_xs[i],
                y: self.rest_y,
                vx: 0.0,
                vy: 0.0,
                ax: 0.0,
                occluded_ms: 0,
            };
        }
        if let Some(s) = &mut self.spotlight {
            s.reset();
        } else {
            extract_stage_gray_into(frame, popup, &mut self.cur_gray);
        }
        self.target_id = current_target_slot.clamp(1, 4) as usize - 1;
        self.init_gray.copy_from_slice(&self.cur_gray);
        self.prev_gray.copy_from_slice(&self.cur_gray);
        self.in_motion = false;
        self.motion_frames = 0;
        self.still_ms = 0;
        self.still_evidence_armed = false;
        self.round_frames = 0;
        self.last_motion = 0.0;
    }

    pub(super) fn uses_spotlight(&self) -> bool {
        self.spotlight.is_some()
    }

    pub(super) fn take_slot_segment(&mut self) -> Option<SlotSegment> {
        self.spotlight.as_mut()?.segment.take()
    }

    /// Invalidate accumulated continuous stillness evidence (e.g. after occlusion, structure loss,
    /// capture failure, or a long sampling gap) so the first recovered frame cannot settle at once.
    pub(crate) fn clear_stillness(&mut self) {
        if let Some(s) = &mut self.spotlight {
            s.interrupt();
        }
        self.still_ms = 0;
        self.still_evidence_armed = false;
    }

    /// Current 1-indexed slot (`1..=4`) nearest to the tracked target mushroom.
    pub(crate) fn target_slot(&self) -> u8 {
        nearest_slot(self.tracks[self.target_id].x, &self.slot_xs)
    }

    /// Current tracked state `(x, y, vx, vy, ax, occluded_ms)` of the marked target mushroom.
    pub(crate) fn target_track(&self) -> Track {
        self.tracks[self.target_id]
    }

    /// Current tracked states of all 4 mushrooms in stage coordinates (`192×92`).
    pub(crate) fn all_tracks(&self) -> [Track; 4] {
        self.tracks
    }

    /// Current horizontal/vertical movement direction label of the target mushroom.
    pub(crate) fn target_direction(&self) -> &'static str {
        let t = self.tracks[self.target_id];
        let h = if t.vx > 0.65 {
            "右"
        } else if t.vx < -0.65 {
            "左"
        } else {
            ""
        };
        let v = if t.vy < -0.55 {
            "上"
        } else if t.vy > 0.55 {
            "下"
        } else {
            ""
        };
        match (h, v) {
            ("右", "上") => "右上",
            ("右", "下") => "右下",
            ("左", "上") => "左上",
            ("左", "下") => "左下",
            ("右", "") => "右",
            ("左", "") => "左",
            ("", "上") => "上",
            ("", "下") => "下",
            _ => "静止",
        }
    }

    /// Feed one new frame captured `dt_ms` milliseconds after the previous frame.
    #[cfg(test)]
    pub(crate) fn update(&mut self, frame: &RgbaImage, popup: PopupRect, dt_ms: u32) -> TrackEvent {
        self.update_with_still_dt(frame, popup, dt_ms, dt_ms)
    }

    /// Feed one new frame with separate motion integration step (`motion_dt_ms`) and continuous
    /// visible stillness increment (`still_dt_ms`).
    ///
    /// Pass `still_dt_ms = 0` on the first recovered frame after an interruption or sampling gap
    /// so un-observed interruption time is never credited toward the `180 ms` settle gate.
    pub(crate) fn update_with_still_dt(
        &mut self,
        frame: &RgbaImage,
        popup: PopupRect,
        motion_dt_ms: u32,
        still_dt_ms: u32,
    ) -> TrackEvent {
        let dt_ms = motion_dt_ms.clamp(8, 120);
        let still_dt_ms = still_dt_ms.min(dt_ms);
        let dt_scale = (dt_ms as f32 / 16.67).clamp(0.5, 4.0);
        self.round_frames = self.round_frames.saturating_add(1);
        if let Some(s) = &mut self.spotlight {
            let (map, moved, ready) = s.update(frame, popup, dt_ms, self.target_id);
            for (i, slot) in map.iter().enumerate() {
                self.tracks[i].x = self.slot_xs[*slot];
            }
            let all_slots = map.map(|x| x as u8 + 1);
            let target_slot = all_slots[self.target_id];
            self.in_motion = moved && !ready;
            return if ready {
                TrackEvent::Settled {
                    target_slot,
                    all_slots,
                }
            } else if moved {
                TrackEvent::Moving {
                    current_target_slot: target_slot,
                }
            } else {
                TrackEvent::WaitingMotion
            };
        }

        extract_stage_gray_into(frame, popup, &mut self.cur_gray);
        compute_sobel_mag_into(&self.cur_gray, STAGE_W, STAGE_H, &mut self.edge_buf);

        // Compute mean absolute frame difference over the stage.
        let mut diff_sum = 0.0f32;
        for (&a, &b) in self.cur_gray.iter().zip(self.prev_gray.iter()) {
            diff_sum += (a - b).abs();
        }
        let motion = diff_sum / self.cur_gray.len() as f32;
        self.last_motion = motion;

        // Detect mushroom candidate peaks while rejecting static-background false peaks
        // BEFORE capping peak count, so horizon/curtain false peaks can never evict real mushrooms.
        {
            let slot_xs = &self.slot_xs;
            let rest_y = self.rest_y;
            let init_gray = &self.init_gray;
            let prev_gray = &self.prev_gray;
            let cur_gray = &self.cur_gray;
            let edge_buf = &self.edge_buf;
            let tpl_gray = &self.tpl_gray;
            let tpl_edge = &self.tpl_edge;
            detect_peaks_into(
                cur_gray,
                edge_buf,
                tpl_gray,
                tpl_edge,
                0.43,
                |px, py, sc| {
                    is_static_background_peak_with(
                        slot_xs, rest_y, init_gray, cur_gray, prev_gray, px, py, sc,
                    )
                },
                &mut self.coarse_buf,
                &mut self.cands_buf,
                &mut self.peaks_buf,
            );
        }
        std::mem::swap(&mut self.prev_gray, &mut self.cur_gray);
        let peaks = &self.peaks_buf;

        // Constant-velocity (+ bounded same-direction acceleration) prediction for each track.
        // Along a vertical swap arc, motion away from `rest_y` decelerates toward the apex,
        // so damp outward `vy` extrapolation to avoid overshooting into the stage ceiling/floor.
        let preds: [(f32, f32); 4] = std::array::from_fn(|i| {
            let t = self.tracks[i];
            let vx_eff = if t.occluded_ms > 0 {
                t.vx + 0.5 * t.ax
            } else {
                t.vx + 0.35 * t.ax
            };
            let vy_step = if (t.y - self.rest_y) * t.vy > 0.0 {
                t.vy * 0.45
            } else {
                t.vy
            };
            (
                (t.x + vx_eff * dt_scale).clamp(8.0, (STAGE_W - 8) as f32),
                (t.y + vy_step * dt_scale).clamp(16.0, (STAGE_H - 16) as f32),
            )
        });

        // Detect which tracks are currently in close crossing proximity with another track.
        // Scale proximity radius modestly with dt_scale so fast/coarse captures also trigger crossing mode.
        // Never let two long-occluded (> 200ms) tracks keep each other permanently deadlocked in crossing mode.
        let cross_rad = (24.0 * dt_scale.sqrt().max(1.0)).min(34.0);
        let mut crossing = [false; 4];
        let mut close_now = [false; 4];
        for i in 0..4 {
            for j in (i + 1)..4 {
                if self.tracks[i].occluded_ms >= 200 && self.tracks[j].occluded_ms >= 200 {
                    continue;
                }
                let d_pred = (preds[i].0 - preds[j].0).hypot(preds[i].1 - preds[j].1);
                let d_cur = (self.tracks[i].x - self.tracks[j].x)
                    .hypot(self.tracks[i].y - self.tracks[j].y);
                if d_pred < cross_rad || d_cur < 22.0 {
                    crossing[i] = true;
                    crossing[j] = true;
                }
                if d_cur < 15.0 {
                    close_now[i] = true;
                    close_now[j] = true;
                }
            }
        }
        for i in 0..4 {
            if self.tracks[i].occluded_ms >= 220 {
                crossing[i] = false;
            }
        }

        // Optimal global assignment with explicit occlusion/missed-detection option per track.
        // IMPORTANT: occluded tracks must NEVER have a higher occlusion penalty than visible tracks,
        // otherwise the global optimizer will let an occluded track hijack a visible track's peak
        // just to avoid the higher penalty.
        let k = peaks.len().min(6);
        let occ_costs: [f32; 4] = std::array::from_fn(|i| {
            let base = if crossing[i] {
                19.0
            } else if self.tracks[i].occluded_ms > 0 {
                26.0
            } else {
                32.0
            };
            (base * dt_scale.sqrt().max(1.0)).powi(2)
        });

        let mut pair_cost = [[f32::INFINITY; 6]; 4];
        for i in 0..4 {
            let gate_base = if self.tracks[i].occluded_ms >= 90 && !crossing[i] {
                54.0
            } else {
                36.0
            };
            let max_gate = (gate_base * dt_scale.sqrt().max(1.0)).min(84.0);
            let max_gate_sq = max_gate * max_gate;
            for pi in 0..k {
                let p = peaks[pi];
                // Reject low-confidence motion-blur ghosts when a track is crossing
                if crossing[i] && p.score < 0.36 {
                    continue;
                }
                let dx = p.x - preds[i].0;
                let dy = p.y - preds[i].1;
                let d_cur_sq = (p.x - self.tracks[i].x).powi(2) + (p.y - self.tracks[i].y).powi(2);
                let dy_w = if crossing[i] { 2.60 } else { 2.10 };
                let d2 = dx * dx + dy_w * dy * dy;
                if d2 > max_gate_sq && d_cur_sq > max_gate_sq {
                    continue;
                }
                let nvx = (p.x - self.tracks[i].x) / dt_scale;
                let nvy = (p.y - self.tracks[i].y) / dt_scale;
                let raw_dvx = nvx - self.tracks[i].vx;
                // Smoothstep swaps naturally accelerate 2-3x in the same horizontal direction on
                // early frames; discount same-direction acceleration so a moving track isn't
                // outbid by a stationary neighbor when crossing over it, while keeping a cap so
                // a slow track can't jump 3x faster to hijack a fast track's peak.
                let dvx = if self.tracks[i].vx.abs() > 1.0
                    && nvx * self.tracks[i].vx > 0.0
                    && nvx.abs() > self.tracks[i].vx.abs()
                    && nvx.abs() <= self.tracks[i].vx.abs() * 2.35
                {
                    raw_dvx * 0.50
                } else {
                    raw_dvx
                };
                let dvy = nvy - self.tracks[i].vy;
                // Scale velocity deviation linearly with dt_scale (matching occ_costs) so coarse
                // 33..40ms captures never drop into spurious occlusion during rapid braking.
                let vel_w = if crossing[i] {
                    0.65 * dt_scale
                } else if self.tracks[i].occluded_ms > 0 {
                    0.22 * dt_scale
                } else {
                    0.12 * dt_scale
                };
                // Penalize reversing horizontal direction while crossing/coasting unless clearly braking to rest.
                let rev_pen = if crossing[i]
                    && self.tracks[i].vx.abs() > 1.5
                    && nvx * self.tracks[i].vx < -1.0
                {
                    280.0
                } else {
                    0.0
                };
                pair_cost[i][pi] =
                    d2 + vel_w * (dvx * dvx + dvy * dvy) + rev_pen + (1.0 - p.score) * 20.0;
            }
        }

        let mut best_total = f32::INFINITY;
        let mut best_choice: [Option<usize>; 4] = [None; 4];
        let mut cur_choice: [Option<usize>; 4] = [None; 4];
        let mut used_peak = [false; 6];
        solve_assignment_dfs(
            0,
            k,
            &pair_cost,
            &occ_costs,
            0.0,
            &mut used_peak,
            &mut cur_choice,
            &mut best_total,
            &mut best_choice,
        );

        let mut assigned: [Option<(f32, f32)>; 4] =
            std::array::from_fn(|i| best_choice[i].map(|pi| (peaks[pi].x, peaks[pi].y)));
        let mut recovered = [false; 4];

        let mut peak_taken = [false; 6];
        for c in best_choice.iter().flatten() {
            peak_taken[*c] = true;
        }

        // Unique-remainder 4-mushroom bijection: when 3 tracks are already matched and
        // exactly 1 track and 1 strong peak (`score >= 0.62`) remain unmatched, they are
        // unambiguously the same mushroom (e.g. a fast outer track re-emerging after a
        // 1-2 frame occlusion ahead of its slow pre-occlusion coast estimate).
        let mut unm_tracks = [0usize; 4];
        let mut unm_t_cnt = 0usize;
        for i in 0..4 {
            if assigned[i].is_none() {
                unm_tracks[unm_t_cnt] = i;
                unm_t_cnt += 1;
            }
        }
        if unm_t_cnt == 1 {
            let mut unm_strong_pi = None;
            let mut unm_strong_cnt = 0usize;
            for pi in 0..k {
                if !peak_taken[pi] && peaks[pi].score >= 0.62 {
                    unm_strong_pi = Some(pi);
                    unm_strong_cnt += 1;
                }
            }
            if unm_strong_cnt == 1 {
                if let Some(pi) = unm_strong_pi {
                    let ti = unm_tracks[0];
                    peak_taken[pi] = true;
                    assigned[ti] = Some((peaks[pi].x, peaks[pi].y));
                    if self.tracks[ti].occluded_ms > 80 {
                        recovered[ti] = true;
                    }
                }
            }
        }

        // Recovery pass: only when a track has been occluded in open space (not crossing)
        // for >= 120ms and an unassigned strong peak exists, re-acquire the closest one so
        // a track can never stay permanently stranded.
        for i in 0..4 {
            if assigned[i].is_none()
                && ((!crossing[i] && self.tracks[i].occluded_ms >= 120)
                    || self.tracks[i].occluded_ms >= 220)
            {
                let mut best_pi = None;
                let mut best_d = f32::INFINITY;
                for pi in 0..k {
                    if !peak_taken[pi] && peaks[pi].score >= 0.50 {
                        let d = (peaks[pi].x - preds[i].0).hypot(peaks[pi].y - preds[i].1);
                        if d < best_d {
                            best_d = d;
                            best_pi = Some(pi);
                        }
                    }
                }
                if let Some(pi) = best_pi {
                    peak_taken[pi] = true;
                    assigned[i] = Some((peaks[pi].x, peaks[pi].y));
                    recovered[i] = true;
                }
            }
        }

        // 3. Update track positions & velocities; coast occluded tracks smoothly through crossings.
        let mut max_speed = 0.0f32;
        let mut max_step_disp = 0.0f32;
        let mut max_rest_disp = 0.0f32;
        for i in 0..4 {
            if let Some((nx, ny)) = assigned[i] {
                let disp = (nx - self.tracks[i].x).hypot(ny - self.tracks[i].y);
                if !recovered[i] && disp > max_step_disp {
                    max_step_disp = disp;
                }
                if recovered[i] {
                    // Teleport re-acquisition after occlusion: zero velocity so a large snap
                    // jump never injects artificial speed that blocks settling.
                    self.tracks[i].vx = 0.0;
                    self.tracks[i].vy = 0.0;
                    self.tracks[i].ax = 0.0;
                } else {
                    let prev_vx = self.tracks[i].vx;
                    let inst_vx = (nx - self.tracks[i].x) / dt_scale;
                    let inst_vy = (ny - self.tracks[i].y) / dt_scale;
                    // Only dampen velocity blending when two mushrooms are actually close enough
                    // for merged-blob pull (`close_now`), preserving true pre-crossing momentum.
                    let alpha = if close_now[i] {
                        0.40
                    } else if self.tracks[i].occluded_ms >= 60 {
                        0.45
                    } else {
                        0.95
                    };
                    self.tracks[i].vx = alpha * inst_vx + (1.0 - alpha) * self.tracks[i].vx;
                    self.tracks[i].vy = alpha * inst_vy + (1.0 - alpha) * self.tracks[i].vy;
                    // Retain bounded same-direction acceleration (early smoothstep ramp-up) so a
                    // fast outer track entering mid-swap occlusion coasts fast enough to overtake
                    // the slower inner track instead of falling behind it.
                    let dvx_step = self.tracks[i].vx - prev_vx;
                    if !close_now[i]
                        && self.tracks[i].occluded_ms == 0
                        && prev_vx.abs() > 0.8
                        && self.tracks[i].vx * prev_vx > 0.0
                        && self.tracks[i].vx.abs() > prev_vx.abs()
                    {
                        self.tracks[i].ax = dvx_step.clamp(-4.5, 4.5);
                    } else {
                        self.tracks[i].ax *= 0.25;
                    }
                }
                self.tracks[i].x = nx;
                self.tracks[i].y = ny;
                self.tracks[i].occluded_ms = 0;
            } else {
                let disp = (preds[i].0 - self.tracks[i].x).hypot(preds[i].1 - self.tracks[i].y);
                if disp > max_step_disp {
                    max_step_disp = disp;
                }
                let coast_vx = self.tracks[i].vx + 0.5 * self.tracks[i].ax;
                self.tracks[i].x = preds[i].0;
                self.tracks[i].y = preds[i].1;
                // While crossing another mushroom (or briefly occluded < 150ms), preserve horizontal
                // momentum so slow multi-frame crossings glide right out the other side, while gently
                // damping vertical velocity to follow the apex of an arc instead of drifting off-stage.
                let damp_x = if crossing[i] || self.tracks[i].occluded_ms < 150 {
                    0.99
                } else {
                    0.82
                };
                let damp_y = 0.35;
                self.tracks[i].vx = coast_vx * damp_x;
                self.tracks[i].vy *= damp_y;
                self.tracks[i].ax *= 0.45;
                // Stop coasting into stage borders.
                if self.tracks[i].x <= 10.0 || self.tracks[i].x >= (STAGE_W - 10) as f32 {
                    self.tracks[i].vx = 0.0;
                    self.tracks[i].ax = 0.0;
                }
                if self.tracks[i].y <= 17.0 || self.tracks[i].y >= (STAGE_H - 17) as f32 {
                    self.tracks[i].vy = 0.0;
                }
                self.tracks[i].occluded_ms = self.tracks[i].occluded_ms.saturating_add(dt_ms);
            }
            let spd = self.tracks[i].vx.hypot(self.tracks[i].vy);
            if spd > max_speed {
                max_speed = spd;
            }
            let rest_d = (self.tracks[i].x - self.slot_xs[i]).hypot(self.tracks[i].y - self.rest_y);
            if rest_d > max_rest_disp {
                max_rest_disp = rest_d;
            }
        }

        // 4. Motion / Settle state transitions.
        // Use tracked displacement & velocity (immune to additive pixel noise) so noisy resting
        // frames always settle cleanly while ease-in-out troughs never trigger prematurely.
        let all_matched = self.tracks.iter().all(|t| t.occluded_ms == 0);
        let target_visible = self.tracks[self.target_id].occluded_ms == 0;
        let final_slots = assign_final_slots(&self.tracks, &self.slot_xs);
        let all_distinct_at_rest = all_matched
            && self.tracks.iter().enumerate().all(|(i, t)| {
                let sx = self.slot_xs[(final_slots[i] - 1) as usize];
                (t.x - sx).abs() < 5.5 && (t.y - self.rest_y).abs() < 5.5
            });
        let all_near_rest = all_distinct_at_rest;
        let actively_moving = if all_near_rest {
            max_speed > 1.55 || max_step_disp > 3.0
        } else {
            max_speed > 0.85 || max_step_disp > 1.8
        };
        if !self.in_motion {
            if max_speed > 1.45 || max_rest_disp > 5.0 {
                self.in_motion = true;
                self.motion_frames = 1;
                self.still_ms = 0;
                self.still_evidence_armed = false;
                return TrackEvent::Moving {
                    current_target_slot: self.target_slot(),
                };
            }
            return TrackEvent::WaitingMotion;
        }

        if actively_moving || !target_visible || !all_distinct_at_rest {
            if actively_moving {
                self.motion_frames = self.motion_frames.saturating_add(1);
            }
            // Missing any slot or relying on prediction clears continuous stillness evidence so
            // the first recovered frame can never immediately emit `Settled`.
            self.still_ms = 0;
            self.still_evidence_armed = false;
            TrackEvent::Moving {
                current_target_slot: self.target_slot(),
            }
        } else {
            if !self.still_evidence_armed {
                // First clean stationary observation after motion or interruption establishes the
                // baseline only; it contributes 0 ms of stillness.
                self.still_evidence_armed = true;
                self.still_ms = 0;
            } else {
                self.still_ms = self.still_ms.saturating_add(still_dt_ms);
            }
            if self.still_ms >= 180 && self.motion_frames >= 3 {
                // Resolve final distinct slot assignment (guaranteed bijection onto 1..=4).
                let all_slots = final_slots;
                let target_slot = all_slots[self.target_id];
                // Settling is an observation, not a dispatch. A disabled or
                // covered button may still prevent this frame from being used.
                // Keep testing visible rest until the engine accepts a receipt
                // and calls begin_next_round, or motion interrupts stillness.
                TrackEvent::Settled {
                    target_slot,
                    all_slots,
                }
            } else {
                TrackEvent::Moving {
                    current_target_slot: self.target_slot(),
                }
            }
        }
    }
}

/// Return true when `(px, py)` sits away from all 4 resting slots AND its `TPL_W × TPL_H`
/// patch is unchanged from the calibration frame (or unchanged from the previous frame with a
/// weak correlation score, catching horizon ridges uncovered once the initial arrow fades).
#[allow(clippy::too_many_arguments)]
fn is_static_background_peak_with(
    slot_xs: &[f32; 4],
    rest_y: f32,
    init_gray: &[f32],
    gray: &[f32],
    prev_gray: &[f32],
    px: f32,
    py: f32,
    score: f32,
) -> bool {
    let near_rest = slot_xs
        .iter()
        .any(|&sx| (px - sx).hypot(py - rest_y) < 14.0);
    if near_rest {
        return false;
    }
    let x0 =
        (px.round() as isize - (TPL_W as isize / 2)).clamp(0, (STAGE_W - TPL_W) as isize) as usize;
    let y0 =
        (py.round() as isize - (TPL_H as isize / 2)).clamp(0, (STAGE_H - TPL_H) as isize) as usize;
    let mut diff_init = 0.0f32;
    let mut diff_prev = 0.0f32;
    for ty in 0..TPL_H {
        let off = (y0 + ty) * STAGE_W + x0;
        for tx in 0..TPL_W {
            let g = gray[off + tx];
            diff_init += (g - init_gray[off + tx]).abs();
            diff_prev += (g - prev_gray[off + tx]).abs();
        }
    }
    let n = (TPL_W * TPL_H) as f32;
    let mad_init = diff_init / n;
    let mad_prev = diff_prev / n;
    // With up to ±15 sensor noise, two static frames have E[|e1-e2|] ≈ 10.0, whereas
    // a real mushroom moving onto empty stage changes the patch MAD by > 35.
    mad_init < 13.5 || (score < 0.58 && mad_prev < 11.5)
}

/// Guaranteed 1-to-1 bijection from the 4 settled tracks to resting slots `1..=4`.
fn assign_final_slots(tracks: &[Track; 4], slot_xs: &[f32; 4]) -> [u8; 4] {
    let mut best_cost = f32::INFINITY;
    let mut best_perm = [0usize, 1, 2, 3];
    for_each_k_perm4(4, |perm| {
        let mut cost = 0.0f32;
        for i in 0..4 {
            let dx = tracks[i].x - slot_xs[perm[i]];
            cost += dx * dx;
        }
        if cost < best_cost {
            best_cost = cost;
            best_perm = perm;
        }
    });
    [
        (best_perm[0] + 1) as u8,
        (best_perm[1] + 1) as u8,
        (best_perm[2] + 1) as u8,
        (best_perm[3] + 1) as u8,
    ]
}

fn nearest_slot(x: f32, slot_xs: &[f32; 4]) -> u8 {
    let mut best_i = 0usize;
    let mut best_d = f32::INFINITY;
    for (i, &sx) in slot_xs.iter().enumerate() {
        let d = (x - sx).abs();
        if d < best_d {
            best_d = d;
            best_i = i;
        }
    }
    (best_i + 1) as u8
}

/// Fast bilinear downscale of the popup stage band directly into a `STAGE_W × STAGE_H` grayscale buffer.
fn extract_stage_gray_into(frame: &RgbaImage, popup: PopupRect, out: &mut [f32]) {
    let (fw, fh) = frame.dimensions();
    let raw = frame.as_raw();
    let sx0 = popup.x as f32;
    let sy0 = popup.y as f32 + popup.h as f32 * STAGE_Y0_NORM;
    let sw = popup.w as f32;
    let sh = popup.h as f32 * (STAGE_Y1_NORM - STAGE_Y0_NORM);

    for dy in 0..STAGE_H {
        let fy = (sy0 + (dy as f32 + 0.5) * sh / STAGE_H as f32).clamp(0.0, (fh - 1) as f32);
        let y = fy as u32;
        let row_off = (y * fw) as usize;
        for dx in 0..STAGE_W {
            let fx = (sx0 + (dx as f32 + 0.5) * sw / STAGE_W as f32).clamp(0.0, (fw - 1) as f32);
            let idx = (row_off + fx as usize) * 4;
            let r = raw[idx] as f32;
            let g = raw[idx + 1] as f32;
            let b = raw[idx + 2] as f32;
            out[dy * STAGE_W + dx] = 0.299 * r + 0.587 * g + 0.114 * b;
        }
    }
}

/// Fast 3×3 Sobel gradient magnitude on `w × h` grayscale buffer.
fn compute_sobel_mag_into(gray: &[f32], w: usize, h: usize, out: &mut [f32]) {
    out.fill(0.0);
    for y in 1..h - 1 {
        let r0 = (y - 1) * w;
        let r1 = y * w;
        let r2 = (y + 1) * w;
        for x in 1..w - 1 {
            let gx = -gray[r0 + x - 1] + gray[r0 + x + 1] - 2.0 * gray[r1 + x - 1]
                + 2.0 * gray[r1 + x + 1]
                - gray[r2 + x - 1]
                + gray[r2 + x + 1];
            let gy = -gray[r0 + x - 1] - 2.0 * gray[r0 + x] - gray[r0 + x + 1]
                + gray[r2 + x - 1]
                + 2.0 * gray[r2 + x]
                + gray[r2 + x + 1];
            out[r1 + x] = (gx * gx + gy * gy).sqrt();
        }
    }
}

fn normalize_zero_mean_unit(buf: &mut [f32]) {
    let mean = buf.iter().sum::<f32>() / buf.len().max(1) as f32;
    let mut norm_sq = 0.0f32;
    for v in buf.iter_mut() {
        *v -= mean;
        norm_sq += *v * *v;
    }
    let inv = if norm_sq > 1e-6 {
        1.0 / norm_sq.sqrt()
    } else {
        0.0
    };
    for v in buf.iter_mut() {
        *v *= inv;
    }
}

/// Compute combined grayscale + edge ZM-NCC at top-left `(x0, y0)` in `STAGE_W × STAGE_H`.
#[inline]
fn ncc_at(
    gray: &[f32],
    edge: &[f32],
    tpl_gray: &[f32],
    tpl_edge: &[f32],
    x0: usize,
    y0: usize,
) -> f32 {
    let mask = interior_mask();
    let n = mask.len() as f32;
    let mut sum_g = 0.0f32;
    let mut sum_g2 = 0.0f32;
    let mut dot_g = 0.0f32;
    let mut sum_e = 0.0f32;
    let mut sum_e2 = 0.0f32;
    let mut dot_e = 0.0f32;

    let base = y0 * STAGE_W + x0;
    for (mi, &(tx, ty)) in mask.iter().enumerate() {
        let idx = base + ty * STAGE_W + tx;
        let g = gray[idx];
        let e = edge[idx];
        sum_g += g;
        sum_g2 += g * g;
        dot_g += g * tpl_gray[mi];
        sum_e += e;
        sum_e2 += e * e;
        dot_e += e * tpl_edge[mi];
    }
    let var_g = (sum_g2 - sum_g * sum_g / n).max(0.0);
    let var_e = (sum_e2 - sum_e * sum_e / n).max(0.0);
    let cg = if var_g > 1.0 {
        dot_g / var_g.sqrt()
    } else {
        0.0
    };
    let ce = if var_e > 1.0 {
        dot_e / var_e.sqrt()
    } else {
        0.0
    };
    0.45 * cg + 0.55 * ce
}

/// Coarse-to-fine true 2D local-maxima peak detector (`step = 2` coarse + `±2` fine refinement).
#[allow(clippy::too_many_arguments)]
fn detect_peaks_into(
    gray: &[f32],
    edge: &[f32],
    tpl_gray: &[f32],
    tpl_edge: &[f32],
    thresh: f32,
    is_rejected: impl Fn(f32, f32, f32) -> bool,
    coarse: &mut Vec<f32>,
    cands: &mut Vec<(f32, usize, usize)>,
    peaks: &mut Vec<Peak>,
) {
    let vw = STAGE_W - TPL_W + 1;
    let vh = STAGE_H - TPL_H + 1;
    let cw = (vw + 1) / 2;
    let ch = (vh + 1) / 2;
    coarse.resize(cw * ch, -1.0f32);

    for cy in 0..ch {
        let y = cy * 2;
        for cx in 0..cw {
            let x = cx * 2;
            coarse[cy * cw + cx] = ncc_at(gray, edge, tpl_gray, tpl_edge, x, y);
        }
    }

    // Find true 2D local maxima in 3×3 coarse neighborhood (equivalent to ~6×6 in stage space)
    // so two vertically offset crossing mushrooms remain two distinct peaks.
    // Use a looser coarse threshold because `step = 2` grid points can sit 1px off the sharp peak
    // center, then enforce the exact `thresh` after `±2` fine refinement.
    let coarse_thresh = (thresh * 0.55).min(0.28);
    cands.clear();
    for cy in 0..ch {
        for cx in 0..cw {
            let val = coarse[cy * cw + cx];
            if val < coarse_thresh {
                continue;
            }
            let y_lo = cy.saturating_sub(1);
            let y_hi = (cy + 1).min(ch - 1);
            let x_lo = cx.saturating_sub(1);
            let x_hi = (cx + 1).min(cw - 1);
            let mut is_max = true;
            'nbr: for ny in y_lo..=y_hi {
                for nx in x_lo..=x_hi {
                    if (nx != cx || ny != cy) && coarse[ny * cw + nx] > val {
                        is_max = false;
                        break 'nbr;
                    }
                }
            }
            if is_max {
                cands.push((val, cx * 2, cy * 2));
            }
        }
    }
    cands.sort_unstable_by(|a, b| {
        b.0.total_cmp(&a.0)
            .then_with(|| a.2.cmp(&b.2))
            .then_with(|| a.1.cmp(&b.1))
    });

    // Refine candidates in ±2 full-res window, rejecting static background before capping count.
    peaks.clear();
    for &(_, bx, by) in cands.iter().take(48) {
        let x_lo = bx.saturating_sub(2);
        let x_hi = (bx + 2).min(vw - 1);
        let y_lo = by.saturating_sub(2);
        let y_hi = (by + 2).min(vh - 1);
        let mut best_s = -1.0f32;
        let mut best_x = bx;
        let mut best_y = by;
        for y in y_lo..=y_hi {
            for x in x_lo..=x_hi {
                let s = ncc_at(gray, edge, tpl_gray, tpl_edge, x, y);
                if s > best_s {
                    best_s = s;
                    best_x = x;
                    best_y = y;
                }
            }
        }
        if best_s < thresh {
            continue;
        }
        // 3-point parabolic sub-pixel refinement to suppress ±1-2px noise jitter at rest.
        let sub_x = if best_x > 0 && best_x + 1 < vw {
            let sl = ncc_at(gray, edge, tpl_gray, tpl_edge, best_x - 1, best_y);
            let sr = ncc_at(gray, edge, tpl_gray, tpl_edge, best_x + 1, best_y);
            let denom = sl - 2.0 * best_s + sr;
            if denom.abs() > 1e-5 {
                (0.5 * (sl - sr) / denom).clamp(-0.5, 0.5)
            } else {
                0.0
            }
        } else {
            0.0
        };
        let sub_y = if best_y > 0 && best_y + 1 < vh {
            let su = ncc_at(gray, edge, tpl_gray, tpl_edge, best_x, best_y - 1);
            let sd = ncc_at(gray, edge, tpl_gray, tpl_edge, best_x, best_y + 1);
            let denom = su - 2.0 * best_s + sd;
            if denom.abs() > 1e-5 {
                (0.5 * (su - sd) / denom).clamp(-0.5, 0.5)
            } else {
                0.0
            }
        } else {
            0.0
        };
        let px = best_x as f32 + sub_x + TPL_W as f32 * 0.5;
        let py = best_y as f32 + sub_y + TPL_H as f32 * 0.5;
        if is_rejected(px, py, best_s) {
            continue;
        }
        let dup = peaks.iter().any(|other| {
            let dx = (px - other.x).abs();
            let dy = (py - other.y).abs();
            if dx.hypot(dy) < 9.0 {
                return true;
            }
            // Suppress weak vertical self-correlation lobes (~15px above/below a strong mushroom peak).
            best_s < 0.52 && other.score >= 0.65 && dx < 6.0 && dy < 19.0
        });
        if !dup {
            peaks.push(Peak {
                x: px,
                y: py,
                score: best_s,
            });
            if peaks.len() >= 8 {
                break;
            }
        }
    }
    peaks.sort_unstable_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.y.total_cmp(&b.y))
            .then_with(|| a.x.total_cmp(&b.x))
    });
}

/// Enumerate all 4-element permutations drawn from `0..k` (`k >= 4`).
fn for_each_k_perm4(k: usize, mut f: impl FnMut([usize; 4])) {
    for a in 0..k {
        for b in 0..k {
            if b == a {
                continue;
            }
            for c in 0..k {
                if c == a || c == b {
                    continue;
                }
                for d in 0..k {
                    if d == a || d == b || d == c {
                        continue;
                    }
                    f([a, b, c, d]);
                }
            }
        }
    }
}

/// Exact branch-and-bound DFS solving the 4-track-to-k-peak assignment with occlusion option.
#[allow(clippy::too_many_arguments)]
fn solve_assignment_dfs(
    track_idx: usize,
    k: usize,
    pair_cost: &[[f32; 6]; 4],
    occ_costs: &[f32; 4],
    acc_cost: f32,
    used_peak: &mut [bool; 6],
    cur_choice: &mut [Option<usize>; 4],
    best_total: &mut f32,
    best_choice: &mut [Option<usize>; 4],
) {
    if acc_cost >= *best_total {
        return;
    }
    if track_idx == 4 {
        *best_total = acc_cost;
        *best_choice = *cur_choice;
        return;
    }
    // Option A: match track_idx to an unused peak within gate.
    for pi in 0..k {
        if !used_peak[pi] && pair_cost[track_idx][pi].is_finite() {
            used_peak[pi] = true;
            cur_choice[track_idx] = Some(pi);
            solve_assignment_dfs(
                track_idx + 1,
                k,
                pair_cost,
                occ_costs,
                acc_cost + pair_cost[track_idx][pi],
                used_peak,
                cur_choice,
                best_total,
                best_choice,
            );
            used_peak[pi] = false;
        }
    }
    // Option B: track_idx is occluded this frame -> coast via constant-velocity prediction.
    cur_choice[track_idx] = None;
    solve_assignment_dfs(
        track_idx + 1,
        k,
        pair_cost,
        occ_costs,
        acc_cost + occ_costs[track_idx],
        used_peak,
        cur_choice,
        best_total,
        best_choice,
    );
}

/// Expose canonical normalized slot x-coordinates for tests & diagnostics.
#[cfg(test)]
pub(crate) fn canonical_slot_xs() -> [f32; 4] {
    SLOT_NORM_XS
}
