//! Comprehensive unit & synthetic 120-scenario closed-loop test suite for the mushroom tracker.
//!
//! Covers:
//! - Real captured fixtures (reference arrow image + video popup frames)
//! - Negative rejection (blank, noise, off-center panels, non-popup UI)
//! - 120 synthetic multi-round animated video scenarios spanning:
//!   * All 4 initial target slots (1, 2, 3, 4)
//!   * Rotating / tilted / bobbing / fading arrows, eyes-only cues, halo cues
//!   * Diverse shuffle topologies: adjacent swaps, long-range (1<->4), simultaneous dual swaps,
//!     3-way rotations, head-on crossings with vertical arcs & heavy mid-cross overlap
//!   * Variable speeds (slow, medium, fast, ultra-fast) & capture intervals (16ms, 25ms, 33ms, 40ms)
//!   * Lighting tints, cast shadows, Gaussian/salt noise, motion blur, DPI resolutions & offsets
//!   * Full 4-round closed loop -> 4 digit button clicks -> green "確認" button click

use super::*;
use image::{Rgba, RgbaImage};
use std::time::Instant;

fn fixture(bytes: &[u8]) -> RgbaImage {
    image::load_from_memory(bytes).unwrap().to_rgba8()
}

/// Deterministic xorshift32 PRNG for reproducible synthetic scenarios.
struct Rng(u32);

impl Rng {
    fn new(seed: u32) -> Self {
        Self(seed.max(1))
    }
    fn next_u32(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        x
    }
    fn range_usize(&mut self, lo: usize, hi_excl: usize) -> usize {
        lo + (self.next_u32() as usize % (hi_excl - lo).max(1))
    }
}

#[derive(Clone, Copy)]
enum SwapPattern {
    SinglePair(usize, usize),
    DualPairs((usize, usize), (usize, usize)),
    ThreeCycle(usize, usize, usize),
}

#[derive(Clone, Copy)]
struct SceneConfig {
    seed: u32,
    frame_w: u32,
    frame_h: u32,
    popup_x: u32,
    popup_y: u32,
    popup_w: u32,
    popup_h: u32,
    initial_slot: u8, // 1..=4
    arrow_angle_deg: f32,
    eyes_only: bool,
    shadow_strength: f32, // 0.0..=0.45
    color_tint: [f32; 3], // RGB multipliers (e.g. left/right stage tint)
    noise_level: u8,
    dt_ms: u32,
    swap_duration_ms: u32,
    swaps_per_round: usize,
    arc_height_frac: f32,
    motion_blur_ghost: bool,
}

fn clamp_u8(v: f32) -> u8 {
    v.round().clamp(0.0, 255.0) as u8
}

fn blend_px(img: &mut RgbaImage, x: i32, y: i32, color: [u8; 3], alpha: f32) {
    if x < 0 || y < 0 || x >= img.width() as i32 || y >= img.height() as i32 {
        return;
    }
    let p = img.get_pixel_mut(x as u32, y as u32);
    let inv = 1.0 - alpha;
    p[0] = clamp_u8(p[0] as f32 * inv + color[0] as f32 * alpha);
    p[1] = clamp_u8(p[1] as f32 * inv + color[1] as f32 * alpha);
    p[2] = clamp_u8(p[2] as f32 * inv + color[2] as f32 * alpha);
    p[3] = 255;
}

fn fill_rect(img: &mut RgbaImage, x0: i32, y0: i32, w: i32, h: i32, color: [u8; 3]) {
    let x_lo = x0.max(0);
    let y_lo = y0.max(0);
    let x_hi = (x0 + w).min(img.width() as i32);
    let y_hi = (y0 + h).min(img.height() as i32);
    for y in y_lo..y_hi {
        for x in x_lo..x_hi {
            *img.get_pixel_mut(x as u32, y as u32) = Rgba([color[0], color[1], color[2], 255]);
        }
    }
}

fn fill_ellipse(
    img: &mut RgbaImage,
    cx: f32,
    cy: f32,
    rx: f32,
    ry: f32,
    color: [u8; 3],
    alpha: f32,
) {
    let x0 = (cx - rx).floor() as i32;
    let x1 = (cx + rx).ceil() as i32;
    let y0 = (cy - ry).floor() as i32;
    let y1 = (cy + ry).ceil() as i32;
    for y in y0..=y1 {
        let dy = (y as f32 - cy) / ry.max(1.0);
        for x in x0..=x1 {
            let dx = (x as f32 - cx) / rx.max(1.0);
            if dx * dx + dy * dy <= 1.0 {
                blend_px(img, x, y, color, alpha);
            }
        }
    }
}

/// Draw a stylized mushroom sprite matching Fiona's silhouette: dark outline, dotted cap,
/// golden crown, cream face, optional blue eyes/halo, and optional cast ground shadow.
fn draw_mushroom(
    img: &mut RgbaImage,
    cx: f32,
    cy: f32,
    pw: f32,
    ph: f32,
    is_marked: bool,
    shadow_strength: f32,
    tint: [f32; 3],
    alpha: f32,
) {
    let rx = pw * 0.072;
    let ry = ph * 0.095;

    let apply_tint = |rgb: [u8; 3]| -> [u8; 3] {
        [
            clamp_u8(rgb[0] as f32 * tint[0]),
            clamp_u8(rgb[1] as f32 * tint[1]),
            clamp_u8(rgb[2] as f32 * tint[2]),
        ]
    };

    // Ground shadow
    if shadow_strength > 0.01 {
        fill_ellipse(
            img,
            cx + rx * 0.12,
            cy + ry * 1.15,
            rx * 0.92,
            ry * 0.25,
            [65, 65, 78],
            shadow_strength * alpha,
        );
    }

    // Glowing halo around marked Fiona
    if is_marked {
        fill_ellipse(
            img,
            cx,
            cy,
            rx * 1.45,
            ry * 1.55,
            [250, 248, 210],
            0.35 * alpha,
        );
    }

    // Dark silhouette outline (strong edge signature)
    fill_ellipse(img, cx, cy - ry * 0.22, rx * 1.08, ry * 0.88, [72, 42, 58], alpha);
    // Cap fill
    fill_ellipse(
        img,
        cx,
        cy - ry * 0.22,
        rx * 0.96,
        ry * 0.76,
        apply_tint([232, 138, 198]),
        alpha,
    );
    // White polka dots on cap
    fill_ellipse(img, cx - rx * 0.42, cy - ry * 0.35, rx * 0.22, ry * 0.20, [252, 248, 252], alpha);
    fill_ellipse(img, cx + rx * 0.38, cy - ry * 0.30, rx * 0.24, ry * 0.22, [252, 248, 252], alpha);
    fill_ellipse(img, cx, cy - ry * 0.62, rx * 0.18, ry * 0.16, [252, 248, 252], alpha);

    // Golden crown on top
    fill_ellipse(
        img,
        cx + rx * 0.22,
        cy - ry * 1.02,
        rx * 0.30,
        ry * 0.26,
        apply_tint([242, 196, 52]),
        alpha,
    );

    // Cream face/body below cap
    fill_ellipse(img, cx, cy + ry * 0.56, rx * 0.76, ry * 0.56, [85, 62, 48], alpha);
    fill_ellipse(
        img,
        cx,
        cy + ry * 0.56,
        rx * 0.68,
        ry * 0.48,
        apply_tint([250, 232, 198]),
        alpha,
    );

    // Eyes: painted bright blue if marked, closed tan lids otherwise
    if is_marked {
        fill_ellipse(img, cx - rx * 0.26, cy + ry * 0.54, rx * 0.14, ry * 0.16, [55, 145, 242], alpha);
        fill_ellipse(img, cx + rx * 0.24, cy + ry * 0.54, rx * 0.14, ry * 0.16, [55, 145, 242], alpha);
    } else {
        fill_ellipse(img, cx - rx * 0.26, cy + ry * 0.50, rx * 0.13, ry * 0.06, [185, 152, 110], alpha);
        fill_ellipse(img, cx + rx * 0.24, cy + ry * 0.50, rx * 0.13, ry * 0.06, [185, 152, 110], alpha);
    }
}

/// Draw a rotatable orange-red downward pointer arrow above `(cx, cy)`.
fn draw_rotating_arrow(img: &mut RgbaImage, cx: f32, cy: f32, size: f32, angle_deg: f32) {
    let rad = angle_deg.to_radians();
    let (sin_a, cos_a) = rad.sin_cos();
    let half = size.ceil() as i32;
    for dy in -half..=half {
        for dx in -half..=half {
            // Inverse-rotate into canonical arrow frame
            let lx = (dx as f32 * cos_a + dy as f32 * sin_a) / size;
            let ly = (-dx as f32 * sin_a + dy as f32 * cos_a) / size;
            let in_shaft = lx.abs() <= 0.26 && (-0.85..=0.05).contains(&ly);
            let in_head = (0.05..=0.90).contains(&ly) && lx.abs() <= (0.90 - ly) * 0.85;
            if in_shaft || in_head {
                blend_px(img, cx.round() as i32 + dx, cy.round() as i32 + dy, [238, 72, 24], 1.0);
            }
        }
    }
}

/// Render the static popup backdrop (frame, stage, curtains, floor, 4 wells, 4 buttons) once per round.
fn render_popup_backdrop(cfg: &SceneConfig, filled_wells: u8) -> RgbaImage {
    let mut img = RgbaImage::from_pixel(cfg.frame_w, cfg.frame_h, Rgba([48, 54, 68, 255]));
    let (px, py, pw, ph) = (
        cfg.popup_x as i32,
        cfg.popup_y as i32,
        cfg.popup_w as i32,
        cfg.popup_h as i32,
    );
    let pwf = cfg.popup_w as f32;
    let phf = cfg.popup_h as f32;

    // Outer silver frame & inner body
    fill_rect(&mut img, px, py, pw, ph, [196, 200, 210]);
    fill_rect(&mut img, px + 4, py + 4, pw - 8, ph - 8, [72, 74, 82]);

    // Blue top header bar
    fill_rect(
        &mut img,
        px + (pwf * 0.02) as i32,
        py + (phf * 0.02) as i32,
        (pwf * 0.96) as i32,
        (phf * 0.10) as i32,
        [12, 68, 108],
    );

    // Dark stage backdrop & red side curtains
    fill_rect(
        &mut img,
        px + (pwf * 0.03) as i32,
        py + (phf * 0.14) as i32,
        (pwf * 0.94) as i32,
        (phf * 0.27) as i32,
        [62, 54, 52],
    );
    // Side red curtains (distractor red pixels that must NOT fool arrow detection)
    fill_rect(
        &mut img,
        px + (pwf * 0.025) as i32,
        py + (phf * 0.14) as i32,
        (pwf * 0.055) as i32,
        (phf * 0.34) as i32,
        [142, 18, 22],
    );
    fill_rect(
        &mut img,
        px + (pwf * 0.92) as i32,
        py + (phf * 0.14) as i32,
        (pwf * 0.055) as i32,
        (phf * 0.34) as i32,
        [142, 18, 22],
    );

    // Bright stage floor
    fill_rect(
        &mut img,
        px + (pwf * 0.03) as i32,
        py + (phf * 0.40) as i32,
        (pwf * 0.94) as i32,
        (phf * 0.39) as i32,
        [244, 245, 248],
    );

    // Top 4 dark wells panel
    let panel_x = px + (pwf * 0.392) as i32;
    let panel_y = py + (phf * 0.155) as i32;
    let panel_w = (pwf * 0.216) as i32;
    let panel_h = (phf * 0.115) as i32;
    fill_rect(&mut img, panel_x, panel_y, panel_w, panel_h, [102, 102, 108]);

    let well_w = (pwf * 0.041) as i32;
    let well_h = (phf * 0.072) as i32;
    let well_gap = (pwf * 0.010) as i32;
    let wells_x0 = px + (pwf * 0.404) as i32;
    let wells_y0 = py + (phf * 0.168) as i32;
    for i in 0..4 {
        let wx = wells_x0 + i * (well_w + well_gap);
        fill_rect(&mut img, wx, wells_y0, well_w, well_h, [24, 24, 28]);
        if (i as u8) < filled_wells {
            fill_rect(
                &mut img,
                wx + well_w / 3,
                wells_y0 + well_h / 4,
                (well_w / 3).max(2),
                (well_h / 2).max(2),
                [235, 198, 42],
            );
        }
    }

    // Bottom 4 digit buttons (1..=4)
    let btn_y = py + (phf * 0.82) as i32;
    let btn_h = (phf * 0.145) as i32;
    let btn_w = (pwf * 0.22) as i32;
    for &nx in &vision::SLOT_NORM_XS {
        let bx = px + (pwf * nx) as i32 - btn_w / 2;
        fill_rect(&mut img, bx, btn_y, btn_w, btn_h, [146, 148, 152]);
        fill_rect(&mut img, bx + 2, btn_y + 2, btn_w - 4, btn_h - 4, [164, 166, 170]);
    }
    img
}

/// Render one full synthetic frame of the Fiona mushroom popup on top of a cached backdrop.
fn render_popup_frame_on(
    backdrop: &RgbaImage,
    cfg: &SceneConfig,
    positions_norm: &[(f32, f32); 4],
    prev_positions_norm: Option<&[(f32, f32); 4]>,
    reveal_slot: Option<u8>,
    rng: &mut Rng,
) -> RgbaImage {
    let mut img = backdrop.clone();
    let px = cfg.popup_x as i32;
    let py = cfg.popup_y as i32;
    let pwf = cfg.popup_w as f32;
    let phf = cfg.popup_h as f32;

    // Optional motion-blur ghost trail behind fast-moving mushrooms
    if cfg.motion_blur_ghost {
        if let Some(prev) = prev_positions_norm {
            for i in 0..4 {
                let dx = positions_norm[i].0 - prev[i].0;
                let dy = positions_norm[i].1 - prev[i].1;
                if dx.hypot(dy) > 0.025 {
                    let gx = px as f32 + (positions_norm[i].0 - dx * 0.45) * pwf;
                    let gy = py as f32 + (positions_norm[i].1 - dy * 0.45) * phf;
                    draw_mushroom(
                        &mut img,
                        gx,
                        gy,
                        pwf,
                        phf,
                        false,
                        0.0,
                        cfg.color_tint,
                        0.30,
                    );
                }
            }
        }
    }

    // Draw 4 mushrooms sorted by y so lower mushrooms paint in front of upper ones (realistic occlusion!)
    let mut draw_order = [0usize, 1, 2, 3];
    draw_order.sort_by(|&a, &b| positions_norm[a].1.total_cmp(&positions_norm[b].1));
    for idx in draw_order {
        let mx = px as f32 + positions_norm[idx].0 * pwf;
        let my = py as f32 + positions_norm[idx].1 * phf;
        let is_marked = reveal_slot == Some((idx + 1) as u8);
        // Simulate realistic left/right stage lighting color shift like the real video
        let local_tint = if positions_norm[idx].0 < 0.5 {
            cfg.color_tint
        } else {
            [1.0, 1.0, 1.0]
        };
        draw_mushroom(
            &mut img,
            mx,
            my,
            pwf,
            phf,
            is_marked,
            cfg.shadow_strength,
            local_tint,
            1.0,
        );
    }

    // Rotating / tilted arrow above the initial marked mushroom during reveal phase
    if let Some(slot) = reveal_slot {
        if !cfg.eyes_only {
            let idx = (slot - 1) as usize;
            let ax = px as f32 + positions_norm[idx].0 * pwf;
            let ay = py as f32 + (positions_norm[idx].1 - 0.19) * phf;
            draw_rotating_arrow(&mut img, ax, ay, phf * 0.075, cfg.arrow_angle_deg);
        }
    }

    // Optional additive sensor / compression noise
    if cfg.noise_level > 0 {
        let n = cfg.noise_level as i16;
        for p in img.pixels_mut() {
            let jitter = (rng.next_u32() % (n as u32 * 2 + 1)) as i16 - n;
            p[0] = (i16::from(p[0]) + jitter).clamp(0, 255) as u8;
            p[1] = (i16::from(p[1]) + jitter).clamp(0, 255) as u8;
            p[2] = (i16::from(p[2]) + jitter).clamp(0, 255) as u8;
        }
    }
    img
}

/// Render the post-completion confirmation dialog containing the centered green "確認" button.
fn render_confirm_dialog(cfg: &SceneConfig, rng: &mut Rng) -> (RgbaImage, (u32, u32)) {
    let mut img = RgbaImage::from_pixel(cfg.frame_w, cfg.frame_h, Rgba([52, 58, 72, 255]));
    let cx = cfg.popup_x + cfg.popup_w / 2;
    let cy = cfg.popup_y + cfg.popup_h / 2;
    let dw = (cfg.popup_w as f32 * 0.62) as i32;
    let dh = (cfg.popup_h as f32 * 0.42) as i32;
    fill_rect(&mut img, cx as i32 - dw / 2, cy as i32 - dh / 2, dw, dh, [238, 240, 244]);
    fill_rect(&mut img, cx as i32 - dw / 2 + 4, cy as i32 - dh / 2 + 4, dw - 8, dh / 4, [24, 96, 152]);

    let bw = (cfg.popup_w as f32 * 0.17) as i32;
    let bh = (cfg.popup_h as f32 * 0.09) as i32;
    let bx = cx as i32 - bw / 2;
    let by = cy as i32 + (dh as f32 * 0.14) as i32;
    fill_rect(&mut img, bx, by, bw, bh, [112, 188, 42]);
    fill_rect(&mut img, bx + bw / 4, by + bh / 3, bw / 2, bh / 3, [245, 250, 240]);

    if cfg.noise_level > 0 {
        let n = cfg.noise_level as i16;
        for p in img.pixels_mut() {
            let jitter = (rng.next_u32() % (n as u32 * 2 + 1)) as i16 - n;
            p[0] = (i16::from(p[0]) + jitter).clamp(0, 255) as u8;
            p[1] = (i16::from(p[1]) + jitter).clamp(0, 255) as u8;
            p[2] = (i16::from(p[2]) + jitter).clamp(0, 255) as u8;
        }
    }
    let btn_center = ((bx + bw / 2) as u32, (by + bh / 2) as u32);
    (img, btn_center)
}

/// Run one complete 4-round animated video simulation through `MushroomEngine` and verify:
/// - Exact initial target lock
/// - Exact 4-round answer sequence matching ground truth
/// - Every digit click lands inside the correct bottom button rectangle
/// - Final confirm click lands inside the green "確認" button
/// Returns `(total_frames_processed, total_proc_ms)`.
fn simulate_full_video_scenario(cfg: &SceneConfig) -> Result<(u32, f64), String> {
    let mut rng = Rng::new(cfg.seed);
    let mut engine = MushroomEngine::new();
    let mut total_frames = 0u32;
    let mut total_proc_ms = 0.0f64;

    let rest_xs = tracker::canonical_slot_xs();
    let rest_y = 0.52f32;
    let rest_pos = |slot_idx: usize| (rest_xs[slot_idx], rest_y);

    // 1. Pre-popup idle frames (must not false-trigger)
    let blank = RgbaImage::from_pixel(cfg.frame_w, cfg.frame_h, Rgba([44, 50, 62, 255]));
    for _ in 0..3 {
        let t0 = Instant::now();
        let act = engine.step(&blank, cfg.dt_ms);
        total_proc_ms += t0.elapsed().as_secs_f64() * 1000.0;
        total_frames += 1;
        if act != EngineAction::None {
            return Err(format!("False trigger before popup: {act:?}"));
        }
    }

    // 2. Reveal phase: popup opens with marked target at `cfg.initial_slot`
    let reveal_backdrop = render_popup_backdrop(cfg, 0);
    let init_positions: [(f32, f32); 4] = std::array::from_fn(rest_pos);
    for f in 0..6 {
        let mut local_cfg = *cfg;
        // Rotate arrow smoothly frame-by-frame if angle != 0
        local_cfg.arrow_angle_deg += f as f32 * 8.0;
        let frame = render_popup_frame_on(&reveal_backdrop, &local_cfg, &init_positions, None, Some(cfg.initial_slot), &mut rng);
        let t0 = Instant::now();
        let act = engine.step(&frame, cfg.dt_ms);
        total_proc_ms += t0.elapsed().as_secs_f64() * 1000.0;
        total_frames += 1;
        if act != EngineAction::None {
            return Err(format!("Premature click during reveal: {act:?}"));
        }
    }
    if engine.phase() != Phase::TrackingShuffle {
        return Err(format!(
            "Failed to lock initial target (slot={}): phase={:?}",
            cfg.initial_slot,
            engine.phase()
        ));
    }
    if engine.target_slot() != Some(cfg.initial_slot) {
        return Err(format!(
            "Wrong initial slot locked: got {:?}, expected {}",
            engine.target_slot(),
            cfg.initial_slot
        ));
    }

    // 3. Four animated shuffle rounds!
    // Track ground-truth slot occupancy: `occ[slot_idx] = mushroom_id`, with `target_mush` initially at `initial_slot - 1`.
    let mut current_target_slot_idx = (cfg.initial_slot - 1) as usize;
    let mut expected_answers = Vec::with_capacity(4);
    let mut recorded_clicks = Vec::with_capacity(4);

    for round in 0..4u8 {
        let round_backdrop = if round == 0 {
            reveal_backdrop.clone()
        } else {
            render_popup_backdrop(cfg, round)
        };
        // Build random shuffle sequence for this round
        let mut occ = [0usize, 1, 2, 3]; // occ[slot] = entity_id
        let target_entity = occ[current_target_slot_idx];
        let mut pos: [(f32, f32); 4] = std::array::from_fn(rest_pos);
        let mut prev_pos: Option<[(f32, f32); 4]> = None;

        let mut feed_frame = |frame: &RgbaImage, engine: &mut MushroomEngine| -> Result<bool, String> {
            let t0 = Instant::now();
            let act = engine.step(frame, cfg.dt_ms);
            total_proc_ms += t0.elapsed().as_secs_f64() * 1000.0;
            total_frames += 1;
            if let EngineAction::ClickDigit {
                round: r,
                slot,
                roi_x,
                roi_y,
            } = act
            {
            // State must NOT prematurely advance before click result & well verification.
            if engine.answers().len() != round as usize {
                return Err(format!(
                    "Round {} prematurely pushed answer before click verification",
                    round + 1
                ));
            }
            engine.report_click_result(true);
                recorded_clicks.push((r, slot, roi_x, roi_y));
                return Ok(true);
            } else if act != EngineAction::None {
                return Err(format!("Unexpected action during round {}: {act:?}", round + 1));
            }
            Ok(false)
        };

        for swap_i in 0..cfg.swaps_per_round {
            // Choose pattern: single pair, simultaneous dual pairs, or 3-cycle!
            let pattern = match (cfg.seed as usize + round as usize * 7 + swap_i * 3) % 5 {
                0 | 1 => {
                    let a = rng.range_usize(0, 4);
                    let mut b = rng.range_usize(0, 4);
                    while b == a {
                        b = rng.range_usize(0, 4);
                    }
                    SwapPattern::SinglePair(a, b)
                }
                2 | 3 => {
                    // Simultaneous dual swap (all 4 mushrooms moving at once!)
                    match rng.range_usize(0, 3) {
                        0 => SwapPattern::DualPairs((0, 1), (2, 3)),
                        1 => SwapPattern::DualPairs((0, 2), (1, 3)),
                        _ => SwapPattern::DualPairs((0, 3), (1, 2)),
                    }
                }
                _ => {
                    // 3-way cyclic rotation!
                    let skip = rng.range_usize(0, 4);
                    let mut trio = [0usize; 3];
                    let mut k = 0;
                    for s in 0..4 {
                        if s != skip {
                            trio[k] = s;
                            k += 1;
                        }
                    }
                    if rng.next_u32() % 2 == 0 {
                        SwapPattern::ThreeCycle(trio[0], trio[1], trio[2])
                    } else {
                        SwapPattern::ThreeCycle(trio[2], trio[1], trio[0])
                    }
                }
            };

            // Mapping: for each entity currently at `from_slot`, where does it move?
            let mut dst_slot_of_src = [0usize, 1, 2, 3];
            let mut arc_sign = [0.0f32; 4];
            match pattern {
                SwapPattern::SinglePair(a, b) => {
                    dst_slot_of_src[a] = b;
                    dst_slot_of_src[b] = a;
                    arc_sign[a] = -1.0;
                    arc_sign[b] = 1.0;
                }
                SwapPattern::DualPairs((a, b), (c, d)) => {
                    dst_slot_of_src[a] = b;
                    dst_slot_of_src[b] = a;
                    dst_slot_of_src[c] = d;
                    dst_slot_of_src[d] = c;
                    arc_sign[a] = -1.0;
                    arc_sign[b] = 1.0;
                    arc_sign[c] = -0.85;
                    arc_sign[d] = 0.85;
                }
                SwapPattern::ThreeCycle(a, b, c) => {
                    dst_slot_of_src[a] = b;
                    dst_slot_of_src[b] = c;
                    dst_slot_of_src[c] = a;
                    arc_sign[a] = -1.0;
                    arc_sign[b] = -0.5;
                    arc_sign[c] = 1.0;
                }
            }

            let steps = (cfg.swap_duration_ms / cfg.dt_ms).max(5);
            let start_pos = pos;
            for st in 1..=steps {
                let u = st as f32 / steps as f32;
                // Smooth ease-in-out cubic trajectory with distinct upper/lower vertical arcs
                let ease = u * u * (3.0 - 2.0 * u);
                let arc = (u * std::f32::consts::PI).sin() * cfg.arc_height_frac;
                let mut next_pos = start_pos;
                for src_s in 0..4 {
                    let ent = occ[src_s];
                    let dst_s = dst_slot_of_src[src_s];
                    let x0 = rest_xs[src_s];
                    let x1 = rest_xs[dst_s];
                    next_pos[ent] = (x0 + (x1 - x0) * ease, rest_y + arc_sign[src_s] * arc);
                }
                let frame = render_popup_frame_on(&round_backdrop, cfg, &next_pos, prev_pos.as_ref(), None, &mut rng);
                feed_frame(&frame, &mut engine)?;
                prev_pos = Some(next_pos);
                pos = next_pos;
            }

            // Commit slot permutation
            let old_occ = occ;
            for src_s in 0..4 {
                occ[dst_slot_of_src[src_s]] = old_occ[src_s];
            }
            // Snap exact resting positions for 1 brief frame between consecutive swaps
            for (s, &ent) in occ.iter().enumerate() {
                pos[ent] = rest_pos(s);
            }
        }

        // Ground-truth final slot for this round
        current_target_slot_idx = occ.iter().position(|&e| e == target_entity).unwrap();
        let expected_slot = (current_target_slot_idx + 1) as u8;
        expected_answers.push(expected_slot);

        // Feed resting frames until the tracker settles and emits ClickDigit
        let settle_frames = (360 / cfg.dt_ms).max(10);
        for _ in 0..settle_frames {
            let frame = render_popup_frame_on(&round_backdrop, cfg, &pos, None, None, &mut rng);
            if feed_frame(&frame, &mut engine)? {
                break;
            }
        }
        drop(feed_frame);

        if recorded_clicks.len() != (round as usize + 1) {
            return Err(format!(
                "Round {} did not emit ClickDigit (recorded={:?})",
                round + 1,
                recorded_clicks
            ));
        }
        let (r, got_slot, click_x, click_y) = recorded_clicks[round as usize];
        if r != round + 1 || got_slot != expected_slot {
            return Err(format!(
                "Round {} mismatch: got slot {}, expected {} (seed={})",
                round + 1,
                got_slot,
                expected_slot,
                cfg.seed
            ));
        }
        // Verify click coordinate falls right inside the expected bottom button!
        let expected_bx = cfg.popup_x as f32 + cfg.popup_w as f32 * vision::SLOT_NORM_XS[expected_slot as usize - 1];
        let expected_by = cfg.popup_y as f32 + cfg.popup_h as f32 * vision::BUTTON_NORM_Y;
        if (click_x as f32 - expected_bx).abs() > cfg.popup_w as f32 * 0.08
            || (click_y as f32 - expected_by).abs() > cfg.popup_h as f32 * 0.08
        {
            return Err(format!(
                "Round {} button click ({click_x},{click_y}) missed expected ({expected_bx:.1},{expected_by:.1})",
                round + 1
            ));
        }

        // Simulate the game accepting the click: top score well count increments to `round + 1`.
        let accepted_backdrop = render_popup_backdrop(cfg, round + 1);
        for _ in 0..2 {
            let frame = render_popup_frame_on(&accepted_backdrop, cfg, &pos, None, None, &mut rng);
            let t0 = Instant::now();
            let act = engine.step(&frame, cfg.dt_ms);
            total_proc_ms += t0.elapsed().as_secs_f64() * 1000.0;
            total_frames += 1;
            if act != EngineAction::None {
                return Err(format!("Unexpected action during post-click well verify: {act:?}"));
            }
        }
        if engine.answers().len() != (round as usize + 1) {
            return Err(format!(
                "Round {} did not commit answer after score well updated",
                round + 1
            ));
        }
    }

    // 4. Verify final confirmation dialog detection & click!
    if engine.phase() != Phase::WaitingConfirm {
        return Err(format!("Expected WaitingConfirm after 4 rounds, got {:?}", engine.phase()));
    }
    let (confirm_img, (gt_cx, gt_cy)) = render_confirm_dialog(cfg, &mut rng);
    let mut confirm_clicked = None;
    for _ in 0..4 {
        let t0 = Instant::now();
        let act = engine.step(&confirm_img, cfg.dt_ms);
        total_proc_ms += t0.elapsed().as_secs_f64() * 1000.0;
        total_frames += 1;
        if let EngineAction::ClickConfirm { roi_x, roi_y } = act {
            confirm_clicked = Some((roi_x, roi_y));
            break;
        }
    }
    let Some((cx, cy)) = confirm_clicked else {
        return Err("Failed to detect and click final confirm button".into());
    };
    if (cx as i32 - gt_cx as i32).abs() > (cfg.popup_w as i32 / 10).max(16)
        || (cy as i32 - gt_cy as i32).abs() > (cfg.popup_h as i32 / 12).max(12)
    {
        return Err(format!(
            "Confirm click ({cx},{cy}) missed expected ({gt_cx},{gt_cy})"
        ));
    }
    // Must NOT mark completed_runs before confirm click is dispatched and dialog actually disappears!
    if engine.completed_runs() != 0 {
        return Err("completed_runs incremented before confirm dialog dismissed".into());
    }
    engine.report_click_result(true);
    // Dialog disappears for 2 consecutive frames -> now closed loop completes!
    for _ in 0..2 {
        let t0 = Instant::now();
        let _ = engine.step(&blank, cfg.dt_ms);
        total_proc_ms += t0.elapsed().as_secs_f64() * 1000.0;
        total_frames += 1;
    }
    if engine.completed_runs() != 1 || engine.phase() != Phase::WaitingPopup {
        return Err(format!(
            "Engine did not cleanly finish & reset: runs={}, phase={:?}",
            engine.completed_runs(),
            engine.phase()
        ));
    }

    Ok((total_frames, total_proc_ms))
}

#[test]
fn real_fixtures_locate_popup_and_detect_initial_target() {
    // Reference image: marked mushroom is in slot 2
    let ref_img = fixture(include_bytes!("../../tests/fixtures/mushroom-reference-arrow.png"));
    let ref_rect = locate_popup(&ref_img).expect("reference popup should be detected");
    let ref_det = detect_initial_target(&ref_img, ref_rect)
        .expect("reference marked slot should be detected");
    assert_eq!(ref_det.slot, 2, "reference image arrow points to slot 2");
    let ref_aspect = ref_rect.w as f32 / ref_rect.h as f32;
    assert!(
        (1.15..=1.80).contains(&ref_aspect),
        "reference popup aspect out of range: {ref_rect:?} (aspect={ref_aspect:.3})"
    );

    // Video frames containing the blue V-shaped arrow above slot 4 must locate a geometrically
    // plausible popup AND detect slot 4 via the dedicated blue arrow detector.
    for (name, bytes, expect_slot) in [
        ("video-arrow", include_bytes!("../../tests/fixtures/mushroom-video-arrow.png").as_slice(), Some(4)),
        ("video-6700", include_bytes!("../../tests/fixtures/mushroom-video-6700.png").as_slice(), None),
        ("video-6725", include_bytes!("../../tests/fixtures/mushroom-video-6725.png").as_slice(), Some(4)),
        ("video-6750", include_bytes!("../../tests/fixtures/mushroom-video-6750.png").as_slice(), Some(4)),
        ("video-6775", include_bytes!("../../tests/fixtures/mushroom-video-6775.png").as_slice(), Some(4)),
        ("video-6800", include_bytes!("../../tests/fixtures/mushroom-video-6800.png").as_slice(), Some(4)),
        ("video-6900", include_bytes!("../../tests/fixtures/mushroom-video-6900.png").as_slice(), Some(4)),
    ] {
        let img = fixture(bytes);
        let rect = locate_popup(&img)
            .unwrap_or_else(|| panic!("{name}: video popup frame should be detected"));
        let aspect = rect.w as f32 / rect.h as f32;
        assert!(
            (1.25..=1.70).contains(&aspect),
            "{name}: popup aspect out of range: {rect:?} (aspect={aspect:.3})"
        );
        if let Some(slot) = expect_slot {
            let det = detect_initial_target(&img, rect)
                .unwrap_or_else(|| panic!("{name}: expected slot {slot} detection"));
            assert_eq!(
                det.slot, slot,
                "{name}: expected slot {slot}, got {det:?} (rect={rect:?})"
            );
            assert_eq!(det.cue, "blue_arrow", "{name}: expected blue_arrow cue, got {det:?}");
        }
    }
}

#[test]
fn rejects_blank_random_noise_and_uniform_dark_blocks() {
    let blank = RgbaImage::from_pixel(800, 500, Rgba([82, 91, 103, 255]));
    assert!(locate_popup(&blank).is_none());
    assert!(detect_confirm_button(&blank).is_none());

    let mut noise = RgbaImage::new(800, 500);
    let mut rng = Rng::new(0x2f9e_54a1);
    for px in noise.pixels_mut() {
        let v = rng.next_u32();
        *px = Rgba([(v >> 16) as u8, (v >> 8) as u8, v as u8, 255]);
    }
    assert!(locate_popup(&noise).is_none());
    assert!(detect_confirm_button(&noise).is_none());

    // Solid dark banner in the upper-middle should NOT be mistaken for 4 separated dark wells
    let mut dark_bar = RgbaImage::from_pixel(800, 500, Rgba([160, 165, 170, 255]));
    fill_rect(&mut dark_bar, 260, 80, 280, 60, [20, 20, 24]);
    assert!(locate_popup(&dark_bar).is_none());
}

fn base_scene_cfg(seed: u32) -> SceneConfig {
    SceneConfig {
        seed,
        frame_w: 800,
        frame_h: 540,
        popup_x: 70,
        popup_y: 42,
        popup_w: 660,
        popup_h: 450,
        initial_slot: 2,
        arrow_angle_deg: 0.0,
        eyes_only: false,
        shadow_strength: 0.15,
        color_tint: [1.0, 1.0, 1.0],
        noise_level: 4,
        dt_ms: 25,
        swap_duration_ms: 300,
        swaps_per_round: 2,
        arc_height_frac: 0.09,
        motion_blur_ghost: false,
    }
}

/// Helper that drives `engine` through initial lock + 1 swap until the first `ClickDigit` is emitted.
fn drive_to_first_digit_click(
    cfg: &SceneConfig,
    rng: &mut Rng,
) -> (MushroomEngine, RgbaImage, [(f32, f32); 4], EngineAction) {
    let mut engine = MushroomEngine::new();
    let rest_xs = tracker::canonical_slot_xs();
    let rest_y = 0.52f32;
    let rest_pos = |slot_idx: usize| (rest_xs[slot_idx], rest_y);
    let init_pos: [(f32, f32); 4] = std::array::from_fn(rest_pos);
    let backdrop0 = render_popup_backdrop(cfg, 0);
    for _ in 0..6 {
        let frame = render_popup_frame_on(&backdrop0, cfg, &init_pos, None, Some(cfg.initial_slot), rng);
        engine.step(&frame, cfg.dt_ms);
    }
    assert_eq!(engine.phase(), Phase::TrackingShuffle);

    // Swap slot 1 (idx 1) with slot 2 (idx 2)
    let mut pos = init_pos;
    let steps = 12u32;
    for st in 1..=steps {
        let u = st as f32 / steps as f32;
        let ease = u * u * (3.0 - 2.0 * u);
        let arc = (u * std::f32::consts::PI).sin() * cfg.arc_height_frac;
        let mut next = init_pos;
        next[1] = (rest_xs[1] + (rest_xs[2] - rest_xs[1]) * ease, rest_y - arc);
        next[2] = (rest_xs[2] + (rest_xs[1] - rest_xs[2]) * ease, rest_y + arc);
        let frame = render_popup_frame_on(&backdrop0, cfg, &next, Some(&pos), None, rng);
        assert_eq!(engine.step(&frame, cfg.dt_ms), EngineAction::None);
        pos = next;
    }
    pos[1] = rest_pos(2);
    pos[2] = rest_pos(1);
    for _ in 0..20 {
        let frame = render_popup_frame_on(&backdrop0, cfg, &pos, None, None, rng);
        let act = engine.step(&frame, cfg.dt_ms);
        if act != EngineAction::None {
            return (engine, backdrop0, pos, act);
        }
    }
    panic!("Expected ClickDigit after settle");
}

#[test]
fn digit_click_failure_retries_and_never_advances_unverified() {
    let cfg = base_scene_cfg(0xA11CE_001);
    let mut rng = Rng::new(cfg.seed);
    let (mut engine, backdrop0, pos, first_act) = drive_to_first_digit_click(&cfg, &mut rng);
    assert!(matches!(first_act, EngineAction::ClickDigit { round: 1, slot: 3, .. }));
    assert!(engine.answers().is_empty(), "must not record answer before click succeeds");

    // 1st failure -> retry after backoff
    engine.report_click_result(false);
    assert!(engine.answers().is_empty());
    let mut retry_act = EngineAction::None;
    for _ in 0..8 {
        let frame = render_popup_frame_on(&backdrop0, &cfg, &pos, None, None, &mut rng);
        let act = engine.step(&frame, cfg.dt_ms);
        if act != EngineAction::None {
            retry_act = act;
            break;
        }
    }
    assert!(matches!(retry_act, EngineAction::ClickDigit { round: 1, slot: 3, .. }));

    // 2nd attempt succeeds, game updates score well -> now answer commits!
    engine.report_click_result(true);
    assert!(engine.answers().is_empty(), "must wait for well update before committing");
    let backdrop1 = render_popup_backdrop(&cfg, 1);
    let frame1 = render_popup_frame_on(&backdrop1, &cfg, &pos, None, None, &mut rng);
    assert_eq!(engine.step(&frame1, cfg.dt_ms), EngineAction::None);
    assert_eq!(engine.answers(), &[3]);

    // A dispatch error can race with an accepted game click, so verify the well before retrying.
    let mut rng3 = Rng::new(cfg.seed + 10);
    let (mut engine3, _, pos3, _) = drive_to_first_digit_click(&cfg, &mut rng3);
    engine3.report_click_result(false);
    let accepted_backdrop = render_popup_backdrop(&cfg, 1);
    let accepted_frame =
        render_popup_frame_on(&accepted_backdrop, &cfg, &pos3, None, None, &mut rng3);
    assert_eq!(engine3.step(&accepted_frame, cfg.dt_ms), EngineAction::None);
    assert_eq!(engine3.answers(), &[3]);

    // After three failed dispatches, preserve a final visual-verification window before reset.
    let mut rng2 = Rng::new(cfg.seed + 9);
    let (mut engine2, backdrop0b, pos2, _) = drive_to_first_digit_click(&cfg, &mut rng2);
    for attempt in 1..=3 {
        engine2.report_click_result(false);
        if attempt < 3 {
            let mut saw_retry = false;
            for _ in 0..8 {
                let f = render_popup_frame_on(&backdrop0b, &cfg, &pos2, None, None, &mut rng2);
                if matches!(engine2.step(&f, cfg.dt_ms), EngineAction::ClickDigit { .. }) {
                    saw_retry = true;
                    break;
                }
            }
            assert!(saw_retry, "expected retry after attempt {attempt}");
        }
    }
    assert_eq!(engine2.phase(), Phase::TrackingShuffle);
    for _ in 0..4 {
        let f = render_popup_frame_on(&backdrop0b, &cfg, &pos2, None, None, &mut rng2);
        engine2.step(&f, 120);
    }
    assert_eq!(engine2.phase(), Phase::WaitingPopup);
    assert!(engine2.answers().is_empty());
}

#[test]
fn digit_click_timeout_when_wells_unchanged_retries_until_accepted() {
    let cfg = base_scene_cfg(0xA11CE_002);
    let mut rng = Rng::new(cfg.seed);
    let (mut engine, backdrop0, pos, first_act) = drive_to_first_digit_click(&cfg, &mut rng);
    assert!(matches!(first_act, EngineAction::ClickDigit { round: 1, slot: 3, .. }));
    engine.report_click_result(true);

    // Game ignores click: score wells stay at 0 beyond DIGIT_VERIFY_TIMEOUT_MS -> must retry!
    let mut retried = false;
    for _ in 0..25 {
        let f = render_popup_frame_on(&backdrop0, &cfg, &pos, None, None, &mut rng);
        if matches!(engine.step(&f, cfg.dt_ms), EngineAction::ClickDigit { round: 1, slot: 3, .. }) {
            retried = true;
            break;
        }
    }
    assert!(retried, "expected ClickDigit retry when score wells did not increment");
    assert!(engine.answers().is_empty());

    // Retry succeeds and game updates well to 1 -> commits round 1.
    engine.report_click_result(true);
    let backdrop1 = render_popup_backdrop(&cfg, 1);
    let f1 = render_popup_frame_on(&backdrop1, &cfg, &pos, None, None, &mut rng);
    assert_eq!(engine.step(&f1, cfg.dt_ms), EngineAction::None);
    assert_eq!(engine.answers(), &[3]);
}

#[test]
fn confirm_click_requires_dialog_dismissal_and_retries_on_failure() {
    let cfg = base_scene_cfg(0xA11CE_003);
    let mut rng = Rng::new(cfg.seed);
    let mut engine = MushroomEngine::new();
    engine.phase = Phase::WaitingConfirm;

    let (confirm_img, _) = render_confirm_dialog(&cfg, &mut rng);
    let blank = RgbaImage::from_pixel(cfg.frame_w, cfg.frame_h, Rgba([40, 44, 52, 255]));

    // 2 frames detect confirm button -> emits ClickConfirm, completed_runs still 0
    assert_eq!(engine.step(&confirm_img, cfg.dt_ms), EngineAction::None);
    assert!(matches!(engine.step(&confirm_img, cfg.dt_ms), EngineAction::ClickConfirm { .. }));
    assert_eq!(engine.completed_runs(), 0);

    // A failed dispatch can still be accepted. Observe dismissal before retrying.
    engine.report_click_result(false);
    assert_eq!(engine.step(&blank, cfg.dt_ms), EngineAction::None);
    assert_eq!(engine.step(&blank, cfg.dt_ms), EngineAction::None);
    assert_eq!(engine.completed_runs(), 1);

    engine.phase = Phase::WaitingConfirm;
    assert_eq!(engine.step(&confirm_img, cfg.dt_ms), EngineAction::None);
    assert!(matches!(engine.step(&confirm_img, cfg.dt_ms), EngineAction::ClickConfirm { .. }));
    engine.report_click_result(false);
    let mut retried = false;
    for _ in 0..8 {
        if matches!(engine.step(&confirm_img, cfg.dt_ms), EngineAction::ClickConfirm { .. }) {
            retried = true;
            break;
        }
    }
    assert!(retried, "expected confirm retry after dispatch failure");
    assert_eq!(engine.completed_runs(), 1);

    // Dispatch succeeds, but dialog stays visible for 3 frames -> completed_runs still 0
    engine.report_click_result(true);
    for _ in 0..3 {
        assert_eq!(engine.step(&confirm_img, cfg.dt_ms), EngineAction::None);
        assert_eq!(engine.completed_runs(), 1);
    }

    // Dialog disappears for 2 consecutive frames -> NOW completed_runs becomes 2 and resets
    assert_eq!(engine.step(&blank, cfg.dt_ms), EngineAction::None);
    assert_eq!(engine.completed_runs(), 1);
    assert_eq!(engine.step(&blank, cfg.dt_ms), EngineAction::None);
    assert_eq!(engine.completed_runs(), 2);
    assert_eq!(engine.phase(), Phase::WaitingPopup);
}

#[test]
fn popup_brief_occlusion_recovers_and_long_disappearance_resets() {
    let cfg = base_scene_cfg(0xA11CE_004);
    let mut rng = Rng::new(cfg.seed);
    let mut engine = MushroomEngine::new();
    let rest_xs = tracker::canonical_slot_xs();
    let init_pos: [(f32, f32); 4] = std::array::from_fn(|s| (rest_xs[s], 0.52));
    let backdrop0 = render_popup_backdrop(&cfg, 0);
    let blank = RgbaImage::from_pixel(cfg.frame_w, cfg.frame_h, Rgba([40, 44, 52, 255]));

    // Enter LockingTarget
    let popup_frame = render_popup_frame_on(&backdrop0, &cfg, &init_pos, None, None, &mut rng);
    engine.step(&popup_frame, cfg.dt_ms);
    engine.step(&popup_frame, cfg.dt_ms);
    assert_eq!(engine.phase(), Phase::LockingTarget);

    // Brief 3-frame occlusion should NOT reset LockingTarget
    for _ in 0..3 {
        engine.step(&blank, cfg.dt_ms);
    }
    assert_eq!(engine.phase(), Phase::LockingTarget);

    // Popup returns -> missing counter clears and target locks cleanly
    for _ in 0..3 {
        let f = render_popup_frame_on(&backdrop0, &cfg, &init_pos, None, Some(cfg.initial_slot), &mut rng);
        engine.step(&f, cfg.dt_ms);
    }
    assert_eq!(engine.phase(), Phase::TrackingShuffle);

    // Prolonged disappearance during TrackingShuffle safely resets to WaitingPopup
    for _ in 0..60 {
        engine.step(&blank, cfg.dt_ms);
    }
    assert_eq!(engine.phase(), Phase::WaitingPopup);
    assert!(!engine.popup_visible());
}

#[test]
fn dpi_and_aspect_ratio_variants_locate_accurately_and_reject_distorted_boxes() {
    // 100%, 125%, 150%, 175% DPI & varied client aspect ratios
    let cases: [(u32, u32, u32, u32, u32, u32); 4] = [
        (960, 540, 180, 45, 600, 409),   // 16:9
        (1280, 800, 260, 120, 760, 518), // 16:10
        (1440, 900, 310, 140, 820, 559), // 150% DPI
        (1024, 768, 162, 144, 700, 477), // 4:3
    ];
    for (idx, (fw, fh, px, py, pw, ph)) in cases.into_iter().enumerate() {
        let mut cfg = base_scene_cfg(0xD100 + idx as u32);
        cfg.frame_w = fw;
        cfg.frame_h = fh;
        cfg.popup_x = px;
        cfg.popup_y = py;
        cfg.popup_w = pw;
        cfg.popup_h = ph;
        let backdrop = render_popup_backdrop(&cfg, 0);
        let rect = locate_popup(&backdrop).unwrap_or_else(|| panic!("case {idx} should locate popup"));
        let aspect = rect.w as f32 / rect.h as f32;
        assert!((1.25..=1.68).contains(&aspect), "case {idx} bad aspect {aspect:.3}: {rect:?}");
        for slot in 1..=4u8 {
            let (bx, by) = rect.button_center(slot);
            let exp_x = px as f32 + pw as f32 * vision::SLOT_NORM_XS[slot as usize - 1];
            let exp_y = py as f32 + ph as f32 * vision::BUTTON_NORM_Y;
            assert!(
                (bx as f32 - exp_x).abs() <= pw as f32 * 0.06
                    && (by as f32 - exp_y).abs() <= ph as f32 * 0.06,
                "case {idx} slot {slot}: got ({bx},{by}), expected ({exp_x:.1},{exp_y:.1})"
            );
        }
    }

    // Tiny/minimized frame must return None cleanly
    let tiny = RgbaImage::from_pixel(64, 48, Rgba([20, 20, 24, 255]));
    assert!(locate_popup(&tiny).is_none());
    assert!(detect_confirm_button(&tiny).is_none());
}

#[test]
fn frame_change_detector_distinguishes_changed_and_unchanged_frames() {
    let a = RgbaImage::from_pixel(320, 240, Rgba([30, 40, 50, 255]));
    let b = a.clone();
    let mut c = a.clone();
    *c.get_pixel_mut(10, 10) = Rgba([255, 200, 100, 255]);
    let mut d = a.clone();
    *d.get_pixel_mut(319, 239) = Rgba([240, 20, 30, 255]);
    let mut detector = FrameChangeDetector::default();
    assert!(detector.update(&a));
    assert!(!detector.update(&b));
    assert!(detector.update(&c));
    assert!(detector.update(&d));
    assert!(detector.update(&a));
}

#[test]
fn late_round_digit_retry_keeps_locked_popup_geometry_even_with_filled_wells() {
    let cfg = base_scene_cfg(0xA11CE_006);
    let mut rng = Rng::new(cfg.seed);
    let (mut engine, _, pos, first_act) = drive_to_first_digit_click(&cfg, &mut rng);
    let (orig_x, orig_y) = match first_act {
        EngineAction::ClickDigit { roi_x, roi_y, .. } => (roi_x, roi_y),
        other => panic!("expected ClickDigit, got {other:?}"),
    };
    let locked_rect = engine.popup_rect.expect("popup_rect should be locked");

    // Simulate round 4 state where 3 top score wells are already lit gold (which can confuse locate_popup).
    let backdrop3 = render_popup_backdrop(&cfg, 3);
    if let Some(p) = &mut engine.pending_digit {
        p.round = 4;
        p.expected_wells = 4;
    }
    engine.round_index = 3;

    // Dispatch failure must retry cleanly using the locked popup geometry without stalling or drifting.
    engine.report_click_result(false);
    let mut retry = None;
    for _ in 0..6 {
        let f = render_popup_frame_on(&backdrop3, &cfg, &pos, None, None, &mut rng);
        if let EngineAction::ClickDigit { roi_x, roi_y, .. } = engine.step(&f, cfg.dt_ms) {
            retry = Some((roi_x, roi_y));
            break;
        }
    }
    assert_eq!(retry, Some((orig_x, orig_y)), "retry must reuse locked button geometry");
    assert_eq!(engine.popup_rect, Some(locked_rect), "popup_rect must not drift on late-round retry");

    // Retry succeeds and 4th well fills -> cleanly transitions to WaitingConfirm.
    engine.report_click_result(true);
    let backdrop4 = render_popup_backdrop(&cfg, 4);
    let f4 = render_popup_frame_on(&backdrop4, &cfg, &pos, None, None, &mut rng);
    assert_eq!(engine.step(&f4, cfg.dt_ms), EngineAction::None);
    assert_eq!(engine.phase(), Phase::WaitingConfirm);
}

#[test]
fn confirm_retry_never_clicks_on_first_frame_after_dialog_disappears() {
    let cfg = base_scene_cfg(0xA11CE_007);
    let mut rng = Rng::new(cfg.seed);
    let mut engine = MushroomEngine::new();
    engine.phase = Phase::WaitingConfirm;

    let (confirm_img, _) = render_confirm_dialog(&cfg, &mut rng);
    let blank = RgbaImage::from_pixel(cfg.frame_w, cfg.frame_h, Rgba([40, 44, 52, 255]));

    assert_eq!(engine.step(&confirm_img, cfg.dt_ms), EngineAction::None);
    assert!(matches!(engine.step(&confirm_img, cfg.dt_ms), EngineAction::ClickConfirm { .. }));

    // Case 1: backoff expires right on the 1st frame where the confirm dialog has disappeared -> MUST NOT blind-click!
    engine.report_click_result(false);
    assert_eq!(engine.step(&blank, 100), EngineAction::None, "must not blind-click on disappearing frame (backoff)");
    assert_eq!(engine.completed_runs(), 0);
    assert_eq!(engine.step(&blank, 25), EngineAction::None);
    assert_eq!(engine.completed_runs(), 1);

    // Case 2: verification timeout expires right on the 1st frame where the dialog disappeared -> MUST NOT blind-click!
    engine.phase = Phase::WaitingConfirm;
    assert_eq!(engine.step(&confirm_img, cfg.dt_ms), EngineAction::None);
    assert!(matches!(engine.step(&confirm_img, cfg.dt_ms), EngineAction::ClickConfirm { .. }));
    engine.report_click_result(true);
    for _ in 0..3 {
        assert_eq!(engine.step(&confirm_img, 120), EngineAction::None);
    }
    assert_eq!(engine.step(&blank, 120), EngineAction::None, "must not blind-click on disappearing frame (timeout)");
    assert_eq!(engine.step(&blank, 25), EngineAction::None);
    assert_eq!(engine.completed_runs(), 2);
}

#[test]
fn popup_detector_rejects_severely_clipped_popup_before_click_geometry_is_used() {
    let mut cfg = base_scene_cfg(0xC11F_0001);
    cfg.popup_x = 240;
    cfg.popup_w = 760;
    cfg.frame_w = 800;
    cfg.frame_h = 540;
    cfg.popup_y = 40;
    cfg.popup_h = 450;
    assert!(locate_popup(&render_popup_backdrop(&cfg, 0)).is_none());
}

#[test]
fn observe_only_mode_and_panel_lifecycle_behave_safely() {
    // 1. Observe-only mode waits passively for manual click without emitting auto-retries.
    let cfg = base_scene_cfg(0xA11CE_005);
    let mut rng = Rng::new(cfg.seed);
    let (mut engine, backdrop0, pos, first_act) = drive_to_first_digit_click(&cfg, &mut rng);
    assert!(matches!(first_act, EngineAction::ClickDigit { round: 1, slot: 3, .. }));
    engine.report_observe_only();

    // Even after > 1 second of unchanged wells, observe-only mode does NOT spam retry clicks or reset.
    for _ in 0..45 {
        let f = render_popup_frame_on(&backdrop0, &cfg, &pos, None, None, &mut rng);
        assert_eq!(engine.step(&f, cfg.dt_ms), EngineAction::None);
    }
    assert_eq!(engine.phase(), Phase::TrackingShuffle);
    assert!(engine.answers().is_empty());

    // Once user manually clicks and the well fills, engine commits answer and advances cleanly.
    let backdrop1 = render_popup_backdrop(&cfg, 1);
    let f1 = render_popup_frame_on(&backdrop1, &cfg, &pos, None, None, &mut rng);
    assert_eq!(engine.step(&f1, cfg.dt_ms), EngineAction::None);
    assert_eq!(engine.answers(), &[3]);

    // 2. Panel without a bound window refuses to start and tolerates repeated stop/shutdown.
    let mut panel = Panel::new(Arc::new(WindowBinding::default()));
    let default_cfg = *panel.config.lock();
    assert!(default_cfg.auto_monitor, "auto_monitor must default to enabled on window bind");
    assert!(!default_cfg.auto_click, "auto_click must default to disabled for safety");
    assert!(!default_cfg.auto_confirm, "auto_confirm must default to disabled for safety");
    assert!(!panel.running());
    panel.toggle();
    assert!(!panel.running());
    assert!(panel.status().contains("绑定"));
    panel.stop();
    panel.shutdown();
    assert!(!panel.running());

    // 3. Motion detail exposes direction and coordinates during active shuffle tracking.
    let cfg2 = base_scene_cfg(0xA11CE_008);
    let mut rng2 = Rng::new(cfg2.seed);
    let mut eng = MushroomEngine::new();
    let rest_xs = tracker::canonical_slot_xs();
    let init_pos: [(f32, f32); 4] = std::array::from_fn(|s| (rest_xs[s], 0.52));
    let backdrop0 = render_popup_backdrop(&cfg2, 0);
    for _ in 0..6 {
        let f = render_popup_frame_on(&backdrop0, &cfg2, &init_pos, None, Some(2), &mut rng2);
        eng.step(&f, cfg2.dt_ms);
    }
    let mut saw_right_motion = false;
    let mut pos2 = init_pos;
    for st in 1..=10u32 {
        let u = st as f32 / 10.0;
        let ease = u * u * (3.0 - 2.0 * u);
        let arc = (u * std::f32::consts::PI).sin() * cfg2.arc_height_frac;
        let mut next = init_pos;
        next[1] = (rest_xs[1] + (rest_xs[2] - rest_xs[1]) * ease, 0.52 - arc);
        next[2] = (rest_xs[2] + (rest_xs[1] - rest_xs[2]) * ease, 0.52 + arc);
        let f = render_popup_frame_on(&backdrop0, &cfg2, &next, Some(&pos2), None, &mut rng2);
        eng.step(&f, cfg2.dt_ms);
        if let Some((_, dir, t, _, in_motion, _)) = eng.target_motion_detail() {
            if in_motion && dir.contains('右') && t.vx > 0.65 {
                saw_right_motion = true;
            }
        }
        pos2 = next;
    }
    assert!(saw_right_motion, "expected tracker motion detail to report rightward movement");
}

#[test]
fn synthetic_120_video_scenarios_achieve_100_percent_closed_loop_accuracy() {
    // 120 diverse end-to-end 4-round animated scenarios (480 tracked rounds + 120 confirm clicks!)
    // Varying: initial slot (1..=4), resolution & offset, arrow rotation, eyes-only fallback,
    // shadow strength, stage color tint, sensor noise, capture interval (16/25/33/40 ms),
    // shuffle speed (fast..slow), arc height, and motion-blur ghost trails.
    let resolutions: [(u32, u32, u32, u32, u32, u32); 4] = [
        (640, 440, 40, 28, 560, 382),
        (800, 540, 70, 42, 660, 450),
        (960, 640, 120, 65, 720, 491),
        (720, 500, 30, 32, 620, 423),
    ];
    let dts: [u32; 4] = [16, 25, 33, 40];
    let durations: [u32; 4] = [240, 340, 460, 620];
    let tints: [[f32; 3]; 4] = [
        [1.0, 1.0, 1.0],
        [0.82, 1.06, 0.86], // greenish left stage lighting like the real video
        [0.92, 0.90, 1.10], // cool blue stage lighting
        [1.08, 0.96, 0.84], // warm amber stage lighting
    ];

    let configs: Vec<(u32, SceneConfig)> = (0..120u32)
        .map(|i| {
            let (fw, fh, px, py, pw, ph) = resolutions[(i as usize) % resolutions.len()];
            let jitter_x = (i % 5) * 4;
            let jitter_y = ((i / 5) % 4) * 3;
            let dt_ms = dts[(i as usize / 4) % dts.len()];
            let swap_duration_ms = durations[(i as usize / 16) % durations.len()].max(dt_ms * 6);
            (
                i,
                SceneConfig {
                    seed: 0x51A7_0001u32.wrapping_add(i.wrapping_mul(7919)),
                    frame_w: fw,
                    frame_h: fh,
                    popup_x: (px + jitter_x).min(fw - pw - 2),
                    popup_y: (py + jitter_y).min(fh - ph - 2),
                    popup_w: pw,
                    popup_h: ph,
                    initial_slot: ((i % 4) + 1) as u8,
                    arrow_angle_deg: ((i % 9) as f32 - 4.0) * 10.0, // -40..+40 deg rotating arrow
                    eyes_only: i % 10 == 9, // 10% of scenarios test arrow-absent eyes/halo fallback!
                    shadow_strength: (i % 5) as f32 * 0.10, // 0.0..0.40 ground shadows
                    color_tint: tints[(i as usize / 3) % tints.len()],
                    noise_level: ((i % 4) * 5) as u8, // 0..15 noise
                    dt_ms,
                    swap_duration_ms,
                    swaps_per_round: 3 + (i as usize % 3), // 3..5 swaps per round
                    arc_height_frac: 0.075 + (i % 4) as f32 * 0.02, // 0.075..0.135 vertical separation
                    motion_blur_ghost: i % 3 == 0,
                },
            )
        })
        .collect();

    let workers = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .clamp(1, 16);
    let chunk_size = configs.len().div_ceil(workers);
    let mut results: Vec<(u32, SceneConfig, Result<(u32, f64), String>)> =
        Vec::with_capacity(configs.len());
    std::thread::scope(|s| {
        let mut handles = Vec::new();
        for chunk in configs.chunks(chunk_size) {
            handles.push(s.spawn(move || {
                chunk
                    .iter()
                    .map(|&(i, cfg)| (i, cfg, simulate_full_video_scenario(&cfg)))
                    .collect::<Vec<_>>()
            }));
        }
        for h in handles {
            results.extend(h.join().expect("scenario worker panicked"));
        }
    });
    results.sort_by_key(|(i, _, _)| *i);

    let total_scenarios = results.len() as u32;
    let mut passed = 0u32;
    let mut total_frames = 0u64;
    let mut total_ms = 0.0f64;
    let mut failures = Vec::new();
    for (i, cfg, res) in results {
        match res {
            Ok((frames, ms)) => {
                passed += 1;
                total_frames += u64::from(frames);
                total_ms += ms;
            }
            Err(err) => {
                failures.push(format!(
                    "Scenario #{i} (slot={}, dt={}ms, dur={}ms): {err}",
                    cfg.initial_slot, cfg.dt_ms, cfg.swap_duration_ms
                ));
            }
        }
    }

    let avg_ms = total_ms / total_frames.max(1) as f64;
    eprintln!(
        "[mushroom-120-benchmark] passed={passed}/{total_scenarios} ({:.2}%), total_frames={total_frames}, avg={avg_ms:.2} ms/frame",
        passed as f64 * 100.0 / total_scenarios as f64
    );
    assert!(
        failures.is_empty(),
        "Expected 100% pass rate across 120 scenarios, got {passed}/{total_scenarios}. First failures:\n{}",
        failures.into_iter().take(10).collect::<Vec<_>>().join("\n")
    );
}

#[test]
fn locate_popup_rejects_game_map_with_four_dark_patches_but_no_popup_structure() {
    // Simulate a normal game map that accidentally has 4 dark rectangular patches in the
    // upper-center band (like UI/map foliage/platforms), but lacks the bright white stage floor
    // and the 4 uniform bottom digit buttons of the real Fiona mushroom popup.
    let mut map = RgbaImage::from_pixel(888, 538, Rgba([112, 138, 96, 255]));
    // 4 dark patches spaced exactly like the 4 top score wells
    for i in 0..4 {
        fill_rect(&mut map, 392 + i * 27, 94, 21, 20, [20, 22, 24]);
    }
    assert!(
        locate_popup(&map).is_none(),
        "4 dark patches on a normal game map must be rejected without stage floor + 4 buttons"
    );

    // Even if there is a bright middle area, mismatched/non-button bottom pixels must still fail.
    fill_rect(&mut map, 190, 310, 500, 120, [235, 238, 240]);
    fill_rect(&mut map, 220, 440, 100, 50, [180, 60, 50]);
    fill_rect(&mut map, 540, 440, 100, 50, [40, 90, 160]);
    assert!(
        locate_popup(&map).is_none(),
        "bright mid-band without 4 uniform gray/cyan bottom buttons must be rejected"
    );
}
