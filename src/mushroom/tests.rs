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
    fill_ellipse(
        img,
        cx,
        cy - ry * 0.22,
        rx * 1.08,
        ry * 0.88,
        [72, 42, 58],
        alpha,
    );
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
    fill_ellipse(
        img,
        cx - rx * 0.42,
        cy - ry * 0.35,
        rx * 0.22,
        ry * 0.20,
        [252, 248, 252],
        alpha,
    );
    fill_ellipse(
        img,
        cx + rx * 0.38,
        cy - ry * 0.30,
        rx * 0.24,
        ry * 0.22,
        [252, 248, 252],
        alpha,
    );
    fill_ellipse(
        img,
        cx,
        cy - ry * 0.62,
        rx * 0.18,
        ry * 0.16,
        [252, 248, 252],
        alpha,
    );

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
    fill_ellipse(
        img,
        cx,
        cy + ry * 0.56,
        rx * 0.76,
        ry * 0.56,
        [85, 62, 48],
        alpha,
    );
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
        fill_ellipse(
            img,
            cx - rx * 0.26,
            cy + ry * 0.54,
            rx * 0.14,
            ry * 0.16,
            [55, 145, 242],
            alpha,
        );
        fill_ellipse(
            img,
            cx + rx * 0.24,
            cy + ry * 0.54,
            rx * 0.14,
            ry * 0.16,
            [55, 145, 242],
            alpha,
        );
    } else {
        fill_ellipse(
            img,
            cx - rx * 0.26,
            cy + ry * 0.50,
            rx * 0.13,
            ry * 0.06,
            [185, 152, 110],
            alpha,
        );
        fill_ellipse(
            img,
            cx + rx * 0.24,
            cy + ry * 0.50,
            rx * 0.13,
            ry * 0.06,
            [185, 152, 110],
            alpha,
        );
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
                blend_px(
                    img,
                    cx.round() as i32 + dx,
                    cy.round() as i32 + dy,
                    [238, 72, 24],
                    1.0,
                );
            }
        }
    }
}

/// Render the static popup backdrop (frame, stage, curtains, floor, 4 wells, 4 buttons) once per round.
fn render_popup_backdrop(cfg: &SceneConfig, filled_wells: u8) -> RgbaImage {
    render_score(cfg, &[3; 4][..filled_wells as usize], true)
}

fn render_score(cfg: &SceneConfig, digits: &[u8], enabled: bool) -> RgbaImage {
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
    fill_rect(
        &mut img,
        panel_x,
        panel_y,
        panel_w,
        panel_h,
        [102, 102, 108],
    );

    let well_w = (pwf * 0.041) as i32;
    let well_h = (phf * 0.072) as i32;
    let well_gap = (pwf * 0.010) as i32;
    let wells_x0 = px + (pwf * 0.404) as i32;
    let wells_y0 = py + (phf * 0.168) as i32;
    for i in 0..4 {
        let wx = wells_x0 + i * (well_w + well_gap);
        fill_rect(&mut img, wx, wells_y0, well_w, well_h, [24, 24, 28]);
        if let Some(&digit) = digits.get(i as usize) {
            let pattern = match digit {
                1 => [7, 31, 3, 3, 3, 3, 3],
                2 => [30, 3, 3, 6, 12, 24, 31],
                3 => [30, 3, 3, 14, 3, 3, 30],
                _ => [6, 6, 10, 18, 31, 6, 2],
            };
            let gw = (well_w / 2).max(6);
            let gh = (well_h * 2 / 3).max(9);
            let cx = px + (pwf * (0.426 + i as f32 * 0.049)) as i32;
            for y in 0..gh {
                for x in 0..gw {
                    if pattern[(y * 7 / gh) as usize] & (16 >> (x * 5 / gw)) != 0 {
                        fill_rect(
                            &mut img,
                            cx - gw / 2 + x,
                            wells_y0 + well_h / 6 + y,
                            1,
                            1,
                            [235, 198, 42],
                        );
                    }
                }
            }
        }
    }

    // Bottom 4 digit buttons (1..=4)
    let btn_y = py + (phf * 0.82) as i32;
    let btn_h = (phf * 0.145) as i32;
    let btn_w = (pwf * 0.22) as i32;
    for &nx in &vision::SLOT_NORM_XS {
        let bx = px + (pwf * nx) as i32 - btn_w / 2;
        fill_rect(&mut img, bx, btn_y, btn_w, btn_h, [146, 148, 152]);
        fill_rect(
            &mut img,
            bx + 2,
            btn_y + 2,
            btn_w - 4,
            btn_h - 4,
            if enabled {
                [28, 186, 208]
            } else {
                [164, 166, 170]
            },
        );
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
                    draw_mushroom(&mut img, gx, gy, pwf, phf, false, 0.0, cfg.color_tint, 0.30);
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
    fill_rect(
        &mut img,
        cx as i32 - dw / 2,
        cy as i32 - dh / 2,
        dw,
        dh,
        [238, 240, 244],
    );
    fill_rect(
        &mut img,
        cx as i32 - dw / 2 + 4,
        cy as i32 - dh / 2 + 4,
        dw - 8,
        dh / 4,
        [24, 96, 152],
    );

    let bw = (cfg.popup_w as f32 * 0.17) as i32;
    let bh = (cfg.popup_h as f32 * 0.09) as i32;
    let bx = cx as i32 - bw / 2;
    let by = cy as i32 + (dh as f32 * 0.14) as i32;
    fill_rect(&mut img, bx, by, bw, bh, [112, 188, 42]);
    fill_rect(
        &mut img,
        bx + bw / 4,
        by + bh / 3,
        bw / 2,
        bh / 3,
        [245, 250, 240],
    );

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
    simulate_with_receiver(cfg, |_, _, _| Ok(()))
}

fn simulate_with_receiver(
    cfg: &SceneConfig,
    mut dispatch: impl FnMut(u8, u32, u32) -> Result<(), String>,
) -> Result<(u32, f64), String> {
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
    let reveal_backdrop = render_score(cfg, &[], false);
    let init_positions: [(f32, f32); 4] = std::array::from_fn(rest_pos);
    for f in 0..6 {
        let mut local_cfg = *cfg;
        // Rotate arrow smoothly frame-by-frame if angle != 0
        local_cfg.arrow_angle_deg += f as f32 * 8.0;
        let frame = render_popup_frame_on(
            &reveal_backdrop,
            &local_cfg,
            &init_positions,
            None,
            Some(cfg.initial_slot),
            &mut rng,
        );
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
            render_score(cfg, &expected_answers, false)
        };
        // Build random shuffle sequence for this round
        let mut occ = [0usize, 1, 2, 3]; // occ[slot] = entity_id
        let target_entity = occ[current_target_slot_idx];
        let mut pos: [(f32, f32); 4] = std::array::from_fn(rest_pos);
        let mut prev_pos: Option<[(f32, f32); 4]> = None;

        let mut feed_frame =
            |frame: &RgbaImage, engine: &mut MushroomEngine| -> Result<bool, String> {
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
                    dispatch(r, roi_x, roi_y)?;
                    engine.report_click_result(true);
                    recorded_clicks.push((r, slot, roi_x, roi_y));
                    return Ok(true);
                } else if act != EngineAction::None {
                    return Err(format!(
                        "Unexpected action during round {}: {act:?}",
                        round + 1
                    ));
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
                let frame = render_popup_frame_on(
                    &round_backdrop,
                    cfg,
                    &next_pos,
                    prev_pos.as_ref(),
                    None,
                    &mut rng,
                );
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
        let round_backdrop = render_score(cfg, &expected_answers, true);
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
        let expected_bx = cfg.popup_x as f32
            + cfg.popup_w as f32 * vision::SLOT_NORM_XS[expected_slot as usize - 1];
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
        let accepted_backdrop = render_score(cfg, &expected_answers, false);
        for _ in 0..2 {
            let frame = render_popup_frame_on(&accepted_backdrop, cfg, &pos, None, None, &mut rng);
            let t0 = Instant::now();
            let act = engine.step(&frame, cfg.dt_ms);
            total_proc_ms += t0.elapsed().as_secs_f64() * 1000.0;
            total_frames += 1;
            if act != EngineAction::None {
                return Err(format!(
                    "Unexpected action during post-click well verify: {act:?}"
                ));
            }
        }
        if engine.answers().len() != (round as usize + 1) {
            return Err(format!(
                "Round {} did not commit answer after score well updated, expected={expected_answers:?} rect={:?} read={:?} pending={:?}",
                round + 1, engine.popup_rect, engine.popup_rect.map(|r| vision::read_score(&accepted_backdrop, r, round+1)), engine.pending_digit
            ));
        }
    }

    // 4. Verify final confirmation dialog detection & click!
    if engine.phase() != Phase::WaitingConfirm {
        return Err(format!(
            "Expected WaitingConfirm after 4 rounds, got {:?}",
            engine.phase()
        ));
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
    dispatch(5, cx, cy)?;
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
    let ref_img = fixture(include_bytes!(
        "../../tests/fixtures/mushroom-reference-arrow.png"
    ));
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
        (
            "video-arrow",
            include_bytes!("../../tests/fixtures/mushroom-video-arrow.png").as_slice(),
            Some(4),
        ),
        (
            "video-6700",
            include_bytes!("../../tests/fixtures/mushroom-video-6700.png").as_slice(),
            None,
        ),
        (
            "video-6725",
            include_bytes!("../../tests/fixtures/mushroom-video-6725.png").as_slice(),
            Some(4),
        ),
        (
            "video-6750",
            include_bytes!("../../tests/fixtures/mushroom-video-6750.png").as_slice(),
            Some(4),
        ),
        (
            "video-6775",
            include_bytes!("../../tests/fixtures/mushroom-video-6775.png").as_slice(),
            Some(4),
        ),
        (
            "video-6800",
            include_bytes!("../../tests/fixtures/mushroom-video-6800.png").as_slice(),
            Some(4),
        ),
        (
            "video-6900",
            include_bytes!("../../tests/fixtures/mushroom-video-6900.png").as_slice(),
            Some(4),
        ),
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
            assert_eq!(
                det.cue, "blue_arrow",
                "{name}: expected blue_arrow cue, got {det:?}"
            );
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
        let frame = render_popup_frame_on(
            &backdrop0,
            cfg,
            &init_pos,
            None,
            Some(cfg.initial_slot),
            rng,
        );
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
    assert!(matches!(
        first_act,
        EngineAction::ClickDigit {
            round: 1,
            slot: 3,
            ..
        }
    ));
    assert!(
        engine.answers().is_empty(),
        "must not record answer before click succeeds"
    );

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
    assert!(matches!(
        retry_act,
        EngineAction::ClickDigit {
            round: 1,
            slot: 3,
            ..
        }
    ));

    // 2nd attempt succeeds, game updates score well -> now answer commits!
    engine.report_click_result(true);
    assert!(
        engine.answers().is_empty(),
        "must wait for well update before committing"
    );
    let backdrop1 = render_popup_backdrop(&cfg, 1);
    let frame1 = render_popup_frame_on(&backdrop1, &cfg, &pos, None, None, &mut rng);
    assert_eq!(engine.step(&frame1, cfg.dt_ms), EngineAction::None);
    assert!(
        engine.answers().is_empty(),
        "must require 2 independent frames of well update"
    );
    let frame1b = render_popup_frame_on(&backdrop1, &cfg, &pos, None, None, &mut rng);
    assert_eq!(engine.step(&frame1b, cfg.dt_ms), EngineAction::None);
    assert_eq!(engine.answers(), &[3]);

    // A dispatch error can race with an accepted game click, so verify the well before retrying.
    let mut rng3 = Rng::new(cfg.seed + 10);
    let (mut engine3, _, pos3, _) = drive_to_first_digit_click(&cfg, &mut rng3);
    engine3.report_click_result(false);
    let accepted_backdrop = render_popup_backdrop(&cfg, 1);
    let accepted_frame =
        render_popup_frame_on(&accepted_backdrop, &cfg, &pos3, None, None, &mut rng3);
    let accepted_frame2 =
        render_popup_frame_on(&accepted_backdrop, &cfg, &pos3, None, None, &mut rng3);
    assert_eq!(engine3.step(&accepted_frame, cfg.dt_ms), EngineAction::None);
    assert_eq!(
        engine3.step(&accepted_frame2, cfg.dt_ms),
        EngineAction::None
    );
    // Because the click dispatch returned Err (false), advancing on well change must be recorded
    // as ExternalAdvance rather than AutoVerified in `answers()`.
    assert!(engine3.answers().is_empty());
    assert_eq!(engine3.round_records().len(), 1);
    assert_eq!(
        engine3.round_records()[0].accept,
        RoundAcceptKind::ExternalAdvance
    );

    // After three failed dispatches, preserve a final visual-verification window before reset.
    let mut rng2 = Rng::new(cfg.seed + 9);
    let (mut engine2, backdrop0b, pos2, _) = drive_to_first_digit_click(&cfg, &mut rng2);
    for attempt in 1..=3 {
        engine2.report_click_result(false);
        if attempt < 3 {
            let mut saw_retry = false;
            for _ in 0..10 {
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
    assert!(matches!(
        first_act,
        EngineAction::ClickDigit {
            round: 1,
            slot: 3,
            ..
        }
    ));
    engine.report_click_result(true);

    // Game ignores click: score wells stay at 0 beyond DIGIT_VERIFY_TIMEOUT_MS -> must retry!
    let mut retried = false;
    for _ in 0..25 {
        let f = render_popup_frame_on(&backdrop0, &cfg, &pos, None, None, &mut rng);
        if matches!(
            engine.step(&f, cfg.dt_ms),
            EngineAction::ClickDigit {
                round: 1,
                slot: 3,
                ..
            }
        ) {
            retried = true;
            break;
        }
    }
    assert!(
        retried,
        "expected ClickDigit retry when score wells did not increment"
    );
    assert!(engine.answers().is_empty());

    // Retry succeeds and game updates well to 1 -> commits round 1.
    engine.report_click_result(true);
    let backdrop1 = render_popup_backdrop(&cfg, 1);
    let f1 = render_popup_frame_on(&backdrop1, &cfg, &pos, None, None, &mut rng);
    let f1b = render_popup_frame_on(&backdrop1, &cfg, &pos, None, None, &mut rng);
    assert_eq!(engine.step(&f1, cfg.dt_ms), EngineAction::None);
    assert_eq!(engine.step(&f1b, cfg.dt_ms), EngineAction::None);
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
    assert!(matches!(
        engine.step(&confirm_img, cfg.dt_ms),
        EngineAction::ClickConfirm { .. }
    ));
    assert_eq!(engine.completed_runs(), 0);

    // A failed dispatch followed by dialog dismissal must NOT count as an auto-completed run.
    engine.report_click_result(false);
    assert_eq!(engine.step(&blank, cfg.dt_ms), EngineAction::None);
    assert_eq!(engine.step(&blank, cfg.dt_ms), EngineAction::None);
    assert_eq!(engine.completed_runs(), 0);
    assert_eq!(
        engine.last_end_reason(),
        Some(SessionEndReason::ConfirmDismissedWithoutClick)
    );

    engine.phase = Phase::WaitingConfirm;
    engine.round_records = (1..=4)
        .map(|r| RoundRecord {
            round: r,
            predicted_slot: 1,
            accept: RoundAcceptKind::AutoVerified,
        })
        .collect();
    assert_eq!(engine.step(&confirm_img, cfg.dt_ms), EngineAction::None);
    assert!(matches!(
        engine.step(&confirm_img, cfg.dt_ms),
        EngineAction::ClickConfirm { .. }
    ));
    engine.report_click_result(false);
    let mut retried = false;
    for _ in 0..10 {
        if matches!(
            engine.step(&confirm_img, cfg.dt_ms),
            EngineAction::ClickConfirm { .. }
        ) {
            retried = true;
            break;
        }
    }
    assert!(retried, "expected confirm retry after dispatch failure");
    assert_eq!(engine.completed_runs(), 0);

    // Dispatch succeeds, but dialog stays visible for 3 frames -> completed_runs still 0
    engine.report_click_result(true);
    for _ in 0..3 {
        assert_eq!(engine.step(&confirm_img, cfg.dt_ms), EngineAction::None);
        assert_eq!(engine.completed_runs(), 0);
    }

    // Dialog disappears for 2 consecutive frames -> NOW completed_runs becomes 1 and resets
    assert_eq!(engine.step(&blank, cfg.dt_ms), EngineAction::None);
    assert_eq!(engine.completed_runs(), 0);
    assert_eq!(engine.step(&blank, cfg.dt_ms), EngineAction::None);
    assert_eq!(engine.completed_runs(), 1);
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
        let f = render_popup_frame_on(
            &backdrop0,
            &cfg,
            &init_pos,
            None,
            Some(cfg.initial_slot),
            &mut rng,
        );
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
        let rect =
            locate_popup(&backdrop).unwrap_or_else(|| panic!("case {idx} should locate popup"));
        let aspect = rect.w as f32 / rect.h as f32;
        assert!(
            (1.25..=1.68).contains(&aspect),
            "case {idx} bad aspect {aspect:.3}: {rect:?}"
        );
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
fn shared_idle_scan_samples_the_same_pixels_and_skips_copying_until_needed() {
    use crate::workflow::platform::{copy_crop, SharedFrame};
    let mut pixels = RgbaImage::from_fn(371, 283, |x, y| Rgba([x as u8, y as u8, 63, 255]));
    let region = [20, 11, 321, 241];
    let owned = copy_crop(&pixels, region, &mut None).unwrap();
    let mut detector = FrameChangeDetector::default();
    assert!(detector.update(&owned));
    assert!(!detector.update_region(&pixels, region));
    pixels[(341, 251)][1] ^= 1; // Just outside the ROI.
    assert!(!detector.update_region(&pixels, region));
    pixels[(340, 251)][3] = 0; // Last visible pixel in the ROI becomes covered.
    assert!(detector.update_region(&pixels, region));
    let now = Instant::now();
    let image = Arc::new(pixels);
    let cached = |seq| {
        CapturedCentralFrame::Shared(SharedFrame {
            image: Arc::clone(&image),
            seq,
            captured_at: now,
        })
    };
    let mut e = MushroomEngine::new();
    let mut buffer = None;
    assert!(!cached(10).changed(&mut detector, region));
    assert_eq!(
        cached(10).analyse(&mut e, region, now, &mut buffer, true),
        EngineAction::None
    );
    assert!(buffer.is_none() && e.shared_seq.is_none());
    assert_eq!(
        cached(11).analyse(&mut e, region, now, &mut buffer, false),
        EngineAction::None
    );
    assert_eq!(e.shared_seq, Some(11));
    assert_eq!(buffer, copy_crop(&image, region, &mut None));
    assert!(!detector.update(buffer.as_ref().unwrap()));
    let live = CapturedCentralFrame::Live {
        image: owned,
        seq: 12,
        captured_at: now,
    };
    assert!(live.changed(&mut detector, region));
    assert_eq!(
        live.analyse(&mut e, region, now, &mut buffer, false),
        EngineAction::None
    );
    assert_eq!(e.last_frame_seq, Some(12));
    assert_eq!(buffer.unwrap().dimensions(), (321, 241));
}

#[test]
#[ignore = "paired static central ROI sampling measurement"]
fn benchmark_idle_shared_roi_sampling() {
    use crate::workflow::platform::copy_crop;
    for (w, h) in [(1366, 768), (3840, 2160)] {
        let frame = RgbaImage::from_pixel(w, h, Rgba([30, 80, 120, 255]));
        let region = central_region_for_size((w, h)).unwrap();
        let mut samples = [Vec::new(), Vec::new()];
        let mut buffer = None;
        let mut detector = FrameChangeDetector::default();
        assert!(detector.update_region(&frame, region));
        for i in 0..41 {
            for path in [i % 2, 1 - i % 2] {
                let start = Instant::now();
                let changed = if path == 0 {
                    buffer = copy_crop(&frame, region, &mut buffer);
                    detector.update(buffer.as_ref().unwrap())
                } else {
                    detector.update_region(&frame, region)
                };
                if i > 0 {
                    samples[path].push(start.elapsed().as_nanos());
                }
                assert!(!changed);
            }
        }
        for row in &mut samples {
            row.sort_unstable();
        }
        eprintln!(
            "idle_roi {w}x{h} copy_ns={} sample_ns={} avoided_bytes={}",
            samples[0][20],
            samples[1][20],
            region[2] * region[3] * 4
        );
    }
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
    engine.score = [3, 3, 3, 0];

    // Dispatch failure must retry cleanly using the locked popup geometry without stalling or drifting.
    engine.report_click_result(false);
    let mut retry = None;
    for _ in 0..10 {
        let f = render_popup_frame_on(&backdrop3, &cfg, &pos, None, None, &mut rng);
        if let EngineAction::ClickDigit { roi_x, roi_y, .. } = engine.step(&f, cfg.dt_ms) {
            retry = Some((roi_x, roi_y));
            break;
        }
    }
    assert_eq!(
        retry,
        Some((orig_x, orig_y)),
        "retry must reuse locked button geometry"
    );
    assert_eq!(
        engine.popup_rect,
        Some(locked_rect),
        "popup_rect must not drift on late-round retry"
    );

    // Retry succeeds and 4th well fills -> cleanly transitions to WaitingConfirm.
    engine.report_click_result(true);
    let backdrop4 = render_popup_backdrop(&cfg, 4);
    let f4 = render_popup_frame_on(&backdrop4, &cfg, &pos, None, None, &mut rng);
    let f4b = render_popup_frame_on(&backdrop4, &cfg, &pos, None, None, &mut rng);
    assert_eq!(engine.step(&f4, cfg.dt_ms), EngineAction::None);
    assert_eq!(engine.step(&f4b, cfg.dt_ms), EngineAction::None);
    assert_eq!(engine.phase(), Phase::WaitingConfirm);
    assert_eq!(
        engine.target_slot(),
        None,
        "no stale marker during confirmation"
    );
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
    assert!(matches!(
        engine.step(&confirm_img, cfg.dt_ms),
        EngineAction::ClickConfirm { .. }
    ));

    // Case 1: backoff expires right on the 1st frame where the confirm dialog has disappeared -> MUST NOT blind-click!
    engine.report_click_result(false);
    assert_eq!(
        engine.step(&blank, 100),
        EngineAction::None,
        "must not blind-click on disappearing frame (backoff)"
    );
    assert_eq!(engine.completed_runs(), 0);
    assert_eq!(engine.step(&blank, 25), EngineAction::None);
    // Because the click dispatch failed (never succeeded), dialog disappearance must NOT increment completed_runs.
    assert_eq!(engine.completed_runs(), 0);
    assert_eq!(
        engine.last_end_reason(),
        Some(SessionEndReason::ConfirmDismissedWithoutClick)
    );

    // Case 2: verification timeout expires right on the 1st frame where the dialog disappeared -> MUST NOT blind-click!
    engine.phase = Phase::WaitingConfirm;
    engine.round_records = (1..=4)
        .map(|r| RoundRecord {
            round: r,
            predicted_slot: 1,
            accept: RoundAcceptKind::AutoVerified,
        })
        .collect();
    assert_eq!(engine.step(&confirm_img, cfg.dt_ms), EngineAction::None);
    assert!(matches!(
        engine.step(&confirm_img, cfg.dt_ms),
        EngineAction::ClickConfirm { .. }
    ));
    engine.report_click_result(true);
    for _ in 0..3 {
        assert_eq!(engine.step(&confirm_img, 120), EngineAction::None);
    }
    assert_eq!(
        engine.step(&blank, 120),
        EngineAction::None,
        "must not blind-click on disappearing frame (timeout)"
    );
    assert_eq!(engine.step(&blank, 25), EngineAction::None);
    assert_eq!(engine.completed_runs(), 1);
    assert_eq!(
        engine.last_end_reason(),
        Some(SessionEndReason::ConfirmCompleted)
    );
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
    assert!(matches!(
        first_act,
        EngineAction::ClickDigit {
            round: 1,
            slot: 3,
            ..
        }
    ));
    engine.report_observe_only();

    // Even after > 1 second of unchanged wells, observe-only mode does NOT spam retry clicks or reset.
    for _ in 0..45 {
        let f = render_popup_frame_on(&backdrop0, &cfg, &pos, None, None, &mut rng);
        assert_eq!(engine.step(&f, cfg.dt_ms), EngineAction::None);
    }
    assert_eq!(engine.phase(), Phase::TrackingShuffle);
    assert!(engine.answers().is_empty());

    // Once user manually clicks and the well fills, engine commits answer and advances cleanly.
    // In observe-only mode, predicted slot and unverified manual acceptance are recorded separately:
    // `answers()` stays empty while `round_records()` records ManualSlotUnverified.
    assert_eq!(engine.recommended_poll(), OBSERVE_WAIT_POLL);
    let backdrop1 = render_popup_backdrop(&cfg, 1);
    let f1 = render_popup_frame_on(&backdrop1, &cfg, &pos, None, None, &mut rng);
    let f1b = render_popup_frame_on(&backdrop1, &cfg, &pos, None, None, &mut rng);
    assert_eq!(engine.step(&f1, cfg.dt_ms), EngineAction::None);
    assert!(engine.round_records().is_empty());
    assert_eq!(engine.step(&f1b, cfg.dt_ms), EngineAction::None);
    assert!(
        engine.answers().is_empty(),
        "unverified manual click must not be recorded as an auto-verified algorithm hit"
    );
    assert_eq!(
        engine.round_records(),
        &[RoundRecord {
            round: 1,
            predicted_slot: 3,
            accept: RoundAcceptKind::ManualSlotUnverified,
        }]
    );
    assert_eq!(
        engine.recommended_poll(),
        ACTIVE_POLL,
        "advancing to next round must resume high-rate tracking"
    );

    // 2. Panel without a bound window refuses to start and tolerates repeated stop/shutdown.
    let mut panel = Panel::new(
        Arc::new(WindowBinding::default()),
        Arc::new(crate::output_gate::OutputGate::default()),
    );
    let default_cfg = *panel.config.lock();
    assert!(
        default_cfg.auto_monitor,
        "auto_monitor must default to enabled on window bind"
    );
    assert!(
        !default_cfg.auto_click,
        "auto_click must default to disabled for safety"
    );
    assert!(
        !default_cfg.auto_confirm,
        "auto_confirm must default to disabled for safety"
    );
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
    assert!(
        saw_right_motion,
        "expected tracker motion detail to report rightward movement"
    );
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

#[test]
fn repro_p0_observe_only_popup_closed_exits_tracking() {
    let cfg = base_scene_cfg(0xB100_0001);
    let mut rng = Rng::new(cfg.seed);
    let (mut engine, _backdrop0, _pos, first_act) = drive_to_first_digit_click(&cfg, &mut rng);
    assert!(matches!(
        first_act,
        EngineAction::ClickDigit {
            round: 1,
            slot: 3,
            ..
        }
    ));
    engine.report_observe_only();

    let blank = RgbaImage::from_pixel(cfg.frame_w, cfg.frame_h, Rgba([40, 44, 52, 255]));
    for _ in 0..10 {
        assert_eq!(engine.step(&blank, 180), EngineAction::None);
    }
    assert_eq!(
        engine.phase(),
        Phase::WaitingPopup,
        "observe_only must exit TrackingShuffle when popup clearly closes"
    );
}

#[test]
fn repro_p0_confirm_wall_clock_and_occluded_frame_not_treated_as_vanish() {
    let cfg = base_scene_cfg(0xB100_0002);
    let mut rng = Rng::new(cfg.seed);
    let mut engine = MushroomEngine::new();
    engine.phase = Phase::WaitingConfirm;
    let blank = RgbaImage::from_pixel(cfg.frame_w, cfg.frame_h, Rgba([40, 44, 52, 255]));
    // 42 frames * 300ms = 12_600ms > 12_000ms wall-clock timeout
    for _ in 0..42 {
        assert_eq!(engine.step(&blank, 300), EngineAction::None);
    }
    assert_eq!(
        engine.phase(),
        Phase::WaitingPopup,
        "WaitingConfirm 12s timeout must use real wall clock instead of clamped 120ms dt"
    );

    // Occluded (alpha=0) frames must not count as confirm dialog dismissed.
    let mut engine2 = MushroomEngine::new();
    engine2.phase = Phase::WaitingConfirm;
    let (confirm_img, _) = render_confirm_dialog(&cfg, &mut rng);
    assert_eq!(engine2.step(&confirm_img, 100), EngineAction::None);
    assert!(matches!(
        engine2.step(&confirm_img, 100),
        EngineAction::ClickConfirm { .. }
    ));
    engine2.report_click_result(true);
    let occluded = RgbaImage::from_pixel(cfg.frame_w, cfg.frame_h, Rgba([0, 0, 0, 0]));
    for _ in 0..4 {
        assert_eq!(engine2.step(&occluded, 100), EngineAction::None);
    }
    assert_eq!(
        engine2.completed_runs(),
        0,
        "fully occluded alpha=0 frames must never increment completed_runs"
    );
}

#[test]
fn repro_p0_single_frame_well_glitch_must_not_advance_round() {
    let cfg = base_scene_cfg(0xB100_0003);
    let mut rng = Rng::new(cfg.seed);
    let (mut engine, backdrop0, pos, _first_act) = drive_to_first_digit_click(&cfg, &mut rng);
    engine.report_click_result(true);
    let backdrop1 = render_popup_backdrop(&cfg, 1);
    let glitch = render_popup_frame_on(&backdrop1, &cfg, &pos, None, None, &mut rng);
    let back_to_0 = render_popup_frame_on(&backdrop0, &cfg, &pos, None, None, &mut rng);
    assert_eq!(engine.step(&glitch, cfg.dt_ms), EngineAction::None);
    assert!(
        engine.answers().is_empty(),
        "single-frame well flicker must not advance round"
    );
    assert_eq!(engine.step(&back_to_0, cfg.dt_ms), EngineAction::None);
    assert!(engine.answers().is_empty());
}

#[test]
fn p0_observe_only_long_occlusion_capture_loss_and_no_manual_click_all_exit_cleanly() {
    let cfg = base_scene_cfg(0xB100_0004);

    // 1. User never clicks while popup remains visible -> low-rate poll then bounded timeout.
    let mut rng1 = Rng::new(cfg.seed);
    let (mut eng1, backdrop0, pos1, _) = drive_to_first_digit_click(&cfg, &mut rng1);
    eng1.report_observe_only();
    assert_eq!(eng1.recommended_poll(), OBSERVE_WAIT_POLL);
    let f_vis = render_popup_frame_on(&backdrop0, &cfg, &pos1, None, None, &mut rng1);
    let base_t = eng1.last_now_ms.unwrap_or(0);
    assert_eq!(
        eng1.step_observed(FrameObservation {
            frame: &f_vis,
            now_ms: base_t + 10_000,
            frame_seq: 10_001,
            source: FrameSource::Live,
        }),
        EngineAction::None
    );
    assert_eq!(eng1.phase(), Phase::TrackingShuffle);
    assert_eq!(
        eng1.step_observed(FrameObservation {
            frame: &f_vis,
            now_ms: base_t + OBSERVE_MANUAL_TIMEOUT_MS + 100,
            frame_seq: 10_002,
            source: FrameSource::Live,
        }),
        EngineAction::None
    );
    assert_eq!(eng1.phase(), Phase::WaitingPopup);
    assert_eq!(
        eng1.last_end_reason(),
        Some(SessionEndReason::ObserveTimeout)
    );
    assert_eq!(eng1.recommended_poll(), IDLE_POLL);

    // 2. Long occlusion in observe_only -> does not prematurely claim PopupClosed, exits on OccludedTimeout.
    let mut rng2 = Rng::new(cfg.seed + 1);
    let (mut eng2, _, _, _) = drive_to_first_digit_click(&cfg, &mut rng2);
    eng2.report_observe_only();
    let occluded = RgbaImage::from_pixel(cfg.frame_w, cfg.frame_h, Rgba([0, 0, 0, 0]));
    let base_t2 = eng2.last_now_ms.unwrap_or(0);
    for i in 1..=5u64 {
        eng2.step_observed(FrameObservation {
            frame: &occluded,
            now_ms: base_t2 + i * 1_000,
            frame_seq: 20_000 + i,
            source: FrameSource::Live,
        });
    }
    assert_eq!(eng2.phase(), Phase::TrackingShuffle);
    eng2.step_observed(FrameObservation {
        frame: &occluded,
        now_ms: base_t2 + 1_000 + OCCLUDED_TIMEOUT_MS + 50,
        frame_seq: 20_010,
        source: FrameSource::Live,
    });
    assert_eq!(eng2.phase(), Phase::WaitingPopup);
    assert_eq!(
        eng2.last_end_reason(),
        Some(SessionEndReason::OccludedTimeout)
    );

    // 3. Sustained capture failures exit on CaptureUnavailable without resetting monotonic clock.
    let mut rng3 = Rng::new(cfg.seed + 2);
    let (mut eng3, _, _, _) = drive_to_first_digit_click(&cfg, &mut rng3);
    eng3.report_observe_only();
    let base_t3 = eng3.last_now_ms.unwrap_or(0);
    eng3.report_capture_failure(base_t3 + 500);
    assert_eq!(eng3.phase(), Phase::TrackingShuffle);
    eng3.report_capture_failure(base_t3 + 500 + CAPTURE_UNAVAILABLE_TIMEOUT_MS + 10);
    assert_eq!(eng3.phase(), Phase::WaitingPopup);
    assert_eq!(
        eng3.last_end_reason(),
        Some(SessionEndReason::CaptureUnavailable)
    );

    // 4. Implausible well jump (0 -> 3 in round 1) must not advance the round.
    let mut rng4 = Rng::new(cfg.seed + 3);
    let (mut eng4, _, pos4, _) = drive_to_first_digit_click(&cfg, &mut rng4);
    eng4.report_observe_only();
    let backdrop3 = render_popup_backdrop(&cfg, 3);
    let f_jump1 = render_popup_frame_on(&backdrop3, &cfg, &pos4, None, None, &mut rng4);
    let f_jump2 = render_popup_frame_on(&backdrop3, &cfg, &pos4, None, None, &mut rng4);
    eng4.step(&f_jump1, cfg.dt_ms);
    eng4.step(&f_jump2, cfg.dt_ms);
    assert!(eng4.round_records().is_empty());
    assert_eq!(eng4.phase(), Phase::TrackingShuffle);
}

#[test]
fn p0_first_candidate_upsamples_dedups_repeated_frames_and_handles_marker_gaps() {
    let cfg = base_scene_cfg(0xB100_0005);
    let mut rng = Rng::new(cfg.seed);
    let rest_xs = tracker::canonical_slot_xs();
    let rest_pos: [(f32, f32); 4] = std::array::from_fn(|s| (rest_xs[s], 0.52));
    let backdrop0 = render_popup_backdrop(&cfg, 0);
    let marked_slot3 = render_popup_frame_on(&backdrop0, &cfg, &rest_pos, None, Some(3), &mut rng);
    let marked_slot2 = render_popup_frame_on(&backdrop0, &cfg, &rest_pos, None, Some(2), &mut rng);
    let unmarked = render_popup_frame_on(&backdrop0, &cfg, &rest_pos, None, None, &mut rng);
    let blank = RgbaImage::from_pixel(cfg.frame_w, cfg.frame_h, Rgba([40, 44, 52, 255]));

    // 1. First credible central candidate immediately upsamples and samples target;
    // repeated cached frame (same seq) must NEVER count as a 2nd observation;
    // 2nd independent fresh frame locks target directly into TrackingShuffle without clicking!
    let mut eng = MushroomEngine::new();
    assert_eq!(eng.recommended_poll(), IDLE_POLL);
    assert_eq!(
        eng.step_observed(FrameObservation {
            frame: &marked_slot3,
            now_ms: 100,
            frame_seq: 1,
            source: FrameSource::SharedCache,
        }),
        EngineAction::None
    );
    assert_eq!(eng.phase(), Phase::WaitingPopup);
    assert_eq!(eng.popup_hits, 1);
    assert_eq!(eng.target_slot(), Some(3));
    let first_cand = eng
        .candidate_slot
        .expect("same-frame initial marker candidate");
    assert_eq!(first_cand.last_seq, 1);
    assert_eq!(first_cand.streak, 1);
    assert_eq!(eng.recommended_poll(), ACTIVE_POLL);
    assert!(!eng.uses_idle_shared_frame());

    // Re-feeding the exact same cached frame_seq must not advance popup_hits or lock.
    assert_eq!(
        eng.step_observed(FrameObservation {
            frame: &marked_slot3,
            now_ms: 130,
            frame_seq: 1,
            source: FrameSource::SharedCache,
        }),
        EngineAction::None
    );
    assert_eq!(eng.phase(), Phase::WaitingPopup);
    assert_eq!(eng.popup_hits, 1);
    assert_eq!(eng.candidate_slot.expect("candidate preserved").streak, 1);
    assert_eq!(
        eng.candidate_slot
            .expect("candidate seq unchanged")
            .last_seq,
        1
    );

    // 2nd independent fresh frame confirms geometry + target identity and locks cleanly.
    assert_eq!(
        eng.step_observed(FrameObservation {
            frame: &marked_slot3,
            now_ms: 150,
            frame_seq: 2,
            source: FrameSource::Live,
        }),
        EngineAction::None
    );
    assert_eq!(eng.phase(), Phase::TrackingShuffle);
    assert_eq!(eng.target_slot(), Some(3));
    assert!(eng.initial_cue().is_some());

    // 2. Candidate disappears -> returns immediately to low-rate IDLE_POLL.
    let mut eng2 = MushroomEngine::new();
    eng2.step_observed(FrameObservation {
        frame: &marked_slot3,
        now_ms: 100,
        frame_seq: 1,
        source: FrameSource::Live,
    });
    assert_eq!(eng2.recommended_poll(), ACTIVE_POLL);
    eng2.step_observed(FrameObservation {
        frame: &blank,
        now_ms: 120,
        frame_seq: 2,
        source: FrameSource::Live,
    });
    assert_eq!(eng2.recommended_poll(), IDLE_POLL);
    assert_eq!(eng2.target_slot(), None);

    // 3. Long marker gap (> TARGET_GAP_MAX_MS) or conflicting slot resets streak instead of accumulating.
    let mut eng3 = MushroomEngine::new();
    eng3.step_observed(FrameObservation {
        frame: &unmarked,
        now_ms: 100,
        frame_seq: 1,
        source: FrameSource::Live,
    });
    eng3.step_observed(FrameObservation {
        frame: &unmarked,
        now_ms: 120,
        frame_seq: 2,
        source: FrameSource::Live,
    });
    assert_eq!(eng3.phase(), Phase::LockingTarget);
    eng3.step_observed(FrameObservation {
        frame: &marked_slot3,
        now_ms: 140,
        frame_seq: 3,
        source: FrameSource::Live,
    });
    assert_eq!(eng3.phase(), Phase::LockingTarget);
    // After > TARGET_GAP_MAX_MS gap, stale candidate must expire so one new observation only gives streak=1.
    eng3.step_observed(FrameObservation {
        frame: &unmarked,
        now_ms: 700,
        frame_seq: 4,
        source: FrameSource::Live,
    });
    assert_eq!(eng3.target_slot(), None);
    // Conflicting slot 2 followed by slot 3 must not lock on the first slot-3 frame.
    eng3.step_observed(FrameObservation {
        frame: &marked_slot2,
        now_ms: 720,
        frame_seq: 5,
        source: FrameSource::Live,
    });
    eng3.step_observed(FrameObservation {
        frame: &marked_slot3,
        now_ms: 740,
        frame_seq: 6,
        source: FrameSource::Live,
    });
    assert_eq!(eng3.phase(), Phase::LockingTarget);
    eng3.step_observed(FrameObservation {
        frame: &marked_slot3,
        now_ms: 760,
        frame_seq: 7,
        source: FrameSource::Live,
    });
    assert_eq!(eng3.phase(), Phase::TrackingShuffle);
    assert_eq!(eng3.target_slot(), Some(3));
}

#[test]
fn p0_confirm_position_consistency_partial_occlusion_reappear_and_observe_only_exit() {
    let cfg = base_scene_cfg(0xB100_0006);
    let mut rng = Rng::new(cfg.seed);
    let (confirm_a, (cx, _)) = render_confirm_dialog(&cfg, &mut rng);
    let mut shifted_cfg = cfg;
    shifted_cfg.popup_x += 40;
    let (confirm_shifted, (cx2, _)) = render_confirm_dialog(&shifted_cfg, &mut rng);
    assert!(cx.abs_diff(cx2) > CONFIRM_POS_TOLERANCE_PX);

    // 1. Cross-frame position jump must reset confirm_hits instead of firing ClickConfirm.
    let mut eng = MushroomEngine::new();
    eng.phase = Phase::WaitingConfirm;
    assert_eq!(eng.step(&confirm_a, 100), EngineAction::None);
    assert_eq!(
        eng.step(&confirm_shifted, 100),
        EngineAction::None,
        "confirm button jumping >18px between frames must not emit ClickConfirm"
    );
    assert!(matches!(
        eng.step(&confirm_shifted, 100),
        EngineAction::ClickConfirm { .. }
    ));

    // 2. Observe-only confirm: partial occlusion & capture failure do not mark completed;
    // confirm reappearing resets vanish streak; clear absence records ObserveCompleted (NOT completed_runs).
    eng.report_observe_only();
    let mut partial_occ = RgbaImage::from_pixel(cfg.frame_w, cfg.frame_h, Rgba([40, 44, 52, 255]));
    for y in (cfg.frame_h * 32 / 100)..(cfg.frame_h * 60 / 100) {
        for x in (cfg.frame_w * 25 / 100)..(cfg.frame_w * 75 / 100) {
            partial_occ.put_pixel(x, y, Rgba([0, 0, 0, 0]));
        }
    }
    let t0 = eng.last_now_ms.unwrap_or(0);
    eng.step_observed(FrameObservation {
        frame: &partial_occ,
        now_ms: t0 + 180,
        frame_seq: 100,
        source: FrameSource::Live,
    });
    eng.step_observed(FrameObservation {
        frame: &partial_occ,
        now_ms: t0 + 360,
        frame_seq: 101,
        source: FrameSource::Live,
    });
    eng.report_capture_failure(t0 + 540);
    assert_eq!(eng.phase(), Phase::WaitingConfirm);
    assert_eq!(eng.completed_runs(), 0);
    assert_eq!(eng.observed_completions(), 0);

    // 1 clear blank frame then confirm reappears -> must not finish.
    let blank = RgbaImage::from_pixel(cfg.frame_w, cfg.frame_h, Rgba([40, 44, 52, 255]));
    eng.step_observed(FrameObservation {
        frame: &blank,
        now_ms: t0 + 720,
        frame_seq: 102,
        source: FrameSource::Live,
    });
    eng.step_observed(FrameObservation {
        frame: &confirm_shifted,
        now_ms: t0 + 900,
        frame_seq: 103,
        source: FrameSource::Live,
    });
    assert_eq!(eng.phase(), Phase::WaitingConfirm);

    // 2 consecutive fresh clear blank frames -> ObserveCompleted, completed_runs stays 0.
    eng.step_observed(FrameObservation {
        frame: &blank,
        now_ms: t0 + 1_080,
        frame_seq: 104,
        source: FrameSource::Live,
    });
    eng.step_observed(FrameObservation {
        frame: &blank,
        now_ms: t0 + 1_260,
        frame_seq: 105,
        source: FrameSource::Live,
    });
    assert_eq!(eng.phase(), Phase::WaitingPopup);
    assert_eq!(eng.completed_runs(), 0);
    assert_eq!(eng.observed_completions(), 1);
    assert_eq!(
        eng.last_end_reason(),
        Some(SessionEndReason::ObserveCompleted)
    );
}

#[test]
fn p0_tracking_mid_shuffle_close_and_occlusion_never_emit_click_and_exit_bounded() {
    let cfg = base_scene_cfg(0xB100_0007);
    let rest_xs = tracker::canonical_slot_xs();
    let rest_y = 0.52f32;
    let rest_pos: [(f32, f32); 4] = std::array::from_fn(|s| (rest_xs[s], rest_y));
    let backdrop0 = render_popup_backdrop(&cfg, 0);

    let drive_into_mid_shuffle = |seed_offset: u32| {
        let mut rng = Rng::new(cfg.seed + seed_offset);
        let mut eng = MushroomEngine::new();
        for _ in 0..4 {
            let f = render_popup_frame_on(
                &backdrop0,
                &cfg,
                &rest_pos,
                None,
                Some(cfg.initial_slot),
                &mut rng,
            );
            assert_eq!(eng.step(&f, cfg.dt_ms), EngineAction::None);
        }
        assert_eq!(eng.phase(), Phase::TrackingShuffle);
        // Advance partway through a swap so `in_motion == true` and `motion_frames >= 3`.
        let mut pos = rest_pos;
        for st in 1..=8u32 {
            let u = st as f32 / 12.0;
            let ease = u * u * (3.0 - 2.0 * u);
            let arc = (u * std::f32::consts::PI).sin() * cfg.arc_height_frac;
            let mut next = rest_pos;
            next[1] = (rest_xs[1] + (rest_xs[2] - rest_xs[1]) * ease, rest_y - arc);
            next[2] = (rest_xs[2] + (rest_xs[1] - rest_xs[2]) * ease, rest_y + arc);
            let f = render_popup_frame_on(&backdrop0, &cfg, &next, Some(&pos), None, &mut rng);
            assert_eq!(eng.step(&f, cfg.dt_ms), EngineAction::None);
            pos = next;
        }
        (eng, pos, rng)
    };

    // 1. Popup closes mid-shuffle -> never emits ClickDigit, exits cleanly on PopupClosed within 3 fresh frames.
    let (mut eng_close, _, _) = drive_into_mid_shuffle(0);
    let blank = RgbaImage::from_pixel(cfg.frame_w, cfg.frame_h, Rgba([40, 44, 52, 255]));
    let mut t = eng_close.last_now_ms.unwrap_or(0);
    for i in 1..=3u64 {
        t += 25;
        assert_eq!(
            eng_close.step_observed(FrameObservation {
                frame: &blank,
                now_ms: t,
                frame_seq: 50_000 + i,
                source: FrameSource::Live,
            }),
            EngineAction::None,
            "mid-shuffle popup closure must never emit ClickDigit"
        );
    }
    assert_eq!(eng_close.phase(), Phase::WaitingPopup);
    assert_eq!(
        eng_close.last_end_reason(),
        Some(SessionEndReason::PopupClosed)
    );

    // 2. Occluded (alpha=0) frames mid-shuffle -> never mutate tracker frames/motion or emit ClickDigit;
    // brief occlusion preserves tracking, sustained occlusion exits on OccludedTimeout.
    let (mut eng_occ, _, _) = drive_into_mid_shuffle(1);
    let (_, _, _, _, motion_before, frames_before) =
        eng_occ.target_motion_detail().expect("tracker active");
    let occluded = RgbaImage::from_pixel(cfg.frame_w, cfg.frame_h, Rgba([0, 0, 0, 0]));
    let t0 = eng_occ.last_now_ms.unwrap_or(0);
    for i in 1..=10u64 {
        assert_eq!(
            eng_occ.step_observed(FrameObservation {
                frame: &occluded,
                now_ms: t0 + i * 200,
                frame_seq: 60_000 + i,
                source: FrameSource::Live,
            }),
            EngineAction::None,
            "occluded frames must never emit ClickDigit"
        );
    }
    assert_eq!(eng_occ.phase(), Phase::TrackingShuffle);
    let (_, _, _, _, motion_after, frames_after) = eng_occ
        .target_motion_detail()
        .expect("tracker still active during brief occlusion");
    assert_eq!(
        frames_after, frames_before,
        "occluded frames must not advance tracker round_frames"
    );
    assert_eq!(
        motion_after, motion_before,
        "occluded frames must not alter tracker motion state"
    );

    // Crossing OCCLUDED_TIMEOUT_MS exits cleanly with OccludedTimeout.
    assert_eq!(
        eng_occ.step_observed(FrameObservation {
            frame: &occluded,
            now_ms: t0 + 200 + OCCLUDED_TIMEOUT_MS + 50,
            frame_seq: 60_099,
            source: FrameSource::Live,
        }),
        EngineAction::None
    );
    assert_eq!(eng_occ.phase(), Phase::WaitingPopup);
    assert_eq!(
        eng_occ.last_end_reason(),
        Some(SessionEndReason::OccludedTimeout)
    );
}

#[test]
fn p0_auto_confirm_pending_bounded_timeout_for_repeat_frames_alternating_occlusion_and_brief_miss()
{
    let cfg = base_scene_cfg(0xB100_0008);
    let mut rng = Rng::new(cfg.seed);
    let (confirm_img, _) = render_confirm_dialog(&cfg, &mut rng);
    let blank = RgbaImage::from_pixel(cfg.frame_w, cfg.frame_h, Rgba([40, 44, 52, 255]));
    let occluded = RgbaImage::from_pixel(cfg.frame_w, cfg.frame_h, Rgba([0, 0, 0, 0]));

    let enter_auto_confirm_pending = || {
        let mut eng = MushroomEngine::new();
        eng.phase = Phase::WaitingConfirm;
        eng.round_records = (1..=4)
            .map(|r| RoundRecord {
                round: r,
                predicted_slot: 1,
                accept: RoundAcceptKind::AutoVerified,
            })
            .collect();
        assert_eq!(eng.step(&confirm_img, 100), EngineAction::None);
        assert!(matches!(
            eng.step(&confirm_img, 100),
            EngineAction::ClickConfirm { .. }
        ));
        eng.report_click_result(true);
        eng
    };

    // 1. Brief miss (1 clear frame) before deadline stays pending; reappear then 2 clear vanish frames completes.
    let mut eng_brief = enter_auto_confirm_pending();
    let t0 = eng_brief.last_now_ms.unwrap_or(0);
    assert_eq!(
        eng_brief.step_observed(FrameObservation {
            frame: &blank,
            now_ms: t0 + 100,
            frame_seq: 70_001,
            source: FrameSource::Live,
        }),
        EngineAction::None
    );
    assert_eq!(eng_brief.phase(), Phase::WaitingConfirm);
    assert!(eng_brief.pending_confirm.is_some());
    assert_eq!(eng_brief.completed_runs(), 0);
    // Confirm reappears -> resets vanish streak, stays pending without blind click before verify timeout.
    assert_eq!(
        eng_brief.step_observed(FrameObservation {
            frame: &confirm_img,
            now_ms: t0 + 200,
            frame_seq: 70_002,
            source: FrameSource::Live,
        }),
        EngineAction::None
    );
    // Now 2 consecutive fresh clear blank frames -> ConfirmCompleted.
    assert_eq!(
        eng_brief.step_observed(FrameObservation {
            frame: &blank,
            now_ms: t0 + 300,
            frame_seq: 70_003,
            source: FrameSource::Live,
        }),
        EngineAction::None
    );
    assert_eq!(
        eng_brief.step_observed(FrameObservation {
            frame: &blank,
            now_ms: t0 + 400,
            frame_seq: 70_004,
            source: FrameSource::Live,
        }),
        EngineAction::None
    );
    assert_eq!(eng_brief.phase(), Phase::WaitingPopup);
    assert_eq!(eng_brief.completed_runs(), 1);
    assert_eq!(
        eng_brief.last_end_reason(),
        Some(SessionEndReason::ConfirmCompleted)
    );

    // 2. Repeated same frame_seq with clear blank frames must not hang forever -> ConfirmTimeout without retry.
    let mut eng_rep = enter_auto_confirm_pending();
    let t_rep = eng_rep.last_now_ms.unwrap_or(0);
    assert_eq!(
        eng_rep.step_observed(FrameObservation {
            frame: &blank,
            now_ms: t_rep + 1_000,
            frame_seq: 80_001,
            source: FrameSource::SharedCache,
        }),
        EngineAction::None
    );
    assert_eq!(eng_rep.phase(), Phase::WaitingConfirm);
    assert_eq!(
        eng_rep.step_observed(FrameObservation {
            frame: &blank,
            now_ms: t_rep + CONFIRM_WAIT_TIMEOUT_MS + 100,
            frame_seq: 80_001,
            source: FrameSource::SharedCache,
        }),
        EngineAction::None
    );
    assert_eq!(eng_rep.phase(), Phase::WaitingPopup);
    assert_eq!(eng_rep.completed_runs(), 0);
    assert_eq!(
        eng_rep.last_end_reason(),
        Some(SessionEndReason::ConfirmTimeout)
    );

    // 3. Alternating occluded and single clear blank frames must neither mark completed nor hang -> ConfirmTimeout.
    let mut eng_alt = enter_auto_confirm_pending();
    let t_alt = eng_alt.last_now_ms.unwrap_or(0);
    for step in 1..=25u64 {
        let frame = if step % 2 == 1 { &occluded } else { &blank };
        let act = eng_alt.step_observed(FrameObservation {
            frame,
            now_ms: t_alt + step * 500,
            frame_seq: 90_000 + step,
            source: FrameSource::Live,
        });
        assert_eq!(
            act,
            EngineAction::None,
            "must not blind-retry during absent/occluded confirm"
        );
        if eng_alt.phase() == Phase::WaitingPopup {
            break;
        }
    }
    assert_eq!(eng_alt.phase(), Phase::WaitingPopup);
    assert_eq!(eng_alt.completed_runs(), 0);
    assert_eq!(
        eng_alt.last_end_reason(),
        Some(SessionEndReason::ConfirmTimeout)
    );

    // 4. Sustained full occlusion exits on OccludedTimeout and never marks completed.
    let mut eng_occ = enter_auto_confirm_pending();
    let t_occ = eng_occ.last_now_ms.unwrap_or(0);
    assert_eq!(
        eng_occ.step_observed(FrameObservation {
            frame: &occluded,
            now_ms: t_occ + 500,
            frame_seq: 95_001,
            source: FrameSource::Live,
        }),
        EngineAction::None
    );
    assert_eq!(
        eng_occ.step_observed(FrameObservation {
            frame: &occluded,
            now_ms: t_occ + 500 + OCCLUDED_TIMEOUT_MS + 50,
            frame_seq: 95_002,
            source: FrameSource::Live,
        }),
        EngineAction::None
    );
    assert_eq!(eng_occ.phase(), Phase::WaitingPopup);
    assert_eq!(eng_occ.completed_runs(), 0);
    assert_eq!(
        eng_occ.last_end_reason(),
        Some(SessionEndReason::OccludedTimeout)
    );

    // 5. Confirm button remains visible (not dismissed) -> exhausts retries and exits ClickRetriesExhausted.
    let mut eng_stuck = enter_auto_confirm_pending();
    let mut ts = eng_stuck.last_now_ms.unwrap_or(0);
    let mut seq = 98_000u64;
    let mut retry_clicks = 0u32;
    for _ in 0..40 {
        // Keep sampling the visible dialog between retry deadlines.
        ts += CONFIRM_ACTIVE_POLL.as_millis() as u64;
        seq += 1;
        let act = eng_stuck.step_observed(FrameObservation {
            frame: &confirm_img,
            now_ms: ts,
            frame_seq: seq,
            source: FrameSource::Live,
        });
        if matches!(act, EngineAction::ClickConfirm { .. }) {
            retry_clicks += 1;
            eng_stuck.report_click_result(true);
        }
        if eng_stuck.phase() == Phase::WaitingPopup {
            break;
        }
    }
    assert_eq!(retry_clicks, u32::from(MAX_CLICK_RETRIES - 1));
    assert_eq!(eng_stuck.phase(), Phase::WaitingPopup);
    assert_eq!(eng_stuck.completed_runs(), 0);
    assert_eq!(
        eng_stuck.last_end_reason(),
        Some(SessionEndReason::ClickRetriesExhausted)
    );
}

#[test]
fn p0_tracker_settle_clears_stillness_on_missing_slot_or_predicted_target() {
    let cfg = base_scene_cfg(0xB200_0001);
    let mut rng = Rng::new(cfg.seed);
    let rest_xs = tracker::canonical_slot_xs();
    let rest_y = 0.52f32;
    let rest_pos: [(f32, f32); 4] = std::array::from_fn(|s| (rest_xs[s], rest_y));
    let backdrop0 = render_popup_backdrop(&cfg, 0);
    let f_rest = render_popup_frame_on(&backdrop0, &cfg, &rest_pos, None, Some(2), &mut rng);
    let rect = locate_popup(&f_rest).expect("popup located");

    let mut tr = tracker::MushroomTracker::new(&f_rest, rect, 2);
    // Simulate active motion that has already accumulated 160ms of stillness near rest.
    tr.in_motion = true;
    tr.motion_frames = 10;
    tr.still_ms = 160;

    // Mask out slot 2 (the target mushroom) with flat stage color so target has no fresh peak
    // and must rely on prediction (`occluded_ms > 0`).
    let mut missing_target = f_rest.clone();
    let mx = rect.x + (rect.w as f32 * rest_xs[1]).round() as u32;
    let my = rect.y + (rect.h as f32 * rest_y).round() as u32;
    fill_rect(
        &mut missing_target,
        mx.saturating_sub(42) as i32,
        my.saturating_sub(48) as i32,
        84,
        96,
        [235, 238, 240],
    );

    let ev_miss = tr.update(&missing_target, rect, 30);
    assert!(
        !matches!(ev_miss, tracker::TrackEvent::Settled { .. }),
        "missing/predicted target must never emit Settled"
    );
    assert_eq!(
        tr.still_ms, 0,
        "missing slot or predicted target must clear continuous stillness evidence"
    );

    // First recovered frame with all 4 slots visible must NOT immediately emit Settled.
    let ev_rec1 = tr.update(&f_rest, rect, 30);
    assert!(
        !matches!(ev_rec1, tracker::TrackEvent::Settled { .. }),
        "first recovered frame must not immediately emit Settled"
    );
    assert!(
        tr.still_ms <= 30,
        "still_ms must restart from 0 after recovery, got {}",
        tr.still_ms
    );

    // After continuous visible stillness reaches >= 180ms, Settled fires cleanly.
    let mut settled = None;
    for _ in 0..10 {
        if let tracker::TrackEvent::Settled {
            target_slot,
            all_slots,
        } = tr.update(&f_rest, rect, 30)
        {
            settled = Some((target_slot, all_slots));
            break;
        }
    }
    let (slot, all_slots) =
        settled.expect("continuous 4-slot visible stillness should eventually settle");
    assert_eq!(slot, 2);
    let mut sorted = all_slots;
    sorted.sort_unstable();
    assert_eq!(sorted, [1, 2, 3, 4]);
}

#[test]
fn p0_engine_clears_stillness_on_occlusion_structure_loss_capture_failure_and_long_gap() {
    let cfg = base_scene_cfg(0xB200_0002);
    let rest_xs = tracker::canonical_slot_xs();
    let rest_y = 0.52f32;
    let rest_pos: [(f32, f32); 4] = std::array::from_fn(|s| (rest_xs[s], rest_y));
    let backdrop0 = render_popup_backdrop(&cfg, 0);
    let blank = RgbaImage::from_pixel(cfg.frame_w, cfg.frame_h, Rgba([40, 44, 52, 255]));
    let occluded = RgbaImage::from_pixel(cfg.frame_w, cfg.frame_h, Rgba([0, 0, 0, 0]));

    let drive_near_settle = |seed_offset: u32| {
        let mut rng = Rng::new(cfg.seed + seed_offset);
        let mut eng = MushroomEngine::new();
        for _ in 0..4 {
            let f = render_popup_frame_on(
                &backdrop0,
                &cfg,
                &rest_pos,
                None,
                Some(cfg.initial_slot),
                &mut rng,
            );
            assert_eq!(eng.step(&f, cfg.dt_ms), EngineAction::None);
        }
        assert_eq!(eng.phase(), Phase::TrackingShuffle);
        // Complete 1 swap so tracker is in motion and arrives at rest.
        let mut pos = rest_pos;
        for st in 1..=12u32 {
            let u = st as f32 / 12.0;
            let ease = u * u * (3.0 - 2.0 * u);
            let arc = (u * std::f32::consts::PI).sin() * cfg.arc_height_frac;
            let mut next = rest_pos;
            next[1] = (rest_xs[1] + (rest_xs[2] - rest_xs[1]) * ease, rest_y - arc);
            next[2] = (rest_xs[2] + (rest_xs[1] - rest_xs[2]) * ease, rest_y + arc);
            let f = render_popup_frame_on(&backdrop0, &cfg, &next, Some(&pos), None, &mut rng);
            assert_eq!(eng.step(&f, cfg.dt_ms), EngineAction::None);
            pos = next;
        }
        pos[1] = (rest_xs[2], rest_y);
        pos[2] = (rest_xs[1], rest_y);
        // Feed resting frames until still_ms is close to settling (>= 125ms, < 180ms).
        let f_rest = render_popup_frame_on(&backdrop0, &cfg, &pos, None, None, &mut rng);
        for _ in 0..10 {
            if eng.tracker.as_ref().is_some_and(|t| t.still_ms >= 125) {
                break;
            }
            assert_eq!(eng.step(&f_rest, cfg.dt_ms), EngineAction::None);
        }
        let before = eng.tracker.as_ref().expect("tracker active").still_ms;
        assert!(
            (125..180).contains(&before),
            "expected near-settle still_ms, got {before}"
        );
        (eng, f_rest)
    };

    // A stable layout can precede the enabled button by a few frames.
    // Settling must not consume the movement while choices are disabled.
    let (mut early, enabled) = drive_near_settle(4);
    let mut delayed = enabled.clone();
    let gray = render_score(&cfg, &[], false);
    let rect = early.popup_rect().unwrap();
    let from = ((rect.y + rect.h * 81 / 100) * cfg.frame_w * 4) as usize;
    delayed.as_mut()[from..].copy_from_slice(&gray.as_raw()[from..]);
    assert_eq!(
        vision::popup_button_state(&delayed, rect),
        vision::ButtonState::DisabledGray
    );
    for _ in 0..5 {
        assert_eq!(early.step(&delayed, 25), EngineAction::None);
    }
    assert!(matches!(
        early.step(&enabled, 25),
        EngineAction::ClickDigit { slot: 3, .. }
    ));

    // 1. Occlusion interrupts stillness -> first recovered frame must not settle immediately.
    let (mut eng_occ, f_rest1) = drive_near_settle(0);
    let t0 = eng_occ.last_now_ms.unwrap_or(0);
    assert_eq!(
        eng_occ.step_observed(FrameObservation {
            frame: &occluded,
            now_ms: t0 + 25,
            frame_seq: 100_001,
            source: FrameSource::Live,
        }),
        EngineAction::None
    );
    assert_eq!(eng_occ.tracker.as_ref().unwrap().still_ms, 0);
    assert_eq!(
        eng_occ.step_observed(FrameObservation {
            frame: &f_rest1,
            now_ms: t0 + 50,
            frame_seq: 100_002,
            source: FrameSource::Live,
        }),
        EngineAction::None,
        "first recovered frame after occlusion must not emit ClickDigit"
    );
    assert!(eng_occ.tracker.as_ref().unwrap().still_ms <= 50);

    // 2. Single-frame structure loss interrupts stillness -> first recovered frame must not settle.
    let (mut eng_struct, f_rest2) = drive_near_settle(1);
    let t1 = eng_struct.last_now_ms.unwrap_or(0);
    assert_eq!(
        eng_struct.step_observed(FrameObservation {
            frame: &blank,
            now_ms: t1 + 25,
            frame_seq: 101_001,
            source: FrameSource::Live,
        }),
        EngineAction::None
    );
    assert_eq!(eng_struct.tracker.as_ref().unwrap().still_ms, 0);
    assert_eq!(
        eng_struct.step_observed(FrameObservation {
            frame: &f_rest2,
            now_ms: t1 + 50,
            frame_seq: 101_002,
            source: FrameSource::Live,
        }),
        EngineAction::None,
        "first recovered frame after structure loss must not emit ClickDigit"
    );
    assert!(eng_struct.tracker.as_ref().unwrap().still_ms <= 50);

    // 3. Capture failure interrupts stillness -> first recovered frame must not settle.
    let (mut eng_cap, f_rest3) = drive_near_settle(2);
    let t2 = eng_cap.last_now_ms.unwrap_or(0);
    eng_cap.report_capture_failure(t2 + 25);
    assert_eq!(eng_cap.tracker.as_ref().unwrap().still_ms, 0);
    assert_eq!(
        eng_cap.step_observed(FrameObservation {
            frame: &f_rest3,
            now_ms: t2 + 50,
            frame_seq: 102_002,
            source: FrameSource::Live,
        }),
        EngineAction::None,
        "first recovered frame after capture failure must not emit ClickDigit"
    );
    assert!(eng_cap.tracker.as_ref().unwrap().still_ms <= 50);

    // 4. Same frame_seq does not double-count stillness; long sampling gap (>250ms) clears stillness.
    let (mut eng_gap, f_rest4) = drive_near_settle(3);
    let t3 = eng_gap.last_now_ms.unwrap_or(0);
    let seq3 = eng_gap.last_frame_seq.unwrap_or(1);
    let still_before_dup = eng_gap.tracker.as_ref().unwrap().still_ms;
    assert_eq!(
        eng_gap.step_observed(FrameObservation {
            frame: &f_rest4,
            now_ms: t3 + 25,
            frame_seq: seq3,
            source: FrameSource::Live,
        }),
        EngineAction::None
    );
    assert_eq!(
        eng_gap.tracker.as_ref().unwrap().still_ms,
        still_before_dup,
        "duplicate frame_seq must not advance stillness"
    );
    assert_eq!(
        eng_gap.step_observed(FrameObservation {
            frame: &f_rest4,
            now_ms: t3 + MAX_STILL_CONTINUITY_GAP_MS + 60,
            frame_seq: seq3 + 1,
            source: FrameSource::Live,
        }),
        EngineAction::None,
        "long sampling gap must invalidate prior stillness and not settle immediately"
    );
    assert!(eng_gap.tracker.as_ref().unwrap().still_ms < 180);

    // Continuous fresh resting frames thereafter still settle cleanly and emit ClickDigit.
    let mut ts = eng_gap.last_now_ms.unwrap_or(0);
    let mut seq = eng_gap.last_frame_seq.unwrap_or(0);
    let mut emitted = None;
    for _ in 0..10 {
        ts += 25;
        seq += 1;
        let act = eng_gap.step_observed(FrameObservation {
            frame: &f_rest4,
            now_ms: ts,
            frame_seq: seq,
            source: FrameSource::Live,
        });
        if act != EngineAction::None {
            emitted = Some(act);
            break;
        }
    }
    assert!(matches!(
        emitted,
        Some(EngineAction::ClickDigit {
            round: 1,
            slot: 3,
            ..
        })
    ));
}

#[test]
fn p0_recovery_frame_contributes_zero_stillness_and_requires_full_180ms() {
    let mut cfg = base_scene_cfg(0xB200_0940);
    cfg.initial_slot = 2;
    cfg.dt_ms = 16;
    let mut rng = Rng::new(cfg.seed);
    let backdrop = render_popup_backdrop(&cfg, 0);
    let rest_xs = tracker::canonical_slot_xs();
    let rest_y = 0.52f32;
    let rest_pos: [(f32, f32); 4] = std::array::from_fn(|s| (rest_xs[s], rest_y));
    let occluded_frame = RgbaImage::from_pixel(cfg.frame_w, cfg.frame_h, Rgba([0, 0, 0, 0]));

    let mut eng = MushroomEngine::new();
    for _ in 0..4 {
        let f = render_popup_frame_on(
            &backdrop,
            &cfg,
            &rest_pos,
            None,
            Some(cfg.initial_slot),
            &mut rng,
        );
        assert_eq!(eng.step(&f, cfg.dt_ms), EngineAction::None);
    }
    assert_eq!(eng.phase(), Phase::TrackingShuffle);

    // Complete one clean swap (slot 2 <-> slot 3) so `in_motion == true` and `motion_frames >= 3`.
    let mut pos = rest_pos;
    for st in 1..=12u32 {
        let u = st as f32 / 12.0;
        let ease = u * u * (3.0 - 2.0 * u);
        let arc = (u * std::f32::consts::PI).sin() * cfg.arc_height_frac;
        let mut next = rest_pos;
        next[1] = (rest_xs[1] + (rest_xs[2] - rest_xs[1]) * ease, rest_y - arc);
        next[2] = (rest_xs[2] + (rest_xs[1] - rest_xs[2]) * ease, rest_y + arc);
        let f = render_popup_frame_on(&backdrop, &cfg, &next, Some(&pos), None, &mut rng);
        assert_eq!(eng.step(&f, cfg.dt_ms), EngineAction::None);
        pos = next;
    }
    pos[1] = (rest_xs[2], rest_y);
    pos[2] = (rest_xs[1], rest_y);
    let rest_frame = render_popup_frame_on(&backdrop, &cfg, &pos, None, None, &mut rng);

    // Build partial stillness (~96..160 ms, below 180 ms).
    for _ in 0..10 {
        if eng.tracker.as_ref().is_some_and(|t| t.still_ms >= 96) {
            break;
        }
        assert_eq!(eng.step(&rest_frame, cfg.dt_ms), EngineAction::None);
    }
    assert!(
        eng.tracker.as_ref().unwrap().still_ms >= 96,
        "expected partial stillness before interruption"
    );

    let mut now = eng.last_now_ms.unwrap_or(1000);
    let mut seq = eng.last_frame_seq.unwrap_or(100);

    // Insert a 200 ms occlusion interruption.
    now += 200;
    seq += 1;
    assert_eq!(
        eng.step_observed(FrameObservation {
            frame: &occluded_frame,
            now_ms: now,
            frame_seq: seq,
            source: FrameSource::Live,
        }),
        EngineAction::None
    );
    assert_eq!(eng.tracker.as_ref().unwrap().still_ms, 0);

    // First recovered frame arrives 120 ms later: must contribute 0 ms to stillness (not 120 ms!).
    now += 120;
    seq += 1;
    assert_eq!(
        eng.step_observed(FrameObservation {
            frame: &rest_frame,
            now_ms: now,
            frame_seq: seq,
            source: FrameSource::Live,
        }),
        EngineAction::None
    );
    assert_eq!(
        eng.tracker.as_ref().unwrap().still_ms,
        0,
        "recovery frame must establish a 0 ms baseline rather than crediting gap dt"
    );

    // 11 consecutive 16 ms frames = 176 ms (< 180 ms) must NOT settle yet.
    for step in 1..=11 {
        now += 16;
        seq += 1;
        let act = eng.step_observed(FrameObservation {
            frame: &rest_frame,
            now_ms: now,
            frame_seq: seq,
            source: FrameSource::Live,
        });
        assert_eq!(
            act,
            EngineAction::None,
            "must not settle early at {} ms (step {step})",
            step * 16
        );
    }
    assert_eq!(eng.tracker.as_ref().unwrap().still_ms, 176);

    // 12th 16 ms frame reaches 192 ms >= 180 ms and settles cleanly.
    now += 16;
    seq += 1;
    let settled = eng.step_observed(FrameObservation {
        frame: &rest_frame,
        now_ms: now,
        frame_seq: seq,
        source: FrameSource::Live,
    });
    assert!(
        matches!(
            settled,
            EngineAction::ClickDigit {
                round: 1,
                slot: 3,
                ..
            }
        ),
        "expected ClickDigit after full 180 ms continuous post-recovery stillness, got {settled:?}"
    );
}

#[test]
fn p0_locate_popup_multi_candidate_prefers_valid_popup_and_rejects_spotlight_confirm_fp() {
    // Build a frame with a valid popup PLUS a high-contrast 4-dark-box distractor above it
    // (without stage floor or 4 buttons). Multi-candidate selection must reject the distractor
    // and still locate the real popup accurately.
    let mut cfg = base_scene_cfg(0xB200_0950);
    cfg.frame_w = 1040;
    cfg.frame_h = 740;
    cfg.popup_w = 560;
    cfg.popup_h = (560.0 / vision::POPUP_ASPECT).round() as u32;
    cfg.popup_x = 240;
    cfg.popup_y = 220;
    let mut rng = Rng::new(cfg.seed);
    let mut frame = render_popup_backdrop(&cfg, 0);

    // Paint 4 crisp black distractor boxes near top-center (y=30..64) with white gaps so they
    // score very high on dark-well contrast alone.
    fill_rect(&mut frame, 390, 24, 260, 48, [235, 238, 244]);
    for i in 0..4 {
        let bx = 408 + i * 58;
        fill_rect(&mut frame, bx, 30, 44, 38, [8, 8, 12]);
    }

    let located =
        locate_popup(&frame).expect("must locate real popup despite upper dark-box distractor");
    assert!(
        (located.y as i32 - cfg.popup_y as i32).abs() <= 24,
        "expected real popup near y={}, got {located:?}",
        cfg.popup_y
    );
    for slot in 1..=4u8 {
        let (bx, by) = located.button_center(slot);
        let exp_x = cfg.popup_x
            + ((cfg.popup_w as f32) * vision::SLOT_NORM_XS[(slot - 1) as usize]).round() as u32;
        let exp_y = cfg.popup_y + ((cfg.popup_h as f32) * vision::BUTTON_NORM_Y).round() as u32;
        assert!(
            bx.abs_diff(exp_x) <= 22 && by.abs_diff(exp_y) <= 18,
            "slot {slot} button_center=({bx},{by}) drifted from ({exp_x},{exp_y})"
        );
    }

    // A green spotlight patch on a dark stage (without a light dialog body) must NOT trigger
    // `detect_confirm_button`.
    let mut spotlight_frame = RgbaImage::from_pixel(640, 480, Rgba([42, 46, 58, 255]));
    fill_rect(&mut spotlight_frame, 230, 260, 120, 40, [85, 185, 95]);
    assert_eq!(
        detect_confirm_button(&spotlight_frame),
        None,
        "green patch without dialog surface must not trigger confirm detector"
    );

    // Real synthetic confirm dialog with light card + green button still detects accurately.
    let (confirm_img, exp_btn) = render_confirm_dialog(&cfg, &mut rng);
    let det =
        detect_confirm_button(&confirm_img).expect("synthetic confirm button must be detected");
    assert!(
        det.0.abs_diff(exp_btn.0) <= 16 && det.1.abs_diff(exp_btn.1) <= 16,
        "confirm button center {det:?} drifted from {exp_btn:?}"
    );
}

#[test]
#[ignore = "offline read-only replay over locally extracted MP4 frames; never touches desktop"]
fn real_video_offline_replay_audit() {
    use std::path::PathBuf;
    use std::time::Instant;

    let base_dir = std::env::var("AUTOKEY_MUSHROOM_REPLAY_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir().join("mushroom_replay_audit"));

    struct ManifestEntry {
        idx: u32,
        ts_ms: u64,
        path: PathBuf,
    }

    let load_manifest = |sub: &str| -> Vec<ManifestEntry> {
        let dir = base_dir.join(sub);
        let manifest_path = dir.join("manifest.csv");
        let content = std::fs::read_to_string(&manifest_path)
            .unwrap_or_else(|e| panic!("missing {}: {e}", manifest_path.display()));
        content
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|line| {
                let mut it = line.split(',');
                let fname = it.next().expect("fname");
                let idx: u32 = it.next().expect("idx").parse().expect("idx u32");
                let ts_ms: u64 = it.next().expect("ts").parse().expect("ts u64");
                let p = PathBuf::from(fname);
                let path = if p.is_absolute() { p } else { dir.join(p) };
                ManifestEntry { idx, ts_ms, path }
            })
            .collect()
    };

    struct ReplayState {
        label: &'static str,
        seed_slot: Option<u8>,
        observe_only: bool,
        seeded: bool,
        eng: MushroomEngine,
        settled_events: Vec<(u32, u64, u8, u8, u32, u32, [u32; 4])>,
        lock_event: Option<(u32, u64, u8, Option<&'static str>)>,
        max_target_occ_ms: u32,
        max_any_occ_ms: u32,
        occ_frames_target: u32,
        total_step_us: u128,
        step_count: u64,
        prev_phase: Phase,
        segment_slot: Option<u8>,
    }

    impl ReplayState {
        fn new(label: &'static str, seed_slot: Option<u8>) -> Self {
            let eng = MushroomEngine::new();
            let prev_phase = eng.phase();
            Self {
                label,
                seed_slot,
                observe_only: false,
                seeded: false,
                eng,
                settled_events: Vec::new(),
                lock_event: None,
                max_target_occ_ms: 0,
                max_any_occ_ms: 0,
                occ_frames_target: 0,
                total_step_us: 0,
                step_count: 0,
                prev_phase,
                segment_slot: None,
            }
        }

        fn feed(&mut self, idx: u32, ts_ms: u64, img: &RgbaImage) {
            if let Some(slot) = self.seed_slot {
                if !self.seeded {
                    if let Some(rect) = locate_popup(img) {
                        self.eng.popup_rect = Some(rect);
                        self.eng.popup_frame_dims = Some(img.dimensions());
                        self.eng.popup_hits = POPUP_DEBOUNCE_FRAMES;
                        self.eng.phase = Phase::TrackingShuffle;
                        self.eng.tracker = Some(tracker::MushroomTracker::new(img, rect, slot));
                        let (filled, score) = vision::current_score(img, rect).unwrap();
                        assert!(filled < 4);
                        self.eng.round_index = filled;
                        self.eng.score = score;
                        self.eng.last_now_ms = Some(ts_ms);
                        self.eng.last_frame_seq = Some(u64::from(idx) + 1);
                        self.seeded = true;
                        eprintln!(
                            "[{}] seeded initial slot={slot} at f={idx} ({ts_ms}ms) rect={rect:?}",
                            self.label
                        );
                        return;
                    }
                }
            }
            let t0 = Instant::now();
            let act = self.eng.step_observed(FrameObservation {
                frame: img,
                now_ms: ts_ms,
                frame_seq: self.step_count + 1 + u64::from(self.seeded),
                source: FrameSource::Live,
            });
            self.total_step_us += t0.elapsed().as_micros();
            self.step_count += 1;
            if let Some(tracker) = self.eng.tracker.as_mut() {
                if let Some(segment) = tracker.take_slot_segment() {
                    assert!(tracker.take_slot_segment().is_none());
                    let mut slots = segment.slots;
                    slots.sort_unstable();
                    assert_eq!(slots, [1, 2, 3, 4]);
                    assert_eq!(segment.to, tracker.target_slot());
                    assert_eq!(segment.from, self.segment_slot.unwrap_or(3));
                    assert!(segment.trusted, "{segment:?}");
                    self.segment_slot = Some(segment.to);
                    if self.label == "mogu_full_auto" {
                        eprintln!(
                            "segment f={idx} round={} {segment:?}",
                            self.eng.round_index + 1
                        );
                    }
                }
            }

            if self.prev_phase != Phase::TrackingShuffle
                && self.eng.phase() == Phase::TrackingShuffle
                && self.lock_event.is_none()
            {
                self.lock_event = Some((
                    idx,
                    ts_ms,
                    self.eng.target_slot().unwrap_or(0),
                    self.eng.initial_cue(),
                ));
            }
            if let Some((_, _, ttrack, all_tracks, _, _)) = self.eng.target_motion_detail() {
                if ttrack.occluded_ms > 0 {
                    self.occ_frames_target += 1;
                    self.max_target_occ_ms = self.max_target_occ_ms.max(ttrack.occluded_ms);
                }
                for tr in all_tracks {
                    self.max_any_occ_ms = self.max_any_occ_ms.max(tr.occluded_ms);
                }
            }
            match act {
                EngineAction::ClickDigit {
                    round,
                    slot,
                    roi_x,
                    roi_y,
                } => {
                    let occs = self
                        .eng
                        .target_motion_detail()
                        .map(|(_, _, _, trs, _, _)| {
                            [
                                trs[0].occluded_ms,
                                trs[1].occluded_ms,
                                trs[2].occluded_ms,
                                trs[3].occluded_ms,
                            ]
                        })
                        .unwrap_or([0; 4]);
                    self.settled_events
                        .push((idx, ts_ms, round, slot, roi_x, roi_y, occs));
                    assert_eq!(self.segment_slot, Some(slot));
                    assert_eq!(
                        vision::button_state(img, self.eng.popup_rect().unwrap()),
                        vision::ButtonState::EnabledCyan
                    );
                    // Exercise the worker's default recording mode separately from
                    // simulated successful dispatch. Neither route sends desktop input.
                    if self.observe_only {
                        self.eng.report_observe_only();
                    } else {
                        self.eng.report_click_outcome(ClickDispatchOutcome::Sent);
                    }
                }
                EngineAction::ClickConfirm { roi_x, roi_y } => {
                    eprintln!(
                        "[{}] engine ClickConfirm intent at f={idx} ({ts_ms}ms) roi=({roi_x},{roi_y})",
                        self.label
                    );
                    panic!("unexpected confirm in {}", self.label);
                }
                EngineAction::None => {}
            }
            self.prev_phase = self.eng.phase();
        }

        fn report(&self, truth: &[u8]) {
            let avg_ms = self.total_step_us as f64 / self.step_count.max(1) as f64 / 1000.0;
            eprintln!(
                "[{}] frames={} avg={avg_ms:.2}ms/f lock={:?} end_phase={:?} end_reason={:?} target_occ_frames={} max_target_occ_ms={} max_any_occ_ms={}",
                self.label,
                self.step_count,
                self.lock_event,
                self.eng.phase(),
                self.eng.last_end_reason(),
                self.occ_frames_target,
                self.max_target_occ_ms,
                self.max_any_occ_ms,
            );
            let mut correct = 0usize;
            for &(idx, ts_ms, round, slot, rx, ry, occs) in &self.settled_events {
                let exp = truth.get((round.saturating_sub(1)) as usize).copied();
                let ok = exp == Some(slot);
                if ok {
                    correct += 1;
                }
                eprintln!(
                    "  round={round} f={idx} ({ts_ms}ms) pred={slot} truth={exp:?} ok={ok} roi=({rx},{ry}) occs={occs:?}"
                );
            }
            eprintln!(
                "  summary: settled={} correct={}/{} round_records={:?}",
                self.settled_events.len(),
                correct,
                truth.len(),
                self.eng.round_records()
            );
        }
    }

    // Reproduce a live capture clock. A slow video may present the same image
    // to multiple distinct captures. Use only the most recently available image.
    struct Scheduled {
        replay: ReplayState,
        start_ms: u64,
        next_ms: u64,
    }
    impl Scheduled {
        fn cases() -> Vec<Self> {
            let mut cases = Vec::new();
            for observe_only in [false, true] {
                for start_ms in [0, 97, 199, 299] {
                    let mut replay = ReplayState::new("scheduled", None);
                    replay.observe_only = observe_only;
                    cases.push(Self {
                        replay,
                        start_ms,
                        next_ms: start_ms,
                    });
                }
            }
            cases
        }

        fn step(&mut self, entry: &ManifestEntry, next: Option<&ManifestEntry>, img: &RgbaImage) {
            let end = next.map_or(entry.ts_ms + 1, |e| e.ts_ms);
            self.next_ms = self.next_ms.max(entry.ts_ms);
            while self.next_ms < end {
                let events = self.replay.settled_events.len();
                self.replay.feed(entry.idx, self.next_ms, img);
                let poll = self.replay.eng.recommended_poll().as_millis() as u64;
                let busy = if !self.replay.observe_only && self.replay.settled_events.len() > events
                {
                    u64::from(MOVE_WAIT_MS + HOLD_MS)
                } else {
                    0
                };
                self.next_ms += poll.max(busy);
            }
        }
    }

    // Stream mogu_18s: decode each frame once and step auto + seeded + confirm-FP together.
    let truth_full = [4u8, 2, 1, 2];
    let truth_18s = [4u8, 2, 1];
    let entries_18s = load_manifest("mogu_18s");
    let mut r18_auto = ReplayState::new("mogu_18s_auto", None);
    let mut r18_seed = ReplayState::new("mogu_18s_seeded_slot3", Some(3));
    let mut confirm_fp_18s = 0u32;
    let mut timed_18 = Scheduled::cases();
    for (j, entry) in entries_18s.iter().enumerate() {
        let img = image::open(&entry.path)
            .unwrap_or_else(|e| panic!("open {}: {e}", entry.path.display()))
            .to_rgba8();
        r18_auto.feed(entry.idx, entry.ts_ms, &img);
        for case in &mut timed_18 {
            case.step(entry, entries_18s.get(j + 1), &img);
        }
        r18_seed.feed(entry.idx, entry.ts_ms, &img);
        if detect_confirm_button(&img).is_some() {
            confirm_fp_18s += 1;
        }
    }
    r18_auto.report(&truth_18s);
    r18_seed.report(&truth_18s);

    // Stream mogu_full: decode each frame once and run auto, seeded, arrows, slices, and negatives.
    let entries_full = load_manifest("mogu_full");
    let first_full_img = image::open(&entries_full[0].path)
        .unwrap_or_else(|e| panic!("open {}: {e}", entries_full[0].path.display()))
        .to_rgba8();
    let full_rect = locate_popup(&first_full_img).expect("locate_popup on mogu_full[0]");
    let full_real_btns: [(u32, u32, u32, u32); 4] = [
        (30, 549, 217, 65),
        (261, 549, 216, 63),
        (492, 549, 216, 63),
        (722, 549, 217, 69),
    ];
    for slot in 1..=4u8 {
        let (bx, by) = full_rect.button_center(slot);
        let (rx, ry, rw, rh) = full_real_btns[(slot - 1) as usize];
        assert!(
            bx >= rx && bx <= rx + rw && by >= ry && by <= ry + rh,
            "mogu_full slot {slot} button_center=({bx},{by}) outside real button [{rx}..{}, {ry}..{}]",
            rx + rw,
            ry + rh
        );
    }
    drop(first_full_img);

    struct SliceState {
        name: &'static str,
        f0: u32,
        f1: u32,
        init_slot: u8,
        exp_slot: u8,
        tr: Option<tracker::MushroomTracker>,
        prev_ts: u64,
        settled: Option<(u32, u8, [u8; 4])>,
        max_still: u32,
        arrow_hits: Vec<(u32, u8, &'static str, f32)>,
    }
    let mut slice_states: [SliceState; 4] = [
        ("R1", 0, 350, 3, 4),
        ("R2", 352, 686, 4, 2),
        ("R3", 688, 922, 2, 1),
        ("R4", 924, 1178, 1, 2),
    ]
    .map(|(name, f0, f1, init_slot, exp_slot)| SliceState {
        name,
        f0,
        f1,
        init_slot,
        exp_slot,
        tr: None,
        prev_ts: 0,
        settled: None,
        max_still: 0,
        arrow_hits: Vec::new(),
    });

    let arrow_checks: [(u32, u8); 5] = [(354, 4), (356, 4), (690, 2), (928, 1), (930, 1)];
    let mut arrow_checked = [false; 5];
    let mut rfull_auto = ReplayState::new("mogu_full_auto", None);
    let mut rfull_seed = ReplayState::new("mogu_full_seeded_slot3", Some(3));
    let mut desktop_fp = 0u32;
    let mut desktop_total = 0u32;
    let mut confirm_fp_full = 0u32;

    let mut timed_full = Scheduled::cases();
    for (j, entry) in entries_full.iter().enumerate() {
        let img = image::open(&entry.path)
            .unwrap_or_else(|e| panic!("open {}: {e}", entry.path.display()))
            .to_rgba8();
        rfull_auto.feed(entry.idx, entry.ts_ms, &img);
        for case in &mut timed_full {
            case.step(entry, entries_full.get(j + 1), &img);
        }
        rfull_seed.feed(entry.idx, entry.ts_ms, &img);

        for (k, &(af, exp_slot)) in arrow_checks.iter().enumerate() {
            if entry.idx == af {
                let det = detect_initial_target(&img, full_rect)
                    .unwrap_or_else(|| panic!("expected blue_arrow at f={af}"));
                assert_eq!(det.slot, exp_slot, "wrong arrow slot at f={af}: {det:?}");
                assert_eq!(
                    det.cue, "blue_arrow",
                    "expected blue_arrow cue at f={af}: {det:?}"
                );
                arrow_checked[k] = true;
            }
        }

        for s in &mut slice_states {
            if entry.idx >= s.f0 && entry.idx <= s.f1 {
                if s.tr.is_none() {
                    s.tr = Some(tracker::MushroomTracker::new(&img, full_rect, s.init_slot));
                    s.prev_ts = entry.ts_ms;
                } else if let Some(tr) = &mut s.tr {
                    if let Some(det) = detect_initial_target(&img, full_rect) {
                        if s.arrow_hits.len() < 5 {
                            s.arrow_hits
                                .push((entry.idx, det.slot, det.cue, det.confidence));
                        }
                    }
                    let dt = entry.ts_ms.saturating_sub(s.prev_ts).max(1) as u32;
                    s.prev_ts = entry.ts_ms;
                    let ev = tr.update(&img, full_rect, dt);
                    s.max_still = s.max_still.max(tr.still_ms);
                    if let tracker::TrackEvent::Settled {
                        target_slot,
                        all_slots,
                    } = ev
                    {
                        if s.settled.is_none() {
                            s.settled = Some((entry.idx, target_slot, all_slots));
                        }
                    }
                }
            }
        }

        if entry.idx >= 1518 {
            desktop_total += 1;
            if locate_popup(&img).is_some() {
                desktop_fp += 1;
            }
        }
        if detect_confirm_button(&img).is_some() {
            confirm_fp_full += 1;
        }
    }

    rfull_auto.report(&truth_full);
    rfull_seed.report(&truth_full);
    for (k, &(af, _)) in arrow_checks.iter().enumerate() {
        assert!(arrow_checked[k], "missing arrow check frame {af}");
    }
    for s in &slice_states {
        let (final_slot, mf) =
            s.tr.as_ref()
                .map(|t| (t.target_slot(), t.motion_frames))
                .unwrap_or((0, 0));
        eprintln!(
            "[slice {}] init={} exp={} final_slot={final_slot} settled={:?} max_still={} mf={} arrows={:?}",
            s.name, s.init_slot, s.exp_slot, s.settled, s.max_still, mf, s.arrow_hits
        );
    }

    let full_windows = [(332, 348), (675, 685), (910, 921), (1162, 1176)];
    let short_windows = [(387, 402), (730, 740), (964, 976)];
    for (cases, truth, windows, entries) in [
        (
            &timed_full,
            &truth_full[..],
            &full_windows[..],
            &entries_full,
        ),
        (&timed_18, &truth_18s[..], &short_windows[..], &entries_18s),
    ] {
        for case in cases {
            let r = &case.replay;
            eprintln!(
                "scheduled offset={} observe_only={} lock={:?} events={:?} answers={:?} records={:?}",
                case.start_ms,
                r.observe_only,
                r.lock_event,
                r.settled_events,
                r.eng.answers(),
                r.eng.round_records()
            );
        }
        for case in cases {
            let r = &case.replay;
            assert_eq!(r.lock_event.unwrap().2, 3);
            if r.observe_only {
                assert!(r.eng.answers().is_empty());
                assert_eq!(r.eng.round_records().len(), truth.len());
                for (i, record) in r.eng.round_records().iter().enumerate() {
                    assert_eq!(record.round, i as u8 + 1);
                    assert_eq!(record.predicted_slot, truth[i]);
                    assert_eq!(record.accept, RoundAcceptKind::ManualSlotUnverified);
                }
            } else {
                assert_eq!(r.eng.answers(), truth, "offset {}", case.start_ms);
            }
            assert_eq!(r.eng.completed_runs(), 0);
            assert_eq!(r.settled_events.len(), truth.len());
            for (i, &(idx, at, round, slot, ..)) in r.settled_events.iter().enumerate() {
                assert_eq!((round, slot), (i as u8 + 1, truth[i]));
                assert!((windows[i].0..windows[i].1).contains(&idx));
                if r.observe_only {
                    continue;
                }
                // Use the original video timebase even for a subsampled manifest.
                let last = entries.last().unwrap();
                let end = (u64::from(windows[i].1) * last.ts_ms) / u64::from(last.idx);
                let release = at + u64::from(MOVE_WAIT_MS + HOLD_MS);
                assert!(release < end, "late release {at} {end}");
                eprintln!("window_remaining_ms={} round={round}", end - release);
            }
        }
    }
    for (replay, truth, windows) in [
        (&rfull_auto, &truth_full[..], &full_windows[..]),
        (&rfull_seed, &truth_full[..], &full_windows[..]),
        (&r18_auto, &truth_18s[..], &short_windows[..]),
        (&r18_seed, &truth_18s[..], &short_windows[..]),
    ] {
        assert_eq!(replay.lock_event.unwrap().2, 3, "{}", replay.label);
        assert_eq!(replay.settled_events.len(), truth.len(), "{}", replay.label);
        for (i, &(idx, _, round, slot, ..)) in replay.settled_events.iter().enumerate() {
            assert_eq!((round, slot), (i as u8 + 1, truth[i]), "{}", replay.label);
            assert!(
                (windows[i].0..windows[i].1).contains(&idx),
                "late or disabled click {} {idx}",
                replay.label
            );
        }
        assert_eq!(
            replay.eng.answers(),
            truth,
            "{} score mismatch",
            replay.label
        );
        assert_eq!(replay.eng.completed_runs(), 0);
    }
    for slice in &slice_states {
        assert_eq!(
            slice.settled.map(|(_, s, _)| s),
            Some(slice.exp_slot),
            "{}",
            slice.name
        );
    }
    assert!(desktop_total > 0);
    // Verify raw full-resolution frames (2120x1578 & 3108x2108) locate cleanly when present.
    let raw_dir = base_dir.join("raw_samples");
    for (fname, real_btns) in [
        (
            "mogu_18s_raw_0100.png",
            [
                (70u32, 1256u32, 476u32, 142u32),
                (578, 1256, 474, 139),
                (1086, 1256, 474, 139),
                (1592, 1256, 476, 141),
            ],
        ),
        (
            "mogu_full_raw_0100.png",
            [
                (97, 1777, 701, 211),
                (845, 1777, 698, 205),
                (1593, 1777, 698, 204),
                (2338, 1777, 701, 223),
            ],
        ),
    ] {
        let p = raw_dir.join(fname);
        if p.exists() {
            let raw_img = image::open(&p).expect("open raw sample").to_rgba8();
            let raw_rect = locate_popup(&raw_img)
                .unwrap_or_else(|| panic!("locate_popup failed on raw sample {fname}"));
            for slot in 1..=4u8 {
                let (bx, by) = raw_rect.button_center(slot);
                let (rx, ry, rw, rh) = real_btns[(slot - 1) as usize];
                assert!(
                    bx >= rx && bx <= rx + rw && by >= ry && by <= ry + rh,
                    "raw {fname} slot {slot} button_center=({bx},{by}) outside [{rx}..{}, {ry}..{}]",
                    rx + rw,
                    ry + rh
                );
            }
            eprintln!("[raw] {fname}: locate_popup={raw_rect:?} all 4 buttons inside real rects");
        }
    }
    eprintln!(
        "[negatives] desktop_tail(f>=1518) locate_popup_fp={desktop_fp}/{desktop_total} confirm_fp_full={confirm_fp_full}/{} confirm_fp_18s={confirm_fp_18s}/{}",
        entries_full.len(), entries_18s.len()
    );
    assert_eq!(
        desktop_fp, 0,
        "locate_popup must have 0 FP on desktop tail f>=1518"
    );
    assert_eq!(
        confirm_fp_full, 0,
        "detect_confirm_button must have 0 FP on mogu_full"
    );
    assert_eq!(
        confirm_fp_18s, 0,
        "detect_confirm_button must have 0 FP on mogu_18s"
    );
}

#[test]
fn batch3_bottom_right_warmup_independent_region_and_fresh_capture() {
    // At 1920x1080, bottom_right_warmup_region must reach the true bottom-right corner (x=1920, y=1080),
    // unlike central_region which crops the outer margins.
    let br = bottom_right_warmup_region((1920, 1080)).expect("1920x1080 warmup region");
    assert_eq!(br[0] + br[2], 1920);
    assert_eq!(br[1] + br[3], 1080);
    assert!(br[0] < 1759 && br[1] < 1012);

    // Build a synthetic bottom-right patch with dark card + warm countdown accent.
    let mut card = RgbaImage::from_pixel(br[2], br[3], Rgba([28, 32, 40, 255]));
    for y in (br[3] / 4)..(br[3] * 3 / 4) {
        for x in (br[2] / 3)..(br[2] * 3 / 4) {
            card.put_pixel(x, y, Rgba([245, 175, 45, 255]));
        }
    }
    let blank_patch = RgbaImage::from_pixel(br[2], br[3], Rgba([180, 190, 200, 255]));
    let mut full = RgbaImage::from_pixel(1920, 1080, Rgba([180, 190, 200, 255]));
    assert!(!vision::detect_countdown_warmup_in_rect(&full, br));
    image::imageops::replace(&mut full, &card, br[0].into(), br[1].into());
    assert!(vision::detect_countdown_warmup_in_rect(&full, br));

    let mut eng = MushroomEngine::new();
    assert!(eng.uses_idle_shared_frame());
    assert!(!eng.observe_warmup_patch(&blank_patch, 100));
    assert!(!eng.warmup_active());
    assert!(eng.uses_idle_shared_frame());

    // Candidate warmup triggers 80ms polling and disables stale 350ms shared-frame reuse.
    assert!(eng.observe_warmup_patch(&card, 200));
    assert!(eng.warmup_active());
    assert_eq!(eng.recommended_poll(), WARMUP_POLL);
    assert!(
        !eng.uses_idle_shared_frame(),
        "warmup 80ms loop must not reuse 350ms stale shared frames"
    );

    // Expiry enters cooldown and returns to idle polling; central entry stays independent.
    assert!(!eng.observe_warmup_patch(&card, 200 + WARMUP_ACTIVE_MS + 10));
    assert!(!eng.warmup_active());
    assert_eq!(eng.recommended_poll(), IDLE_POLL);
    assert!(eng.uses_idle_shared_frame());
    // Cooldown rejects immediate re-trigger.
    assert!(!eng.observe_warmup_patch(&card, 200 + WARMUP_ACTIVE_MS + 500));
}

#[test]
fn batch3_output_gate_busy_is_non_blocking_and_does_not_burn_attempts() {
    use crate::output_gate::OutputGate;

    // Verify OutputGate arbitration directly: navigation / workflow / manual hold block try_begin.
    let gate = Arc::new(OutputGate::default());
    {
        let _wf = gate.begin_workflow().expect("workflow lease");
        let mut req = gate.request_workflow();
        assert!(
            req.try_begin().is_none(),
            "active workflow must block mushroom lease"
        );
    }
    {
        gate.manual(0x41, true);
        let mut req = gate.request_workflow();
        assert!(
            req.try_begin().is_none(),
            "manual hold must block mushroom lease"
        );
        gate.manual(0x41, false);
    }
    {
        let mut req = gate.request_workflow();
        assert!(
            req.try_begin().is_some(),
            "free gate must immediately grant lease"
        );
    }

    // Engine side: NotDispatched (gate busy) must NOT consume MAX_CLICK_RETRIES attempts,
    // but must still obey the bounded pending deadline.
    let cfg = base_scene_cfg(0xB3_0001);
    let mut rng = Rng::new(cfg.seed);
    let mut eng = MushroomEngine::new();
    let (confirm_img, _) = render_confirm_dialog(&cfg, &mut rng);
    eng.phase = Phase::WaitingConfirm;
    eng.popup_frame_dims = Some(confirm_img.dimensions());

    let mut t = 100u64;
    let mut seq = 1u64;
    let mut step = |e: &mut MushroomEngine, img: &RgbaImage, dt: u64| {
        t += dt;
        seq += 1;
        e.step_observed(FrameObservation {
            frame: img,
            now_ms: t,
            frame_seq: seq,
            source: FrameSource::Live,
        })
    };
    assert_eq!(step(&mut eng, &confirm_img, 16), EngineAction::None);
    assert!(matches!(
        step(&mut eng, &confirm_img, 16),
        EngineAction::ClickConfirm { .. }
    ));

    // Simulate 5 consecutive OutputGate-busy NotDispatched outcomes (> MAX_CLICK_RETRIES=3):
    // engine must keep retrying rather than exhausting click retries.
    for _ in 0..5 {
        eng.report_click_outcome(ClickDispatchOutcome::NotDispatched);
        let mut saw_retry = false;
        for _ in 0..4 {
            if matches!(
                step(&mut eng, &confirm_img, 25),
                EngineAction::ClickConfirm { .. }
            ) {
                saw_retry = true;
                break;
            }
        }
        assert!(
            saw_retry,
            "NotDispatched should keep retrying without burning attempts"
        );
    }
    // Hard wall-clock deadline still terminates safely if gate remains busy forever.
    eng.report_click_outcome(ClickDispatchOutcome::NotDispatched);
    step(&mut eng, &confirm_img, CONFIRM_WAIT_TIMEOUT_MS + 100);
    assert_eq!(eng.phase(), Phase::WaitingPopup);
    assert_eq!(
        eng.last_end_reason(),
        Some(SessionEndReason::ConfirmTimeout)
    );
}

#[test]
fn batch3_geometry_change_invalidates_pending_digit_and_confirm() {
    let cfg = base_scene_cfg(0xB3_0002);
    let mut rng = Rng::new(cfg.seed);
    let mut eng = MushroomEngine::new();
    let (confirm_img, _) = render_confirm_dialog(&cfg, &mut rng);
    eng.phase = Phase::WaitingConfirm;
    eng.popup_frame_dims = Some(confirm_img.dimensions());
    assert_eq!(eng.step(&confirm_img, 16), EngineAction::None);
    assert!(matches!(
        eng.step(&confirm_img, 16),
        EngineAction::ClickConfirm { .. }
    ));
    eng.report_click_outcome(ClickDispatchOutcome::NotDispatched);

    // Next frame arrives with resized client/ROI dimensions -> must invalidate pending action.
    let resized =
        RgbaImage::from_pixel(cfg.frame_w + 80, cfg.frame_h + 40, Rgba([30, 34, 42, 255]));
    assert_eq!(eng.step(&resized, 16), EngineAction::None);
    assert_eq!(eng.phase(), Phase::WaitingPopup);
    assert_eq!(
        eng.last_end_reason(),
        Some(SessionEndReason::GeometryChanged)
    );
}

#[test]
fn batch3_digit_and_confirm_retry_gate_rejects_stale_local_occlusion_and_drift() {
    let cfg = base_scene_cfg(0xB3_0003);
    let mut rng = Rng::new(cfg.seed);
    let (confirm_img, (bx, by)) = render_confirm_dialog(&cfg, &mut rng);
    // Create a locally occluded confirm image (<12% of full region, directly over the button).
    let mut occluded_btn = confirm_img.clone();
    for y in by.saturating_sub(14)..=(by + 14).min(cfg.frame_h - 1) {
        for x in bx.saturating_sub(24)..=(bx + 24).min(cfg.frame_w - 1) {
            occluded_btn.put_pixel(x, y, Rgba([0, 0, 0, 0]));
        }
    }

    let mut eng = MushroomEngine::new();
    eng.phase = Phase::WaitingConfirm;
    eng.popup_frame_dims = Some(confirm_img.dimensions());
    assert_eq!(
        eng.step_observed(FrameObservation {
            frame: &confirm_img,
            now_ms: 100,
            frame_seq: 1,
            source: FrameSource::Live,
        }),
        EngineAction::None
    );
    assert!(matches!(
        eng.step_observed(FrameObservation {
            frame: &confirm_img,
            now_ms: 120,
            frame_seq: 2,
            source: FrameSource::Live,
        }),
        EngineAction::ClickConfirm { .. }
    ));
    eng.report_click_outcome(ClickDispatchOutcome::MaybeDispatched);

    // Stale frame_seq=2 after backoff must NOT trigger retry.
    assert_eq!(
        eng.step_observed(FrameObservation {
            frame: &confirm_img,
            now_ms: 300,
            frame_seq: 2,
            source: FrameSource::Live,
        }),
        EngineAction::None
    );
    // Locally occluded button on fresh frames must NOT trigger retry.
    assert_eq!(
        eng.step_observed(FrameObservation {
            frame: &occluded_btn,
            now_ms: 350,
            frame_seq: 3,
            source: FrameSource::Live,
        }),
        EngineAction::None
    );
    assert_eq!(
        eng.step_observed(FrameObservation {
            frame: &occluded_btn,
            now_ms: 400,
            frame_seq: 4,
            source: FrameSource::Live,
        }),
        EngineAction::None
    );
    // 1 clear fresh frame is not enough (needs 2 consistent positions for confirm retry).
    assert_eq!(
        eng.step_observed(FrameObservation {
            frame: &confirm_img,
            now_ms: 450,
            frame_seq: 5,
            source: FrameSource::Live,
        }),
        EngineAction::None
    );
    // 2nd clear fresh frame at consistent position emits retry.
    assert!(matches!(
        eng.step_observed(FrameObservation {
            frame: &confirm_img,
            now_ms: 500,
            frame_seq: 6,
            source: FrameSource::Live,
        }),
        EngineAction::ClickConfirm { .. }
    ));
}

#[test]
fn batch3_mixed_mode_never_counts_as_full_auto_completed_run() {
    let cfg = base_scene_cfg(0xB3_0004);
    let mut rng = Rng::new(cfg.seed);
    let (confirm_img, _) = render_confirm_dialog(&cfg, &mut rng);
    let blank = RgbaImage::from_pixel(cfg.frame_w, cfg.frame_h, Rgba([40, 44, 52, 255]));

    let mut eng = MushroomEngine::new();
    eng.phase = Phase::WaitingConfirm;
    eng.popup_frame_dims = Some(confirm_img.dimensions());
    // Simulate a mixed session where round 1 was manual/unverified and rounds 2-4 were auto.
    eng.round_records = vec![
        RoundRecord {
            round: 1,
            predicted_slot: 4,
            accept: RoundAcceptKind::ManualSlotUnverified,
        },
        RoundRecord {
            round: 2,
            predicted_slot: 2,
            accept: RoundAcceptKind::AutoVerified,
        },
        RoundRecord {
            round: 3,
            predicted_slot: 1,
            accept: RoundAcceptKind::AutoVerified,
        },
        RoundRecord {
            round: 4,
            predicted_slot: 2,
            accept: RoundAcceptKind::AutoVerified,
        },
    ];

    assert_eq!(eng.step(&confirm_img, 16), EngineAction::None);
    assert!(matches!(
        eng.step(&confirm_img, 16),
        EngineAction::ClickConfirm { .. }
    ));
    eng.report_click_outcome(ClickDispatchOutcome::Sent);
    assert_eq!(eng.step(&blank, 16), EngineAction::None);
    assert_eq!(eng.step(&blank, 16), EngineAction::None);
    assert_eq!(
        eng.completed_runs(),
        0,
        "mixed manual+auto run must not increment completed_runs"
    );
    assert_eq!(eng.observed_completions, 1);
    assert_eq!(
        eng.last_end_reason(),
        Some(SessionEndReason::ObserveCompleted)
    );
}

#[test]
fn batch3_strict_local_occlusion_streak_reset_and_nav_concurrency() {
    let cfg = base_scene_cfg(0xB3_0005);
    let mut rng = Rng::new(cfg.seed);
    let backdrop0 = render_popup_backdrop(&cfg, 0);
    let backdrop1 = render_popup_backdrop(&cfg, 1);
    let rect = locate_popup(&backdrop0).expect("locate popup");
    let well_rects = super::vision::score_well_rects(rect);

    // 1. Occluding ONLY real score well 0 (keeping title bar completely clear) must fail
    // wells_region_visibility and digit_dispatch_clear.
    let mut occ_well0 = backdrop1.clone();
    let [wx0, wy0, ww, wh] = well_rects[0];
    for y in wy0..(wy0 + wh).min(cfg.frame_h) {
        for x in wx0..(wx0 + ww).min(cfg.frame_w) {
            occ_well0.put_pixel(x, y, Rgba([0, 0, 0, 0]));
        }
    }
    assert_ne!(
        wells_region_visibility(&occ_well0, rect),
        RegionVisibility::Clear
    );
    assert!(!MushroomEngine::digit_dispatch_clear(&occ_well0, rect, 2));

    // 2. Occluding ONLY a 9x9 patch at digit button 2 center must reject digit_dispatch_clear.
    let mut occ_btn2 = backdrop0.clone();
    let (bx, by) = rect.button_center(2);
    for y in by.saturating_sub(4)..=(by + 4).min(cfg.frame_h - 1) {
        for x in bx.saturating_sub(4)..=(bx + 4).min(cfg.frame_w - 1) {
            occ_btn2.put_pixel(x, y, Rgba([0, 0, 0, 0]));
        }
    }
    assert_ne!(
        button_region_visibility(&occ_btn2, rect, 2),
        RegionVisibility::Clear
    );
    assert!(!MushroomEngine::digit_dispatch_clear(&occ_btn2, rect, 2));

    // 3. Non-contiguous score well (well 1 lit while well 0 dark) must NOT inflate count_filled_wells.
    let mut non_contig = backdrop0.clone();
    let [w1x0, w1y0, w1w, w1h] = well_rects[1];
    for y in w1y0..(w1y0 + w1h).min(cfg.frame_h) {
        for x in w1x0..(w1x0 + w1w).min(cfg.frame_w) {
            non_contig.put_pixel(x, y, Rgba([245, 225, 110, 255]));
        }
    }
    assert_eq!(vision::count_filled_wells(&non_contig, rect), None);
    assert_eq!(vision::read_score(&non_contig, rect, 0), None);
    assert!(!MushroomEngine::new().digit_ready(&non_contig, rect, 2));
    let mut tiny_mask = backdrop0.clone();
    tiny_mask[(wx0 + 1, wy0 + 1)][3] = 0;
    assert_eq!(vision::read_score(&tiny_mask, rect, 0), None);

    // 4. Occluding ONLY the confirm button (119x47) for 2 frames while surrounding band is clear
    // must NOT count as dialog dismissal / completion.
    let (confirm_img, (cx, cy)) = render_confirm_dialog(&cfg, &mut rng);
    let mut occ_confirm_only = confirm_img.clone();
    for y in cy.saturating_sub(23)..=(cy + 23).min(cfg.frame_h - 1) {
        for x in cx.saturating_sub(59)..=(cx + 59).min(cfg.frame_w - 1) {
            occ_confirm_only.put_pixel(x, y, Rgba([0, 0, 0, 0]));
        }
    }
    let mut eng = MushroomEngine::new();
    eng.phase = Phase::WaitingConfirm;
    eng.popup_frame_dims = Some(confirm_img.dimensions());
    eng.round_records = (1..=4)
        .map(|r| RoundRecord {
            round: r,
            predicted_slot: 1,
            accept: RoundAcceptKind::AutoVerified,
        })
        .collect();
    assert_eq!(eng.step(&confirm_img, 16), EngineAction::None);
    assert!(matches!(
        eng.step(&confirm_img, 16),
        EngineAction::ClickConfirm { .. }
    ));
    eng.report_click_outcome(ClickDispatchOutcome::Sent);
    assert_eq!(eng.step(&occ_confirm_only, 16), EngineAction::None);
    assert_eq!(eng.step(&occ_confirm_only, 16), EngineAction::None);
    assert_eq!(eng.phase(), Phase::WaitingConfirm);
    assert_eq!(eng.completed_runs(), 0);

    // 5. Capture failure interrupts vanish_streak so 1 blank + capture_fail + 1 blank does NOT finish.
    let blank = RgbaImage::from_pixel(cfg.frame_w, cfg.frame_h, Rgba([40, 44, 52, 255]));
    assert_eq!(eng.step(&blank, 16), EngineAction::None);
    let t_fail = eng.last_now_ms.unwrap_or(0) + 20;
    eng.report_capture_failure(t_fail);
    assert_eq!(eng.step(&blank, 16), EngineAction::None);
    assert_eq!(eng.phase(), Phase::WaitingConfirm);
    assert_eq!(eng.completed_runs(), 0);

    // 6. Confirm dismissal with empty round_records must NOT count as a full 4-round auto run.
    let mut eng0 = MushroomEngine::new();
    eng0.phase = Phase::WaitingConfirm;
    eng0.popup_frame_dims = Some(confirm_img.dimensions());
    assert_eq!(eng0.step(&confirm_img, 16), EngineAction::None);
    assert!(matches!(
        eng0.step(&confirm_img, 16),
        EngineAction::ClickConfirm { .. }
    ));
    eng0.report_click_outcome(ClickDispatchOutcome::Sent);
    assert_eq!(eng0.step(&blank, 16), EngineAction::None);
    assert_eq!(eng0.step(&blank, 16), EngineAction::None);
    assert_eq!(eng0.completed_runs(), 0);
    assert_eq!(eng0.observed_completions, 1);
    assert_eq!(
        eng0.last_end_reason(),
        Some(SessionEndReason::ObserveCompleted)
    );

    // 7. Active navigation (`output.navigating() == true`) must block mushroom click lease.
    let gate = Arc::new(crate::output_gate::OutputGate::default());
    {
        let _nav = gate.stop_for_navigation();
        assert!(gate.navigating());
        assert!(
            try_acquire_mushroom_click_lease(&gate).is_none(),
            "mushroom click lease must yield while navigation is active"
        );
    }
    assert!(
        try_acquire_mushroom_click_lease(&gate).is_some(),
        "mushroom click lease should succeed once navigation finishes"
    );
}

#[test]
fn manual_receipt_keeps_the_verified_slot_despite_one_conflicting_marker() {
    let cfg = base_scene_cfg(302);
    let mut rng = Rng::new(cfg.seed);
    let (mut e, _, _, action) = drive_to_first_digit_click(&cfg, &mut rng);
    assert!(matches!(action, EngineAction::ClickDigit { slot: 3, .. }));
    e.report_observe_only();
    let receipt = render_score(&cfg, &[3], false);
    let pos = tracker::canonical_slot_xs().map(|x| (x, 0.52));
    let glitch = render_popup_frame_on(&receipt, &cfg, &pos, None, Some(1), &mut rng);
    assert_eq!(
        detect_initial_target(&glitch, e.popup_rect().unwrap())
            .unwrap()
            .slot,
        1
    );
    assert_eq!(e.step(&receipt, 180), EngineAction::None);
    assert_eq!(e.step(&glitch, 16), EngineAction::None);
    assert_eq!(e.round_index, 1);
    assert_eq!(e.target_slot(), Some(3));
    assert!(e.answers().is_empty());
    assert_eq!(
        e.round_records()[0].accept,
        RoundAcceptKind::ManualSlotUnverified
    );
}

#[test]
fn manual_receipt_uses_fast_poll_only_while_confirming_a_change() {
    let cfg = base_scene_cfg(303);
    let mut rng = Rng::new(cfg.seed);
    let (mut e, same, _, _) = drive_to_first_digit_click(&cfg, &mut rng);
    e.report_observe_only();
    let receipt = render_score(&cfg, &[2], false);
    assert_eq!(e.recommended_poll(), OBSERVE_WAIT_POLL);
    assert_eq!(e.step(&receipt, 180), EngineAction::None);
    assert_eq!(e.recommended_poll(), ACTIVE_POLL);
    assert_eq!(e.step(&same, 16), EngineAction::None);
    assert_eq!(e.recommended_poll(), OBSERVE_WAIT_POLL);
    assert_eq!(e.step(&receipt, 180), EngineAction::None);
    assert_eq!(e.step(&receipt, 16), EngineAction::None);
    assert_eq!(e.phase(), Phase::LockingTarget);
    assert_eq!(
        e.round_records()[0].accept,
        RoundAcceptKind::ExternalAdvance
    );
    assert!(e.answers().is_empty());
}

#[test]
fn score_mismatch_requires_two_matching_readings_and_relocks_without_replaying() {
    let cfg = base_scene_cfg(184);
    let mut rng = Rng::new(cfg.seed);
    let (mut engine, _, _, action) = drive_to_first_digit_click(&cfg, &mut rng);
    assert!(matches!(action, EngineAction::ClickDigit { slot: 3, .. }));
    engine.report_click_result(true);
    for digit in [3, 1, 2] {
        assert_eq!(
            engine.step(&render_score(&cfg, &[digit], false), 25),
            EngineAction::None
        );
        assert_eq!(engine.round_index, 0);
        assert_eq!(engine.score, [0; 4]);
    }
    assert_eq!(
        engine.step(&render_score(&cfg, &[2], false), 25),
        EngineAction::None
    );
    assert_eq!(engine.round_index, 1);
    assert_eq!(engine.score, [2, 0, 0, 0]);
    assert!(engine.answers().is_empty() && engine.pending_digit.is_none());
    assert_eq!(
        engine.round_records()[0].accept,
        RoundAcceptKind::ExternalAdvance
    );
    assert_eq!(engine.phase(), Phase::LockingTarget);
}

#[test]
fn digit_requires_enabled_buttons_and_a_complete_popup_receipt() {
    let cfg = base_scene_cfg(104);
    let mut rng = Rng::new(cfg.seed);
    let (mut engine, enabled, _, _) = drive_to_first_digit_click(&cfg, &mut rng);
    let rect = engine.popup_rect().unwrap();
    let disabled = render_score(&cfg, &[], false);
    assert!(!engine.digit_ready(&disabled, rect, 3));
    assert!(engine.digit_ready(&enabled, rect, 3));
    engine.report_click_result(true);
    let mut fragment = render_score(&cfg, &[3], true);
    fill_rect(
        &mut fragment,
        0,
        (cfg.frame_h / 2) as i32,
        cfg.frame_w as i32,
        cfg.frame_h as i32,
        [0, 0, 0],
    );
    assert_eq!(vision::read_score(&fragment, rect, 1), Some([3, 0, 0, 0]));
    for _ in 0..2 {
        assert_eq!(engine.step(&fragment, 30), EngineAction::None);
    }
    assert!(engine.answers().is_empty());
    // Keep observing the same window until the retry deadline. A single
    // disabled reading is not sufficient evidence of a new choice window.
    assert_eq!(engine.step(&enabled, 140), EngineAction::None);
    assert_eq!(engine.step(&enabled, 200), EngineAction::None);
    assert_eq!(engine.step(&disabled, 140), EngineAction::None);
    assert!(matches!(
        engine.step(&enabled, 25),
        EngineAction::ClickDigit { slot: 3, .. }
    ));
}

#[test]
fn relocking_cannot_merge_a_new_score_with_previous_rounds() {
    let cfg = base_scene_cfg(204);
    let mut rng = Rng::new(cfg.seed);
    let pos = tracker::canonical_slot_xs().map(|x| (x, 0.52));
    for digits in [&[][..], &[2][..], &[4][..], &[4, 2][..]] {
        let frame = render_popup_frame_on(
            &render_score(&cfg, digits, false),
            &cfg,
            &pos,
            None,
            Some(2),
            &mut rng,
        );
        let mut e = MushroomEngine::new();
        e.round_index = 1;
        e.score = [4, 0, 0, 0];
        e.answers.push(4);
        e.round_records.push(RoundRecord {
            round: 1,
            predicted_slot: 4,
            accept: RoundAcceptKind::AutoVerified,
        });
        e.relock_target(0);
        for _ in 0..2 {
            assert_eq!(e.step(&frame, 50), EngineAction::None);
        }
        if digits.first() == Some(&4) {
            assert_eq!(e.phase(), Phase::TrackingShuffle);
            assert_eq!(e.round_index as usize, digits.len());
            assert_eq!(e.answers(), &[4]);
        } else {
            assert_eq!(e.phase(), Phase::WaitingPopup);
            assert_eq!(e.last_end_reason(), Some(SessionEndReason::ScoreChanged));
            assert!(e.round_records().is_empty() && e.answers().is_empty());
        }
    }
}

#[test]
fn middle_entry_preserves_prefix_and_rejects_out_of_order_or_cached_evidence() {
    let cfg = base_scene_cfg(204);
    let mut rng = Rng::new(cfg.seed);
    let pos = tracker::canonical_slot_xs().map(|x| (x, 0.52));
    let frame = render_popup_frame_on(
        &render_score(&cfg, &[4, 2], false),
        &cfg,
        &pos,
        None,
        Some(2),
        &mut rng,
    );
    let mut e = MushroomEngine::new();
    for (source, seq, now) in [
        (FrameSource::SharedCache, 9, 10),
        (FrameSource::SharedCache, 8, 30),
        (FrameSource::Live, 9, 40),
    ] {
        assert_eq!(
            e.step_observed(FrameObservation {
                frame: &frame,
                now_ms: now,
                frame_seq: seq,
                source
            }),
            EngineAction::None
        );
        if source == FrameSource::SharedCache {
            assert_eq!(e.popup_hits, 1);
        }
    }
    assert_eq!(e.phase(), Phase::TrackingShuffle);
    assert_eq!((e.round_index, e.score), (2, [4, 2, 0, 0]));
    assert!(e.answers().is_empty());
    for (source, seq, now) in [
        (FrameSource::Live, 8, 60),
        (FrameSource::SharedCache, 10, 80),
        (FrameSource::Live, 10, 50),
    ] {
        assert_eq!(
            e.step_observed(FrameObservation {
                frame: &frame,
                now_ms: now,
                frame_seq: seq,
                source
            }),
            EngineAction::None
        );
        assert_eq!(e.tracker.as_ref().unwrap().round_frames, 0);
    }
}

#[test]
fn worker_rebind_does_not_consume_generation_while_draining() {
    let mut panel = Panel::new(
        Arc::new(WindowBinding::default()),
        Arc::new(OutputGate::default()),
    );
    panel.generation = u64::MAX;
    let (tx, rx) = std::sync::mpsc::channel();
    panel.worker = Some(std::thread::spawn(move || {
        let _ = rx.recv();
    }));
    panel.sync_binding();
    assert!(panel.rebinding() && panel.cancel.load(Ordering::Acquire));
    tx.send(()).unwrap();
    panel.shutdown();
    panel.sync_binding();
    assert!(!panel.rebinding());
}

#[test]
fn frozen_stage_cannot_hold_active_polling_forever() {
    let mut engine = MushroomEngine::new();
    let cfg = base_scene_cfg(47);
    let popup = render_score(&cfg, &[], false);
    for _ in 0..3 {
        assert_eq!(engine.step(&popup, 25), EngineAction::None);
    }
    assert_eq!(engine.phase(), Phase::LockingTarget);
    assert_eq!(engine.step(&popup, 31_000), EngineAction::None);
    assert_eq!(
        engine.last_end_reason(),
        Some(SessionEndReason::TrackingTimeout)
    );
    assert_eq!(engine.recommended_poll(), IDLE_POLL);
}

#[test]
fn corner_probe_does_not_age_the_pending_central_observation() {
    let cfg = base_scene_cfg(204);
    let frame = render_score(&cfg, &[], false);
    for source in [FrameSource::SharedCache, FrameSource::Live] {
        for detected in [false, true] {
            let mut e = MushroomEngine::new();
            assert_eq!(e.observe_warmup_signal(detected, 349), detected);
            e.step_observed(FrameObservation {
                frame: &frame,
                now_ms: 100,
                frame_seq: 1,
                source,
            });
            assert_eq!(e.popup_hits, 1);
            assert_eq!(e.recommended_poll(), ACTIVE_POLL);
            e.step_observed(FrameObservation {
                frame: &frame,
                now_ms: 365,
                frame_seq: 2,
                source: FrameSource::Live,
            });
            assert_eq!(e.phase(), Phase::LockingTarget);
        }
    }
}

#[test]
fn confirm_needs_uninterrupted_clear_samples_and_verified_score_for_auto_credit() {
    let cfg = base_scene_cfg(188);
    let mut rng = Rng::new(cfg.seed);
    let (mut e, _, _, _) = drive_to_first_digit_click(&cfg, &mut rng);
    e.round_index = 3;
    let pending = e.pending_digit.as_mut().unwrap();
    pending.round = 4;
    pending.expected_wells = 4;
    e.round_records = (1..=3)
        .map(|round| RoundRecord {
            round,
            predicted_slot: 1,
            accept: RoundAcceptKind::AutoVerified,
        })
        .collect();
    e.report_click_result(true);
    let (dialog, _) = render_confirm_dialog(&cfg, &mut rng);
    let (shifted, _) = render_confirm_dialog(
        &SceneConfig {
            popup_x: cfg.popup_x + 32,
            ..cfg
        },
        &mut rng,
    );
    let covered = RgbaImage::new(cfg.frame_w, cfg.frame_h);
    let blank = RgbaImage::from_pixel(cfg.frame_w, cfg.frame_h, Rgba([52, 58, 72, 255]));
    for frame in [&shifted, &dialog, &covered, &dialog] {
        assert_eq!(e.step(frame, 16), EngineAction::None);
        assert_eq!(e.phase(), Phase::TrackingShuffle);
    }
    assert_eq!(e.step(&dialog, 16), EngineAction::None);
    assert_eq!(e.phase(), Phase::WaitingConfirm);
    assert_eq!(
        e.round_records()[3].accept,
        RoundAcceptKind::ConfirmTransition
    );
    assert!(e.answers().is_empty());
    assert_eq!(e.step(&covered, 16), EngineAction::None);
    assert_eq!(e.step(&dialog, 16), EngineAction::None);
    assert!(matches!(
        e.step(&dialog, 16),
        EngineAction::ClickConfirm { .. }
    ));
    e.report_click_result(true);
    for _ in 0..2 {
        assert_eq!(e.step(&blank, 16), EngineAction::None);
    }
    assert_eq!(e.completed_runs(), 0);
    assert_eq!(e.observed_completions, 1);
}

#[test]
fn repeated_colour_hint_cannot_lock_from_one_display_frame() {
    let mut cfg = base_scene_cfg(176);
    cfg.eyes_only = true;
    let mut rng = Rng::new(cfg.seed);
    let pos = tracker::canonical_slot_xs().map(|x| (x, 0.52));
    let img = render_popup_frame_on(
        &render_score(&cfg, &[], false),
        &cfg,
        &pos,
        None,
        Some(2),
        &mut rng,
    );
    let mut e = MushroomEngine::new();
    for _ in 0..3 {
        e.step(&img, 16);
    }
    assert_eq!(e.phase(), Phase::LockingTarget);
    e.step(&img, 16);
    assert_eq!(e.target_slot(), Some(2));
}

#[test]
fn hidden_receiver_checks_mushroom_four_digits_then_confirmation() {
    use crate::input::tests::HiddenWindow;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::{HiDpi::*, WindowsAndMessaging::*};
    // Create and read the receiver in physical client pixels. The smaller
    // receiver test below covers a DPI-virtualized logical coordinate space.
    struct RestoreDpi(DPI_AWARENESS_CONTEXT);
    impl Drop for RestoreDpi {
        fn drop(&mut self) {
            unsafe { SetThreadDpiAwarenessContext(self.0) };
        }
    }
    let _dpi = RestoreDpi(unsafe {
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2)
    });
    let root = HiddenWindow::create(HWND::default());
    unsafe {
        SetWindowPos(root.0, None, 0, 0, 960, 624, SWP_NOACTIVATE | SWP_NOZORDER).unwrap();
    }
    let binding = Arc::new(WindowBinding::for_hidden_window(root.0, root.0));
    let snapshot = binding.snapshot().unwrap();
    let output = Arc::new(OutputGate::default());
    let cancel = Arc::new(AtomicBool::new(false));
    let ([left, top, width, height], size) = central_region(snapshot.target()).unwrap();
    assert!(left > 0 && top > 0);
    let mut cfg = base_scene_cfg(0x51A7_0001);
    cfg.frame_w = width;
    cfg.frame_h = height;
    cfg.noise_level = 0;
    let mut received = 0;
    simulate_with_receiver(&cfg, |step, x, y| {
        assert_eq!(step, received + 1);
        assert!(x < width && y < height);
        assert!(!unsafe { IsWindowVisible(root.0) }.as_bool());
        send_click(
            &binding,
            &snapshot,
            &output,
            size,
            Instant::now(),
            (left + x) as i32,
            (top + y) as i32,
            ClickMode::Background,
            &cancel,
        )
        .map_err(|(outcome, err)| format!("step {step} {outcome:?} {err:#}"))?;
        let expected = (((top + y) << 16) | (left + x)) as isize;
        let mut msg = MSG::default();
        let mut events = Vec::new();
        while unsafe { PeekMessageW(&mut msg, root.0, WM_MOUSEFIRST, WM_MOUSELAST, PM_REMOVE) }
            .as_bool()
        {
            events.push((msg.message, msg.lParam.0));
        }
        assert_eq!(
            events,
            [
                (WM_MOUSEMOVE, expected),
                (WM_LBUTTONDOWN, expected),
                (WM_LBUTTONUP, expected)
            ]
        );
        received += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!(received, 5);
    assert!(!unsafe { IsWindowVisible(root.0) }.as_bool());
}

#[test]
fn hidden_receiver_checks_mushroom_click_order_expiry_and_cancellation() {
    use crate::input::tests::HiddenWindow;
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::*;
    let root = HiddenWindow::create(HWND::default());
    let binding = Arc::new(WindowBinding::for_hidden_window(root.0, root.0));
    let snapshot = binding.snapshot().unwrap();
    let output = Arc::new(OutputGate::default());
    let cancel = Arc::new(AtomicBool::new(false));
    let size = crate::workflow::platform::client_size(snapshot.target()).unwrap();
    // The hidden receiver can be DPI unaware. Send physical client pixels,
    // then inspect queued messages in the receiver's logical coordinates.
    use windows::Win32::Foundation::POINT;
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    use windows::Win32::UI::HiDpi::LogicalToPhysicalPointForPerMonitorDPI;
    let physical = |mut pt: POINT| {
        assert!(unsafe { ClientToScreen(root.0, &mut pt) }.as_bool());
        assert!(unsafe { LogicalToPhysicalPointForPerMonitorDPI(root.0, &mut pt) }.as_bool());
        pt
    };
    let origin = physical(POINT::default());
    let position = physical(POINT { x: 12, y: 17 });
    let send = |start| {
        send_click(
            &binding,
            &snapshot,
            &output,
            size,
            start,
            position.x - origin.x,
            position.y - origin.y,
            ClickMode::Background,
            &cancel,
        )
    };
    let messages = || {
        let mut msg = MSG::default();
        let mut seen = Vec::new();
        while unsafe { PeekMessageW(&mut msg, root.0, WM_MOUSEFIRST, WM_MOUSELAST, PM_REMOVE) }
            .as_bool()
        {
            seen.push((msg.message, msg.lParam.0));
        }
        seen
    };
    assert!(!unsafe { IsWindowVisible(root.0) }.as_bool());
    cancel.store(true, Ordering::Release);
    assert_eq!(
        send(Instant::now()).unwrap_err().0,
        ClickDispatchOutcome::NotDispatched
    );
    cancel.store(false, Ordering::Release);
    let hold = output.begin_workflow().unwrap();
    assert_eq!(
        send(Instant::now()).unwrap_err().0,
        ClickDispatchOutcome::NotDispatched
    );
    drop(hold);
    assert_eq!(
        send(Instant::now() - MAX_DOWN_AGE - Duration::from_millis(1))
            .unwrap_err()
            .0,
        ClickDispatchOutcome::NotDispatched
    );
    assert!(messages().is_empty());
    // The movement may be posted, but the deadline will pass before down.
    assert_eq!(
        send(Instant::now() - MAX_DOWN_AGE + Duration::from_millis(20))
            .unwrap_err()
            .0,
        ClickDispatchOutcome::NotDispatched
    );
    assert!(messages().iter().all(|m| m.0 == WM_MOUSEMOVE));
    send(Instant::now()).unwrap();
    let point = 17 << 16 | 12;
    assert_eq!(
        messages(),
        [
            (WM_MOUSEMOVE, point),
            (WM_LBUTTONDOWN, point),
            (WM_LBUTTONUP, point)
        ]
    );
    assert!(!unsafe { IsWindowVisible(root.0) }.as_bool());
}

#[test]
fn stale_pixels_cannot_change_geometry_clear_capture_loss_or_erase_a_receipt() {
    let cfg = base_scene_cfg(2027);
    let mut rng = Rng::new(cfg.seed);
    let (mut engine, _, _, _) = drive_to_first_digit_click(&cfg, &mut rng);
    engine.report_click_result(true);
    let receipt = render_score(&cfg, &[3], false);
    assert_eq!(engine.step(&receipt, 20), EngineAction::None);
    let seq = engine.last_frame_seq.unwrap();
    let now = engine.last_now_ms.unwrap();
    let stale = RgbaImage::new(2, 2);
    assert_eq!(
        engine.step_observed(FrameObservation {
            frame: &stale,
            now_ms: now + 5,
            frame_seq: seq,
            source: FrameSource::Live,
        }),
        EngineAction::None
    );
    assert_eq!(engine.phase(), Phase::TrackingShuffle);
    assert_eq!(engine.pending_digit.unwrap().well_confirm_streak, 1);
    engine.report_capture_failure(now + 10);
    engine.step_observed(FrameObservation {
        frame: &receipt,
        now_ms: now + 20,
        frame_seq: seq + 1,
        source: FrameSource::SharedCache,
    });
    engine.report_capture_failure(now + 10 + CAPTURE_UNAVAILABLE_TIMEOUT_MS);
    assert_eq!(
        engine.last_end_reason(),
        Some(SessionEndReason::CaptureUnavailable)
    );
}

#[test]
fn digit_retry_needs_continuous_button_observations_but_preserves_a_late_receipt() {
    let cfg = base_scene_cfg(293);
    let receipt = render_score(&cfg, &[3], false);
    for outcome in [
        ClickDispatchOutcome::Sent,
        ClickDispatchOutcome::NotDispatched,
        ClickDispatchOutcome::MaybeDispatched,
    ] {
        for received in [true, false] {
            let mut rng = Rng::new(cfg.seed);
            let (mut e, enabled, _, _) = drive_to_first_digit_click(&cfg, &mut rng);
            e.report_click_outcome(outcome);
            let start = e.last_now_ms.unwrap();
            e.report_capture_failure(start + 120);
            e.report_capture_failure(start + 420);
            // The last failed read is recent. The last valid button observation is old.
            if received {
                assert_eq!(e.step(&receipt, 480), EngineAction::None);
                assert_eq!(e.step(&receipt, 25), EngineAction::None);
                assert_eq!(e.score, [3, 0, 0, 0]);
                assert_eq!(e.answers() == [3], outcome == ClickDispatchOutcome::Sent);
            } else {
                assert_eq!(e.step(&enabled, 480), EngineAction::None, "{outcome:?}");
                assert_eq!(e.phase(), Phase::LockingTarget);
            }
            assert!(e.pending_digit.is_none());
        }
    }
}

#[test]
fn closed_button_window_cannot_replay_a_digit_but_a_late_receipt_still_counts() {
    let cfg = base_scene_cfg(293);
    let disabled = render_score(&cfg, &[], false);
    let receipt = render_score(&cfg, &[3], false);
    for received in [false, true] {
        let mut rng = Rng::new(cfg.seed);
        let (mut e, enabled, _, _) = drive_to_first_digit_click(&cfg, &mut rng);
        e.report_click_result(true);
        for _ in 0..2 {
            assert_eq!(e.step(&disabled, 30), EngineAction::None);
        }
        if received {
            for _ in 0..2 {
                assert_eq!(e.step(&receipt, 30), EngineAction::None);
            }
            assert_eq!(e.answers(), &[3]);
        } else {
            assert_eq!(e.step(&enabled, 30), EngineAction::None);
            assert_eq!(e.phase(), Phase::LockingTarget);
            assert!(e.answers().is_empty());
        }
        assert!(e.pending_digit.is_none());
    }
}

#[test]
fn consecutive_capture_timeouts_clear_panel_and_publish_each_end_once() {
    let mut snapshot = Snapshot::default();
    let mut engine = MushroomEngine::new();
    for n in 1..=2 {
        engine.phase = Phase::WaitingConfirm;
        engine.score = [4, 2, 1, 2];
        engine.completed_runs = 3;
        snapshot.fps = 60.0;
        let start = n * 10_000;
        engine.report_capture_failure(start);
        assert_eq!(publish_session_end(&mut engine), None);
        assert_eq!(
            snapshot.capture_failed(&engine, "missing".into()),
            2 * n - 1
        );
        assert_eq!(snapshot.score, [4, 2, 1, 2]);
        assert_eq!(snapshot.fps, 0.0);
        engine.report_capture_failure(start + CAPTURE_UNAVAILABLE_TIMEOUT_MS);
        assert_eq!(
            publish_session_end(&mut engine),
            Some(SessionEndReason::CaptureUnavailable)
        );
        assert_eq!(publish_session_end(&mut engine), None);
        assert_eq!(snapshot.capture_failed(&engine, "timeout".into()), 2 * n);
        assert_eq!(snapshot.phase, Phase::WaitingPopup);
        assert_eq!(snapshot.score, [0; 4]);
        assert_eq!(snapshot.completed_runs, 3);
        assert!(!snapshot.popup_visible);
    }
}

#[test]
fn long_gaps_break_score_dialog_retry_and_dismissal_evidence() {
    let cfg = base_scene_cfg(314);
    let mut rng = Rng::new(cfg.seed);
    let (mut e, _, _, _) = drive_to_first_digit_click(&cfg, &mut rng);
    let receipt = render_score(&cfg, &[3], false);
    let gap = MAX_STILL_CONTINUITY_GAP_MS as u32 + 1;
    e.report_click_result(true);
    assert_eq!(e.step(&receipt, 20), EngineAction::None);
    // A repeated image advances the clock but cannot bridge the missing interval.
    e.step_observed(FrameObservation {
        frame: &receipt,
        now_ms: e.last_now_ms.unwrap() + 200,
        frame_seq: e.last_frame_seq.unwrap(),
        source: FrameSource::Live,
    });
    assert_eq!(e.step(&receipt, gap), EngineAction::None);
    assert!(e.answers().is_empty());
    assert_eq!(e.step(&receipt, 20), EngineAction::None);
    assert_eq!(e.answers(), &[3]);

    let mut e = MushroomEngine::new();
    e.phase = Phase::WaitingConfirm;
    let (dialog, _) = render_confirm_dialog(&cfg, &mut rng);
    let blank = RgbaImage::from_pixel(cfg.frame_w, cfg.frame_h, Rgba([40, 44, 52, 255]));
    assert_eq!(e.step(&dialog, 20), EngineAction::None);
    assert_eq!(e.step(&dialog, gap), EngineAction::None);
    assert!(matches!(
        e.step(&dialog, 20),
        EngineAction::ClickConfirm { .. }
    ));
    e.report_click_result(true);
    assert_eq!(e.step(&dialog, 210), EngineAction::None);
    assert_eq!(e.step(&dialog, gap), EngineAction::None);
    assert!(matches!(
        e.step(&dialog, 20),
        EngineAction::ClickConfirm { .. }
    ));
    e.report_click_result(true);
    assert_eq!(e.step(&blank, 20), EngineAction::None);
    assert_eq!(e.step(&blank, gap), EngineAction::None);
    assert_eq!(e.phase(), Phase::WaitingConfirm);
    assert_eq!(e.step(&blank, 20), EngineAction::None);
    assert_eq!(e.phase(), Phase::WaitingPopup);
}

#[test]
fn spotlight_resumes_after_long_capture_loss_by_reacquiring_the_marker() {
    let frame = fixture(include_bytes!(
        "../../tests/fixtures/mushroom-video-arrow.png"
    ));
    let mut e = MushroomEngine::new();
    for _ in 0..4 {
        e.step(&frame, 16);
    }
    assert_eq!(e.phase(), Phase::TrackingShuffle);
    e.report_capture_failure(e.last_now_ms.unwrap() + 20);
    assert_eq!(e.step(&frame, 400), EngineAction::None);
    assert_eq!(e.phase(), Phase::LockingTarget);
    assert!(e.tracker.is_none());
    for _ in 0..4 {
        e.step(&frame, 16);
    }
    assert_eq!(e.phase(), Phase::TrackingShuffle);
    assert_eq!(e.target_slot(), Some(4));
}
