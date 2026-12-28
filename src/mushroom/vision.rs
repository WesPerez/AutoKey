//! Fast, color-invariant visual detectors for the central Fiona mushroom popup:
//! popup bounding box localization, initial marked-target detection (arrow + eyes + halo),
//! top 4-well digit counter, and post-completion "確認" button localization.

use image::RgbaImage;

/// Normalized horizontal centers of the 4 mushroom slots and 4 bottom buttons (`1..=4`).
pub(crate) const SLOT_NORM_XS: [f32; 4] = [0.145, 0.382, 0.618, 0.855];
/// Normalized vertical center of the 4 bottom digit buttons (`1..=4`).
pub(crate) const BUTTON_NORM_Y: f32 = 0.895;
/// Canonical popup aspect ratio (`width / height`), measured from both reference & HD video.
pub(crate) const POPUP_ASPECT: f32 = 1.466;

/// Detected popup rectangle in the captured ROI's pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PopupRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl PopupRect {
    /// Return the pixel center of bottom digit button `slot` (`1..=4`) in ROI coordinates.
    pub(crate) fn button_center(&self, slot: u8) -> (u32, u32) {
        let idx = slot.clamp(1, 4) as usize - 1;
        let cx = self.x + ((self.w as f32) * SLOT_NORM_XS[idx]).round() as u32;
        let cy = self.y + ((self.h as f32) * BUTTON_NORM_Y).round() as u32;
        (cx, cy)
    }

    /// Return the normalized resting slot x-coordinates in a stage buffer of width `buf_w`.
    pub(crate) fn slot_xs_in(&self, buf_w: u32) -> [f32; 4] {
        [
            buf_w as f32 * SLOT_NORM_XS[0],
            buf_w as f32 * SLOT_NORM_XS[1],
            buf_w as f32 * SLOT_NORM_XS[2],
            buf_w as f32 * SLOT_NORM_XS[3],
        ]
    }
}

/// Result of detecting which mushroom slot (`1..=4`) is initially marked as Fiona.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct TargetDetection {
    /// 1-indexed slot (`1..=4`).
    pub slot: u8,
    /// Combined confidence score (`0.0..=1.0+`).
    pub confidence: f32,
    /// Strongest cue that triggered (`"arrow"`, `"eyes"`, or `"halo"`).
    pub cue: &'static str,
}

/// Visibility classification of a region based on platform `alpha == 0` occlusion masking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RegionVisibility {
    /// Region is sufficiently unobscured to trust negative ("absent") decisions.
    Clear,
    /// Region is partially masked by an overlay (`alpha == 0` >= 12% and < 85%).
    PartiallyOccluded,
    /// Region is predominantly masked (`alpha == 0` >= 85% or empty).
    FullyOccluded,
}

/// Classify occlusion coverage of `region` (`[x, y, w, h]`) in `frame` by sampling `alpha == 0`.
pub(crate) fn region_visibility(frame: &RgbaImage, region: [u32; 4]) -> RegionVisibility {
    let (fw, fh) = frame.dimensions();
    let [rx, ry, rw, rh] = region;
    if fw == 0 || fh == 0 || rw == 0 || rh == 0 {
        return RegionVisibility::FullyOccluded;
    }
    let x0 = rx.min(fw.saturating_sub(1));
    let y0 = ry.min(fh.saturating_sub(1));
    let x1 = rx.saturating_add(rw).min(fw);
    let y1 = ry.saturating_add(rh).min(fh);
    if x1 <= x0 || y1 <= y0 {
        return RegionVisibility::FullyOccluded;
    }
    let step_x = ((x1 - x0) / 24).max(1) as usize;
    let step_y = ((y1 - y0) / 16).max(1) as usize;
    let raw = frame.as_raw();
    let stride = fw as usize * 4;
    let mut total = 0u32;
    let mut masked = 0u32;
    let mut y = y0 as usize;
    while y < y1 as usize {
        let row_off = y * stride;
        let mut x = x0 as usize;
        while x < x1 as usize {
            total += 1;
            if raw[row_off + x * 4 + 3] == 0 {
                masked += 1;
            }
            x += step_x;
        }
        y += step_y;
    }
    if total == 0 {
        return RegionVisibility::FullyOccluded;
    }
    let frac = masked as f32 / total as f32;
    if frac >= 0.85 {
        RegionVisibility::FullyOccluded
    } else if frac >= 0.12 {
        RegionVisibility::PartiallyOccluded
    } else {
        RegionVisibility::Clear
    }
}

/// Classify occlusion of a popup rectangle inside `frame`.
pub(crate) fn popup_region_visibility(frame: &RgbaImage, rect: PopupRect) -> RegionVisibility {
    region_visibility(frame, [rect.x, rect.y, rect.w, rect.h])
}

/// Classify local occlusion around a specific bottom digit button (`slot` 1..=4).
/// Catches small overlapping windows/tooltips even when total popup occlusion is below 12%,
/// and strictly verifies that the exact click landing patch around `(cx, cy)` has zero masked pixels.
pub(crate) fn button_region_visibility(
    frame: &RgbaImage,
    rect: PopupRect,
    slot: u8,
) -> RegionVisibility {
    let (cx, cy) = rect.button_center(slot);
    let half_w = ((rect.w as f32 * 0.085).round() as u32).max(8);
    let half_h = ((rect.h as f32 * 0.055).round() as u32).max(6);
    let x0 = cx.saturating_sub(half_w);
    let y0 = cy.saturating_sub(half_h);
    let coarse = region_visibility(frame, [x0, y0, half_w * 2, half_h * 2]);
    if coarse != RegionVisibility::Clear {
        return coarse;
    }
    if point_patch_has_occlusion(frame, cx, cy, 5) {
        return RegionVisibility::PartiallyOccluded;
    }
    RegionVisibility::Clear
}

/// Shared exact pixel rectangles `[x, y, w, h]` of the 4 score wells inside `popup`.
/// Used by both `count_filled_wells` and `wells_region_visibility` so occlusion checks
/// inspect the exact same geometry as score-well reading.
pub(crate) fn score_well_rects(popup: PopupRect) -> [[u32; 4]; 4] {
    let pw = popup.w as f32;
    let ph = popup.h as f32;
    let wy0 = popup.y + (ph * 0.165) as u32;
    let wy1 = popup.y + (ph * 0.245) as u32;
    let wx0 = popup.x + (pw * 0.402) as u32;
    let wx1 = popup.x + (pw * 0.598) as u32;
    let cell_w = ((wx1.saturating_sub(wx0)) / 4).max(1);
    let cell_h = wy1.saturating_sub(wy0).max(1);
    std::array::from_fn(|i| {
        let i = i as u32;
        let cx0 = wx0 + i * (wx1 - wx0) / 4 + cell_w / 8;
        let cx1 = (wx0 + (i + 1) * (wx1 - wx0) / 4).saturating_sub(cell_w / 8);
        [cx0, wy0, cx1.saturating_sub(cx0).max(1), cell_h]
    })
}

/// Classify local occlusion over each of the 4 score wells individually using the exact
/// geometry shared with `count_filled_wells`. If ANY single well is occluded, returns non-Clear.
pub(crate) fn wells_region_visibility(frame: &RgbaImage, rect: PopupRect) -> RegionVisibility {
    let mut all_full = true;
    let mut any_occluded = false;
    for cell in score_well_rects(rect) {
        match region_visibility(frame, cell) {
            RegionVisibility::Clear => {
                all_full = false;
            }
            RegionVisibility::PartiallyOccluded => {
                all_full = false;
                any_occluded = true;
            }
            RegionVisibility::FullyOccluded => {
                any_occluded = true;
            }
        }
    }
    if !any_occluded {
        RegionVisibility::Clear
    } else if all_full {
        RegionVisibility::FullyOccluded
    } else {
        RegionVisibility::PartiallyOccluded
    }
}

/// Classify local occlusion immediately around a detected confirm button center.
pub(crate) fn confirm_point_visibility(frame: &RgbaImage, cx: u32, cy: u32) -> RegionVisibility {
    let (w, h) = frame.dimensions();
    if w < 160 || h < 120 {
        return RegionVisibility::FullyOccluded;
    }
    let half_w = ((w as f32 * 0.05).round() as u32).max(12);
    let half_h = ((h as f32 * 0.035).round() as u32).max(8);
    let x0 = cx.saturating_sub(half_w);
    let y0 = cy.saturating_sub(half_h);
    let coarse = region_visibility(frame, [x0, y0, half_w * 2, half_h * 2]);
    if coarse != RegionVisibility::Clear {
        return coarse;
    }
    if point_patch_has_occlusion(frame, cx, cy, 5) {
        return RegionVisibility::PartiallyOccluded;
    }
    RegionVisibility::Clear
}

/// Return true if any pixel in the `(2*radius+1)^2` patch centered on `(cx, cy)` is occluded (alpha == 0).
fn point_patch_has_occlusion(frame: &RgbaImage, cx: u32, cy: u32, radius: u32) -> bool {
    let (w, h) = frame.dimensions();
    if w == 0 || h == 0 || cx >= w || cy >= h {
        return true;
    }
    let x0 = cx.saturating_sub(radius);
    let y0 = cy.saturating_sub(radius);
    let x1 = cx.saturating_add(radius).min(w - 1);
    let y1 = cy.saturating_add(radius).min(h - 1);
    let raw = frame.as_raw();
    let stride = w as usize * 4;
    for y in y0..=y1 {
        let row_off = y as usize * stride;
        for x in x0..=x1 {
            if raw[row_off + x as usize * 4 + 3] == 0 {
                return true;
            }
        }
    }
    false
}

/// Classify occlusion of the central confirmation-button search band inside `frame`.
pub(crate) fn confirm_region_visibility(frame: &RgbaImage) -> RegionVisibility {
    let (w, h) = frame.dimensions();
    if w < 160 || h < 120 {
        return RegionVisibility::FullyOccluded;
    }
    let x0 = w * 22 / 100;
    let y0 = h * 32 / 100;
    let rw = (w * 56 / 100).max(1);
    let rh = (h * 54 / 100).max(1);
    region_visibility(frame, [x0, y0, rw, rh])
}

/// Inspect a cropped bottom-right corner patch for a compact high-contrast countdown/alert card.
/// Strictly advisory: used as a candidate warmup signal without real-sample calibration.
pub(crate) fn detect_countdown_warmup_patch(patch: &RgbaImage) -> bool {
    let (rw, rh) = patch.dimensions();
    if rw < 40 || rh < 24 {
        return false;
    }
    detect_countdown_warmup_in_rect(patch, [0, 0, rw, rh])
}

pub(super) fn detect_countdown_warmup_in_rect(frame: &RgbaImage, rect: [u32; 4]) -> bool {
    let (w, h) = frame.dimensions();
    let [x0, y0, rw, rh] = rect;
    if rw < 40 || rh < 24 || x0 >= w || y0 >= h {
        return false;
    }
    let x1 = x0.saturating_add(rw).min(w);
    let y1 = y0.saturating_add(rh).min(h);
    let eff_w = x1.saturating_sub(x0);
    let eff_h = y1.saturating_sub(y0);
    if eff_w < 40 || eff_h < 24 {
        return false;
    }
    if region_visibility(frame, [x0, y0, eff_w, eff_h]) != RegionVisibility::Clear {
        return false;
    }
    let raw = frame.as_raw();
    let stride = w as usize * 4;
    let mut total = 0u32;
    let mut dark_panel = 0u32;
    let mut warm_accent = 0u32;
    let step_x = (eff_w / 28).max(1) as usize;
    let step_y = (eff_h / 18).max(1) as usize;
    let mut y = y0 as usize;
    while y < y1 as usize {
        let row_off = y * stride;
        let mut x = x0 as usize;
        while x < x1 as usize {
            let off = row_off + x * 4;
            if raw[off + 3] != 0 {
                let r = raw[off];
                let g = raw[off + 1];
                let b = raw[off + 2];
                let lum = (u16::from(r) + u16::from(g) + u16::from(b)) / 3;
                total += 1;
                if lum <= 72 {
                    dark_panel += 1;
                }
                if r >= 185 && g >= 115 && b <= 95 && r.saturating_sub(b) >= 95 {
                    warm_accent += 1;
                }
            }
            x += step_x;
        }
        y += step_y;
    }
    if total < 24 {
        return false;
    }
    let dark_frac = dark_panel as f32 / total as f32;
    let warm_frac = warm_accent as f32 / total as f32;
    (0.18..=0.82).contains(&dark_frac) && (0.04..=0.45).contains(&warm_frac)
}

/// Detect the central mushroom popup and return its bounding rectangle inside `frame`.
///
/// Works at any resolution, DPI scale, or slight position offset by locating the iconic
/// 4 dark top score wells via an integral image, then verifying popup structure
/// (aspect-consistent dark wells + non-noise layout) and reconstructing the outer popup rect.
pub(crate) fn locate_popup(frame: &RgbaImage) -> Option<PopupRect> {
    thread_local! {
        static BUFFERS: std::cell::RefCell<PopupBuffers> = Default::default();
    }
    BUFFERS.with(|b| locate_with_buffers(frame, &mut b.borrow_mut()))
}

// Bounded by the 480-pixel search scale. Reuse allocations on the capture thread.
#[derive(Default)]
struct PopupBuffers {
    dark_int: Vec<u32>,
    candidates: Vec<(f32, u32, u32, u32, u32)>,
    dark_cols: Vec<bool>,
}

fn locate_with_buffers(frame: &RgbaImage, buffers: &mut PopupBuffers) -> Option<PopupRect> {
    let PopupBuffers {
        dark_int,
        candidates,
        dark_cols,
    } = buffers;
    candidates.clear();
    let (w, h) = frame.dimensions();
    if w < 160 || h < 120 {
        return None;
    }
    let scale = (480.0 / w.max(h) as f32).min(1.0);
    let sw = (w as f32 * scale).round().max(1.0) as u32;
    let sh = (h as f32 * scale).round().max(1.0) as u32;
    // Only the upper half (y <= 48%) is searched for the 4 top score wells; sampling directly
    // from the source RGBA buffer avoids full-frame Triangle resize allocation on every frame.
    let sh_scan = ((sh * 48 / 100) + 2).min(sh);
    let mut x_map = [0usize; 480];
    for (x, dst) in x_map.iter_mut().take(sw as usize).enumerate() {
        *dst = (((x as f32 + 0.5) / scale) as u32).min(w - 1) as usize;
    }
    let mut y_map = [0usize; 233];
    for (y, dst) in y_map.iter_mut().take(sh_scan as usize).enumerate() {
        *dst = (((y as f32 + 0.5) / scale) as u32).min(h - 1) as usize;
    }
    let raw = frame.as_raw();
    let src_stride = w as usize * 4;

    let stride = sw as usize + 1;
    dark_int.resize(stride * (sh_scan as usize + 1), 0);
    dark_int[..stride].fill(0);
    let mut row_dark_prefix = [0u32; 233];
    for y in 0..sh_scan {
        let row_off = y_map[y as usize] * src_stride;
        let mut row = 0u32;
        let dst_row = (y as usize + 1) * stride;
        dark_int[dst_row] = 0;
        let prev_row = y as usize * stride;
        for x in 0..sw {
            let off = row_off + x_map[x as usize] * 4;
            let gray =
                (u16::from(raw[off]) + u16::from(raw[off + 1]) + u16::from(raw[off + 2])) / 3;
            row += u32::from(gray < 48);
            dark_int[dst_row + x as usize + 1] = dark_int[prev_row + x as usize + 1] + row;
        }
        row_dark_prefix[y as usize + 1] = row_dark_prefix[y as usize] + row;
    }

    let dark_sum = |x: u32, y: u32, bw: u32, bh: u32| -> u32 {
        let x2 = x + bw;
        let y2 = y + bh;
        dark_int[y2 as usize * stride + x2 as usize] + dark_int[y as usize * stride + x as usize]
            - dark_int[y as usize * stride + x2 as usize]
            - dark_int[y2 as usize * stride + x as usize]
    };

    // Search for the 4-well horizontal group in the upper-middle band of the ROI.
    // Supports both tightly cropped popups (bw ~ sw/24) and full-client center crops (bw ~ sw/56).
    let min_bw = (sw / 60).max(5);
    let max_bw = (sw / 16).max(min_bw + 1);
    // Retain top distinct candidates so unified structural validation (wells + stage floor +
    // 4 bottom buttons) selects the winning popup rather than a single highest dark-well score.
    const MAX_POPUP_CANDS: usize = 12;
    candidates.reserve(MAX_POPUP_CANDS);

    for bw in min_bw..=max_bw {
        let bh = ((bw as f32) * 0.92).round().max(8.0) as u32;
        let gap = ((bw as f32) * 0.24).round().max(2.0) as u32;
        let gw = bw * 4 + gap * 3;
        if gw >= sw * 45 / 100 {
            continue;
        }
        let x_lo = sw * 22 / 100;
        let x_hi = (sw * 78 / 100).saturating_sub(gw);
        let y_lo = sh * 3 / 100;
        let y_hi = (sh * 45 / 100).min(sh_scan).saturating_sub(bh);
        if x_hi <= x_lo || y_hi <= y_lo {
            continue;
        }
        let well_area = (bw * bh) as f32;
        let inv_well = 1.0 / well_area;
        let inv_gap = 1.0 / (gap * bh) as f32;
        let min_band_dark = (well_area * (0.48 * 3.0 + 0.28)).floor() as u32;
        let step_w = bw + gap;
        let min_well_px = (well_area * 0.28) as u32;
        let hit_well_px = (well_area * 0.48) as u32;
        for y in (y_lo..=y_hi).step_by(2) {
            if row_dark_prefix[(y + bh) as usize] - row_dark_prefix[y as usize] < min_band_dark {
                continue;
            }
            let y_top = y as usize * stride;
            let y_bot = (y + bh) as usize * stride;
            for x in (x_lo..=x_hi).step_by(2) {
                // Fast pre-check on well 0 and well 1 before touching the remaining wells/gaps.
                let x0 = x as usize;
                let n0 = dark_int[y_bot + x0 + bw as usize] + dark_int[y_top + x0]
                    - dark_int[y_top + x0 + bw as usize]
                    - dark_int[y_bot + x0];
                if n0 < min_well_px {
                    continue;
                }
                let x1 = (x + step_w) as usize;
                let n1 = dark_int[y_bot + x1 + bw as usize] + dark_int[y_top + x1]
                    - dark_int[y_top + x1 + bw as usize]
                    - dark_int[y_bot + x1];
                if n1 < min_well_px {
                    continue;
                }
                let mut dark_wells = usize::from(n0 > hit_well_px) + usize::from(n1 > hit_well_px);
                if dark_wells == 0 {
                    continue;
                }
                let n2 = dark_sum(x + 2 * step_w, y, bw, bh);
                if n2 < min_well_px {
                    continue;
                }
                dark_wells += usize::from(n2 > hit_well_px);
                if dark_wells < 2 {
                    continue;
                }
                let n3 = dark_sum(x + 3 * step_w, y, bw, bh);
                if n3 < min_well_px {
                    continue;
                }
                dark_wells += usize::from(n3 > hit_well_px);
                if dark_wells < 3 {
                    continue;
                }
                let f0 = n0 as f32 * inv_well;
                let f1 = n1 as f32 * inv_well;
                let f2 = n2 as f32 * inv_well;
                let f3 = n3 as f32 * inv_well;
                let min_well = f0.min(f1).min(f2).min(f3);
                if min_well < 0.28 {
                    continue;
                }
                let well_sum = f0 + f1 + f2 + f3;
                // Verify gaps between wells are brighter/lighter than the dark wells themselves
                // individually AND on average (prevents matching a uniform solid dark rectangle!).
                let g0 = dark_sum(x + bw, y, gap, bh) as f32 * inv_gap;
                let g1 = dark_sum(x + step_w + bw, y, gap, bh) as f32 * inv_gap;
                let g2 = dark_sum(x + 2 * step_w + bw, y, gap, bh) as f32 * inv_gap;
                let avg_well = well_sum / 4.0;
                let avg_gap = (g0 + g1 + g2) / 3.0;
                let max_gap = g0.max(g1).max(g2);
                if avg_well - avg_gap < 0.16 || avg_well - max_gap < 0.08 {
                    continue;
                }
                // Slight preference for horizontally centered well groups.
                let center_x = (x + gw / 2) as f32 / sw as f32;
                let center_penalty = (center_x - 0.5).abs() * 0.35;
                let four_bonus = if dark_wells == 4 { 0.22 } else { 0.0 };
                // Slight preference for larger bw when two scales tie, preventing 3-well sub-matches.
                let size_bonus = (bw as f32 / max_bw as f32) * 0.12;
                let score = avg_well
                    + min_well * 0.35
                    + (avg_well - avg_gap) * 0.90
                    + four_bonus
                    + size_bonus
                    - center_penalty;
                if score < 1.05 {
                    continue;
                }
                let cand = (score, x, y, gw, bh);
                if let Some(existing) = candidates.iter_mut().find(|c| {
                    c.1.abs_diff(x) <= 8 && c.2.abs_diff(y) <= 8 && c.3.abs_diff(gw) <= 10
                }) {
                    if score > existing.0 {
                        *existing = cand;
                    }
                } else if candidates.len() < MAX_POPUP_CANDS {
                    candidates.push(cand);
                } else if let Some((min_idx, min_c)) = candidates
                    .iter()
                    .enumerate()
                    .min_by(|(_, a), (_, b)| a.0.total_cmp(&b.0))
                {
                    if score > min_c.0 {
                        candidates[min_idx] = cand;
                    }
                }
            }
        }
    }

    if candidates.is_empty() {
        return None;
    }
    candidates.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
    let inv_scale = 1.0 / scale;

    for &(_score, gx, gy, gw, bh) in candidates.iter() {
        // Refine the exact left/right bounds of the 4-well dark group at 1px resolution in `small`
        // so integer `bw`/`gap` quantization never underestimates popup width at higher resolutions.
        let pad_x = (gw / 24).clamp(1, 3);
        let scan_x0 = gx.saturating_sub(pad_x);
        let scan_x1 = (gx + gw + pad_x).min(sw);
        let scan_y0 = gy + bh / 5;
        let scan_y1 = (gy + bh - bh / 5).min(sh_scan).max(scan_y0 + 1);
        let scan_h = (scan_y1 - scan_y0) as f32;
        dark_cols.clear();
        dark_cols.reserve((scan_x1 - scan_x0) as usize);
        for x in scan_x0..scan_x1 {
            let mut cnt = 0u32;
            let sx = x_map[x as usize] * 4;
            for y in scan_y0..scan_y1 {
                let off = y_map[y as usize] * src_stride + sx;
                let gray =
                    (u16::from(raw[off]) + u16::from(raw[off + 1]) + u16::from(raw[off + 2])) / 3;
                cnt += u32::from(gray < 48);
            }
            dark_cols.push(cnt as f32 / scan_h >= 0.45);
        }
        let (ref_gx, ref_gw) = match (
            dark_cols.iter().position(|&d| d),
            dark_cols.iter().rposition(|&d| d),
        ) {
            (Some(l), Some(r))
                if r > l
                    && ((r - l + 1) as f32) >= gw as f32 * 0.85
                    && ((r - l + 1) as f32) <= gw as f32 * 1.15 =>
            {
                (scan_x0 + l as u32, (r - l + 1) as u32)
            }
            _ => (gx, gw),
        };

        // In canonical popup coordinates, the 4-well group spans:
        //   x: [0.404, 0.596] -> width = 0.192 * popup_w
        //   y: [0.168, 0.240] -> top = 0.168 * popup_h
        let orig_gx = ref_gx as f32 * inv_scale;
        let orig_gy = gy as f32 * inv_scale;
        let orig_gw = ref_gw as f32 * inv_scale;

        let est_pw = (orig_gw / 0.194).round();
        let est_ph = (est_pw / POPUP_ASPECT).round();
        let est_px = orig_gx + orig_gw * 0.5 - est_pw * 0.5;
        let est_py = orig_gy - est_ph * 0.168;

        if est_pw < 120.0 || est_ph < 80.0 {
            continue;
        }

        // Intersect estimated popup rect with frame bounds and verify geometric plausibility.
        let vis_x0 = est_px.max(0.0);
        let vis_y0 = est_py.max(0.0);
        let vis_x1 = (est_px + est_pw).min(w as f32);
        let vis_y1 = (est_py + est_ph).min(h as f32);
        if vis_x1 <= vis_x0 || vis_y1 <= vis_y0 {
            continue;
        }
        let vis_w = vis_x1 - vis_x0;
        let vis_h = vis_y1 - vis_y0;
        if vis_w / est_pw < 0.82 || vis_h / est_ph < 0.78 {
            continue;
        }
        let aspect = vis_w / vis_h.max(1.0);
        if !(POPUP_ASPECT * 0.78..=POPUP_ASPECT * 1.25).contains(&aspect) {
            continue;
        }

        let rx = vis_x0.round().min((w - 1) as f32) as u32;
        let ry = vis_y0.round().min((h - 1) as f32) as u32;
        let rw = (vis_w.round() as u32).min(w - rx).max(1);
        let rh = (vis_h.round() as u32).min(h - ry).max(1);
        if rw < 120 || rh < 80 {
            continue;
        }
        let rect = PopupRect {
            x: rx,
            y: ry,
            w: rw,
            h: rh,
        };
        if verify_popup_structure(frame, rect) {
            return Some(rect);
        }
    }
    None
}

/// Lightweight structural verification of a candidate `PopupRect` directly on the source RGBA
/// buffer (~360 sampled pixels, < 0.02 ms). Rejects normal game-map false positives that happen
/// to contain 3~4 dark patches in the upper half by requiring:
/// 1. A bright, low-saturation stage floor (`y in [0.58, 0.79]`, `x in [0.06, 0.94]`).
/// 2. Four uniform bottom digit buttons (`y in [0.85, 0.94]` at `SLOT_NORM_XS`), either all
///    disabled neutral gray or all active cyan/blue-green, with consistent color across all 4.
pub(crate) fn verify_popup_structure(frame: &RgbaImage, rect: PopupRect) -> bool {
    popup_button_state(frame, rect) != ButtonState::Invalid
}

pub(super) fn popup_button_state(frame: &RgbaImage, rect: PopupRect) -> ButtonState {
    let (w, h) = frame.dimensions();
    let raw = frame.as_raw();
    let stride = w as usize * 4;
    let rx = rect.x as f32;
    let ry = rect.y as f32;
    let rw = rect.w as f32;
    let rh = rect.h as f32;

    // 1. Bright low-saturation stage floor.
    let sx0 = ((rx + rw * 0.06).round().max(0.0) as u32).min(w.saturating_sub(1));
    let sx1 = ((rx + rw * 0.94).round().max(0.0) as u32).min(w);
    let sy0 = ((ry + rh * 0.58).round().max(0.0) as u32).min(h.saturating_sub(1));
    let sy1 = ((ry + rh * 0.79).round().max(0.0) as u32).min(h);
    if sx1 <= sx0 || sy1 <= sy0 {
        return ButtonState::Invalid;
    }
    let step_x = ((sx1 - sx0) / 20).max(1);
    let step_y = ((sy1 - sy0) / 10).max(1);
    let mut stage_total = 0u32;
    let mut stage_bright = 0u32;
    let mut stage_lum_sum = 0u64;
    let mut y = sy0;
    while y < sy1 {
        let row_off = y as usize * stride;
        let mut x = sx0;
        while x < sx1 {
            let off = row_off + x as usize * 4;
            let r = raw[off];
            let g = raw[off + 1];
            let b = raw[off + 2];
            let lum = (u16::from(r) + u16::from(g) + u16::from(b)) / 3;
            let sat = r.max(g).max(b) - r.min(g).min(b);
            stage_total += 1;
            stage_lum_sum += u64::from(lum);
            if lum >= 148 && sat <= 115 {
                stage_bright += 1;
            }
            x += step_x;
        }
        y += step_y;
    }
    if stage_total == 0 {
        return ButtonState::Invalid;
    }
    let stage_bright_frac = stage_bright as f32 / stage_total as f32;
    let stage_avg_lum = stage_lum_sum as f32 / stage_total as f32;
    if stage_bright_frac < 0.45 || stage_avg_lum < 150.0 {
        return ButtonState::Invalid;
    }

    button_state(frame, rect)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ButtonState {
    DisabledGray,
    EnabledCyan,
    Invalid,
}

pub(super) fn button_state(frame: &RgbaImage, rect: PopupRect) -> ButtonState {
    use ButtonState::*;
    let (w, h) = frame.dimensions();
    let raw = frame.as_raw();
    let stride = w as usize * 4;
    let (rx, ry, rw, rh) = (rect.x as f32, rect.y as f32, rect.w as f32, rect.h as f32);

    // 2. Bottom 4 digit buttons at SLOT_NORM_XS, y in [0.85, 0.94].
    let by0 = ((ry + rh * 0.85).round().max(0.0) as u32).min(h.saturating_sub(1));
    let by1 = ((ry + rh * 0.94).round().max(0.0) as u32).min(h);
    if by1 <= by0 {
        return Invalid;
    }
    let by_step = ((by1 - by0) / 5).max(1);
    let mut btn_means = [[0.0f32; 3]; 4];
    let mut gray_fracs = [0.0f32; 4];
    let mut cyan_fracs = [0.0f32; 4];

    for (idx, &nx) in SLOT_NORM_XS.iter().enumerate() {
        let bx0 = ((rx + rw * (nx - 0.07)).round().max(0.0) as u32).min(w.saturating_sub(1));
        let bx1 = ((rx + rw * (nx + 0.07)).round().max(0.0) as u32).min(w);
        if bx1 <= bx0 {
            return Invalid;
        }
        let bx_step = ((bx1 - bx0) / 8).max(1);
        let mut tot = 0u32;
        let mut gray_cnt = 0u32;
        let mut cyan_cnt = 0u32;
        let mut r_sum = 0u64;
        let mut g_sum = 0u64;
        let mut b_sum = 0u64;
        let mut by = by0;
        while by < by1 {
            let row_off = by as usize * stride;
            let mut bx = bx0;
            while bx < bx1 {
                let off = row_off + bx as usize * 4;
                let r = raw[off];
                let g = raw[off + 1];
                let b = raw[off + 2];
                let lum = (u16::from(r) + u16::from(g) + u16::from(b)) / 3;
                let sat = r.max(g).max(b) - r.min(g).min(b);
                tot += 1;
                r_sum += u64::from(r);
                g_sum += u64::from(g);
                b_sum += u64::from(b);
                if (75..=200).contains(&lum) && sat <= 52 {
                    gray_cnt += 1;
                }
                if g >= r.saturating_add(30) && b >= r.saturating_add(35) && g >= 100 && b >= 110 {
                    cyan_cnt += 1;
                }
                bx += bx_step;
            }
            by += by_step;
        }
        if tot == 0 {
            return Invalid;
        }
        btn_means[idx] = [
            r_sum as f32 / tot as f32,
            g_sum as f32 / tot as f32,
            b_sum as f32 / tot as f32,
        ];
        gray_fracs[idx] = gray_cnt as f32 / tot as f32;
        cyan_fracs[idx] = cyan_cnt as f32 / tot as f32;
    }

    let all_gray =
        gray_fracs.iter().all(|&f| f >= 0.45) && (gray_fracs.iter().sum::<f32>() / 4.0) >= 0.60;
    let all_cyan =
        cyan_fracs.iter().all(|&f| f >= 0.45) && (cyan_fracs.iter().sum::<f32>() / 4.0) >= 0.60;
    if !all_gray && !all_cyan {
        return Invalid;
    }

    // All 4 buttons should share consistent appearance (tolerates single-button hover highlight).
    let mut max_diff = 0.0f32;
    for i in 0..4 {
        for j in (i + 1)..4 {
            let diff = ((btn_means[i][0] - btn_means[j][0]).abs()
                + (btn_means[i][1] - btn_means[j][1]).abs()
                + (btn_means[i][2] - btn_means[j][2]).abs())
                / 3.0;
            max_diff = max_diff.max(diff);
        }
    }
    if max_diff > 45.0 {
        Invalid
    } else if all_cyan {
        EnabledCyan
    } else {
        DisabledGray
    }
}

/// Detect which mushroom slot (`1..=4`) is initially marked as Fiona inside `popup`.
///
/// Fuses four independent visual cues so it works even when the arrow is rotating,
/// bobbing, partially faded, or under stage lighting tints:
/// 1. Bright orange-red arrow above the slot (`y ∈ [0.19, 0.405]`, excluding side curtains).
/// 2. Electric-blue V-shaped/rotating arrow above the slot (`y ∈ [0.19, 0.43]`).
/// 3. Painted bright blue eyes on the target face (`y ∈ [0.51, 0.66]`).
/// 4. Bright glowing aura/halo around the marked mushroom relative to the other 3.
pub(crate) fn detect_initial_target(
    frame: &RgbaImage,
    popup: PopupRect,
) -> Option<TargetDetection> {
    let (fw, fh) = frame.dimensions();
    if popup.x + popup.w > fw || popup.y + popup.h > fh || popup.w < 100 || popup.h < 70 {
        return None;
    }

    let pw = popup.w as f32;
    let ph = popup.h as f32;
    let step_x = (popup.w / 240).max(1);
    let step_y = (popup.h / 160).max(1);

    let mut arrow_scores = [0.0f32; 4];
    let mut blue_arrow_scores = [0.0f32; 4];
    let mut eye_scores = [0.0f32; 4];
    let mut halo_scores = [0.0f32; 4];

    // 1. Orange-red arrow above each slot (y: 19%..40.5%, strictly above the mushroom caps, excluding side curtains)
    let ay0 = popup.y + (ph * 0.19) as u32;
    let ay1 = popup.y + (ph * 0.405) as u32;
    let safe_x_min = popup.x + (pw * 0.085) as u32;
    let safe_x_max = popup.x + (pw * 0.915) as u32;

    for (slot_idx, &norm_x) in SLOT_NORM_XS.iter().enumerate() {
        let cx = popup.x + (pw * norm_x) as u32;
        let half_w = (pw * 0.095) as u32;
        let x0 = cx.saturating_sub(half_w).max(safe_x_min);
        let x1 = (cx + half_w).min(safe_x_max);
        let mut hits = 0u32;
        let mut total = 0u32;
        for y in (ay0..ay1).step_by(step_y as usize) {
            for x in (x0..x1).step_by(step_x as usize) {
                let p = frame.get_pixel(x, y);
                let (r, g, b) = (i16::from(p[0]), i16::from(p[1]), i16::from(p[2]));
                // Bright orange-red arrow (distinct from dark red side curtains and pink caps)
                if r >= 182 && r - g >= 55 && r - b >= 115 && b <= 85 {
                    hits += 1;
                }
                total += 1;
            }
        }
        arrow_scores[slot_idx] = hits as f32 / total.max(1) as f32;
    }

    // 2. Electric-blue V-shaped / rotating arrow above each slot (y: 19%..43%, x: ±9.5% around slot center).
    // Requires vibrant electric blue (distinct from pale blue/cyan stage backdrop) AND a compact arrow-sized cluster.
    let bay0 = popup.y + (ph * 0.19) as u32;
    let bay1 = popup.y + (ph * 0.43) as u32;
    let b_safe_x_min = popup.x + (pw * 0.055) as u32;
    let b_safe_x_max = popup.x + (pw * 0.945) as u32;
    for (slot_idx, &norm_x) in SLOT_NORM_XS.iter().enumerate() {
        let cx = popup.x + (pw * norm_x) as u32;
        let half_w = (pw * 0.095) as u32;
        let x0 = cx.saturating_sub(half_w).max(b_safe_x_min);
        let x1 = (cx + half_w).min(b_safe_x_max);
        let mut hits = 0u32;
        let mut total = 0u32;
        let mut min_x = u32::MAX;
        let mut max_x = 0u32;
        let mut min_y = u32::MAX;
        let mut max_y = 0u32;
        for y in (bay0..bay1).step_by(step_y as usize) {
            for x in (x0..x1).step_by(step_x as usize) {
                let p = frame.get_pixel(x, y);
                let (r, g, b) = (i16::from(p[0]), i16::from(p[1]), i16::from(p[2]));
                if b >= 195 && b - r >= 95 && g >= 85 {
                    hits += 1;
                    min_x = min_x.min(x);
                    max_x = max_x.max(x);
                    min_y = min_y.min(y);
                    max_y = max_y.max(y);
                }
                total += 1;
            }
        }
        if hits >= 6 && max_x >= min_x && max_y >= min_y {
            let bw = (max_x - min_x + step_x) as f32;
            let bh = (max_y - min_y + step_y) as f32;
            let box_samples = ((bw / step_x as f32) * (bh / step_y as f32)).max(1.0);
            let density = hits as f32 / box_samples;
            if bw <= pw * 0.18 && bh <= ph * 0.22 && density >= 0.10 {
                blue_arrow_scores[slot_idx] = hits as f32 / total.max(1) as f32;
            }
        }
    }

    // 3. Painted blue eyes inside the face band (y: 51%..66%, x: ±6.5% around slot center)
    let ey0 = popup.y + (ph * 0.51) as u32;
    let ey1 = popup.y + (ph * 0.66) as u32;
    for (slot_idx, &norm_x) in SLOT_NORM_XS.iter().enumerate() {
        let cx = popup.x + (pw * norm_x) as u32;
        let half_w = (pw * 0.065) as u32;
        let x0 = cx.saturating_sub(half_w).max(popup.x);
        let x1 = (cx + half_w).min(popup.x + popup.w);
        let mut hits = 0u32;
        let mut total = 0u32;
        for y in (ey0..ey1).step_by(step_y as usize) {
            for x in (x0..x1).step_by(step_x as usize) {
                let p = frame.get_pixel(x, y);
                let (r, g, b) = (i16::from(p[0]), i16::from(p[1]), i16::from(p[2]));
                if b >= 120 && b - r >= 25 && g >= 65 && r <= 175 {
                    hits += 1;
                }
                total += 1;
            }
        }
        let frac = hits as f32 / total.max(1) as f32;
        // Painted blue eyes occupy a small localized region (~1%..15% of the face band).
        // Broad coverage (>= 22%) indicates a blue stage spotlight flooding the mushroom face.
        eye_scores[slot_idx] = if frac >= 0.22 { 0.0 } else { frac };
    }

    // 3. Glowing rainbow/gold aura ring around the target (y: 35%..72%, bright saturated pixels)
    let hy0 = popup.y + (ph * 0.35) as u32;
    let hy1 = popup.y + (ph * 0.72) as u32;
    for (slot_idx, &norm_x) in SLOT_NORM_XS.iter().enumerate() {
        let cx = popup.x + (pw * norm_x) as u32;
        let half_w = (pw * 0.115) as u32;
        let x0 = cx.saturating_sub(half_w).max(popup.x);
        let x1 = (cx + half_w).min(popup.x + popup.w);
        let mut bright_glow = 0u32;
        let mut total = 0u32;
        for y in (hy0..hy1).step_by(step_y as usize) {
            for x in (x0..x1).step_by(step_x as usize) {
                let p = frame.get_pixel(x, y);
                let (r, g, b) = (u16::from(p[0]), u16::from(p[1]), u16::from(p[2]));
                // Warm yellow-white / pastel glow around the crown and silhouette
                if r >= 225 && g >= 225 && b >= 180 && (r + g + b) >= 660 {
                    bright_glow += 1;
                }
                total += 1;
            }
        }
        halo_scores[slot_idx] = bright_glow as f32 / total.max(1) as f32;
    }

    // Compute relative excess for each cue so global brightness/tint cancels out.
    let excess = |arr: [f32; 4]| -> (usize, f32, f32) {
        let mut idx_sorted = [0usize, 1, 2, 3];
        idx_sorted.sort_by(|&a, &b| arr[b].total_cmp(&arr[a]));
        let best_i = idx_sorted[0];
        let second_v = arr[idx_sorted[1]];
        (best_i, arr[best_i], (arr[best_i] - second_v).max(0.0))
    };

    let (a_best, a_val, a_margin) = excess(arrow_scores);
    let (ba_best, ba_val, ba_margin) = excess(blue_arrow_scores);
    let (e_best, e_val, e_margin) = excess(eye_scores);
    let (_h_best, _h_val, _h_margin) = excess(halo_scores);

    // Strong direct arrow hit takes priority.
    if a_val >= 0.014 && a_margin >= 0.008 {
        return Some(TargetDetection {
            slot: (a_best + 1) as u8,
            confidence: (a_margin * 20.0).min(1.0),
            cue: "arrow",
        });
    }
    if ba_val >= 0.009 && ba_margin >= 0.006 {
        return Some(TargetDetection {
            slot: (ba_best + 1) as u8,
            confidence: (ba_margin * 22.0).min(1.0),
            cue: "blue_arrow",
        });
    }

    // Combined fused score across arrow + eyes + halo excess.
    let mut combined = [0.0f32; 4];
    let mut sorted_halo = halo_scores;
    sorted_halo.sort_by(f32::total_cmp);
    let halo_med = (sorted_halo[1] + sorted_halo[2]) * 0.5;

    for i in 0..4 {
        combined[i] = arrow_scores[i] * 18.0
            + blue_arrow_scores[i] * 18.0
            + eye_scores[i] * 14.0
            + (halo_scores[i] - halo_med).max(0.0) * 3.5;
    }
    let (c_best, c_val, c_margin) = excess(combined);
    if c_val >= 0.22 && c_margin >= 0.12 {
        let cue = if a_best == c_best && a_margin > 0.004 {
            "arrow"
        } else if ba_best == c_best && ba_margin > 0.004 {
            "blue_arrow"
        } else if e_best == c_best && e_val >= 0.012 && e_margin >= 0.007 {
            "eyes"
        } else {
            "halo"
        };
        return Some(TargetDetection {
            slot: (c_best + 1) as u8,
            confidence: (c_margin * 1.6).min(1.0),
            cue,
        });
    }
    None
}

/// A lit well after a gap makes the whole score ambiguous, even at round zero.
pub(super) fn count_filled_wells(frame: &RgbaImage, popup: PopupRect) -> Option<u8> {
    let (fw, fh) = frame.dimensions();
    if popup.x + popup.w > fw || popup.y + popup.h > fh {
        return None;
    }
    let rects = score_well_rects(popup);
    let mut filled = 0u8;
    for (index, [cx0, wy0, cw, ch]) in rects.into_iter().enumerate() {
        let cx1 = (cx0 + cw).min(fw);
        let wy1 = (wy0 + ch).min(fh);
        if cx1 <= cx0 || wy1 <= wy0 {
            return None;
        }
        let mut lit = 0u32;
        let mut total = 0u32;
        for y in wy0..wy1 {
            for x in cx0..cx1 {
                let p = frame.get_pixel(x, y);
                if p[3] == 0 {
                    return None;
                }
                let (r, g, b) = (u16::from(p[0]), u16::from(p[1]), u16::from(p[2]));
                // Filled well digits are bright gold/yellow/light-green against the near-black well.
                if (r >= 135 && g >= 115 && r + g > b * 2 + 60)
                    || (g >= 145 && r >= 100 && b <= 115)
                {
                    lit += 1;
                }
                total += 1;
            }
        }
        if total > 0 && lit as f32 / total as f32 >= 0.045 {
            if usize::from(filled) != index {
                return None;
            }
            filled += 1;
        }
    }
    Some(filled)
}

// Binary masks in a normalized glyph box, in reading order. The relatively
// narrow "1" and the bar on "4" survive both UI scaling and antialiasing.
const GLYPHS: [[u8; 7]; 4] = [
    [
        0b00111, 0b11111, 0b00011, 0b00011, 0b00011, 0b00011, 0b00011,
    ],
    [
        0b11110, 0b00011, 0b00011, 0b00110, 0b01100, 0b11100, 0b11111,
    ],
    [
        0b11110, 0b00011, 0b00011, 0b01110, 0b00011, 0b00011, 0b11110,
    ],
    [
        0b00110, 0b00110, 0b01010, 0b11010, 0b11111, 0b01111, 0b00010,
    ],
];

pub(super) fn read_well_digit(frame: &RgbaImage, popup: PopupRect, index: usize) -> Option<u8> {
    let [x, y, w, h] = *score_well_rects(popup).get(index)?;
    if x + w > frame.width() || y + h > frame.height() {
        return None;
    }
    let gold = |x, y| {
        let [r, g, b, a] = frame.get_pixel(x, y).0.map(u16::from);
        a != 0 && r >= 135 && g >= 115 && r + g > 2 * b + 60
    };
    let (mut left, mut top, mut right, mut bottom) = (x + w, y + h, x, y);
    for iy in y..y + h {
        // The timer below the wells can share the glyph color. End at the
        // clear horizontal gap after a digit, even if the box is shifted.
        if bottom > top && bottom - top >= h / 3 && iy >= bottom + (h / 16).max(2) {
            break;
        }
        for ix in x..x + w {
            if gold(ix, iy) {
                left = left.min(ix);
                top = top.min(iy);
                right = right.max(ix + 1);
                bottom = bottom.max(iy + 1);
            }
        }
    }
    let (gw, gh) = (right.saturating_sub(left), bottom.saturating_sub(top));
    if gw < 5 || gh < 7 || gh * 3 < h || gh * 10 > h * 9 || gw > gh {
        return None;
    }
    let mut errors = [0.0_f32; 4];
    for row in 0..7 {
        for col in 0..5 {
            let mut ink = 0;
            let mut total = 0;
            for iy in top + row * gh / 7..top + (row + 1) * gh / 7 {
                for ix in left + col * gw / 5..left + (col + 1) * gw / 5 {
                    ink += u32::from(gold(ix, iy));
                    total += 1;
                }
            }
            let coverage = ink as f32 / total as f32;
            for (error, glyph) in errors.iter_mut().zip(GLYPHS) {
                let expected = (glyph[row as usize] >> (4 - col)) & 1;
                *error += (coverage - expected as f32).powi(2);
            }
        }
    }
    let mut order = [0, 1, 2, 3];
    order.sort_unstable_by(|&a, &b| errors[a].total_cmp(&errors[b]));
    let best = order[0];
    (errors[best] < 7.5 && errors[order[1]] - errors[best] > 0.8).then_some(best as u8 + 1)
}

pub(super) fn read_score(frame: &RgbaImage, popup: PopupRect, count: u8) -> Option<[u8; 4]> {
    if count > 4 || count_filled_wells(frame, popup)? != count {
        return None;
    }
    read_digits(frame, popup, count)
}

pub(super) fn current_score(frame: &RgbaImage, popup: PopupRect) -> Option<(u8, [u8; 4])> {
    let filled = count_filled_wells(frame, popup)?;
    Some((filled, read_digits(frame, popup, filled)?))
}

fn read_digits(frame: &RgbaImage, popup: PopupRect, count: u8) -> Option<[u8; 4]> {
    let mut digits = [0; 4];
    for (i, digit) in digits.iter_mut().take(count as usize).enumerate() {
        *digit = read_well_digit(frame, popup, i)?;
    }
    Some(digits)
}

/// Locate the post-completion confirmation dialog's green "確認" button in the central ROI.
///
/// Returns `(cx, cy)` in ROI coordinates when a centered green confirm button is detected.
pub(crate) fn detect_confirm_button(frame: &RgbaImage) -> Option<(u32, u32)> {
    thread_local! {
        static BUFFERS: std::cell::RefCell<ConfirmBuffers> = Default::default();
    }
    BUFFERS.with(|b| confirm_with_buffers(frame, &mut b.borrow_mut()))
}

#[derive(Default)]
struct ConfirmBuffers {
    mask: Vec<u8>,
    stack: Vec<(usize, usize)>,
}

fn confirm_with_buffers(frame: &RgbaImage, buffers: &mut ConfirmBuffers) -> Option<(u32, u32)> {
    let ConfirmBuffers { mask, stack } = buffers;
    stack.clear();
    let (w, h) = frame.dimensions();
    if w < 160 || h < 120 {
        return None;
    }
    let scale = (400.0 / w.max(h) as f32).min(1.0);
    let sw = (w as f32 * scale).round().max(1.0) as u32;
    let sh = (h as f32 * scale).round().max(1.0) as u32;

    // Search only the central band where the completion dialog sits.
    let x_lo = sw * 22 / 100;
    let x_hi = sw * 78 / 100;
    let y_lo = sh * 32 / 100;
    let y_hi = sh * 86 / 100;

    let rw = (x_hi - x_lo) as usize;
    let rh = (y_hi - y_lo) as usize;
    let raw = frame.as_raw();
    let src_stride = w as usize * 4;
    let mut x_map = [0usize; 225];
    for (rx, dst) in x_map.iter_mut().take(rw).enumerate() {
        *dst = ((((x_lo + rx as u32) as f32 + 0.5) / scale) as u32).min(w - 1) as usize * 4;
    }
    // 0 background, 1 foreground, 2 visited foreground (needed for row fill).
    mask.clear();
    mask.resize(rw * rh, 0);
    for ry in 0..rh {
        let sy = ((((y_lo + ry as u32) as f32 + 0.5) / scale) as u32).min(h - 1) as usize;
        let row_off = sy * src_stride;
        for rx in 0..rw {
            let off = row_off + x_map[rx];
            if raw[off + 3] == 0 {
                continue;
            }
            let (r, g, b) = (
                i16::from(raw[off]),
                i16::from(raw[off + 1]),
                i16::from(raw[off + 2]),
            );
            // MapleStory green/lime confirm button fill
            if g >= 115 && g - r >= 22 && g - b >= 32 && r <= 190 && b <= 160 {
                mask[ry * rw + rx] = 1;
            }
        }
    }

    // Simple 4-connected BFS to find the largest button-shaped green component.

    let mut best: Option<(f32, f32, f32)> = None; // (score, cx, cy)

    for ry in 0..rh {
        for rx in 0..rw {
            let start = ry * rw + rx;
            if mask[start] != 1 {
                continue;
            }
            mask[start] = 2;
            stack.push((rx, ry));
            let (mut min_x, mut max_x, mut min_y, mut max_y) = (rx, rx, ry, ry);
            let mut area = 0u32;
            while let Some((cx, cy)) = stack.pop() {
                area += 1;
                min_x = min_x.min(cx);
                max_x = max_x.max(cx);
                min_y = min_y.min(cy);
                max_y = max_y.max(cy);
                for (nx, ny) in [
                    (cx.wrapping_sub(1), cy),
                    (cx + 1, cy),
                    (cx, cy.wrapping_sub(1)),
                    (cx, cy + 1),
                ] {
                    if nx < rw && ny < rh {
                        let ni = ny * rw + nx;
                        if mask[ni] == 1 {
                            mask[ni] = 2;
                            stack.push((nx, ny));
                        }
                    }
                }
            }
            let bw = (max_x - min_x + 1) as f32;
            let bh = (max_y - min_y + 1) as f32;
            let aspect = bw / bh.max(1.0);
            let fill = area as f32 / (bw * bh).max(1.0);
            let min_w = (sw as f32 * 0.055).max(16.0);
            let max_w = sw as f32 * 0.42;
            let min_h = (sh as f32 * 0.025).max(8.0);
            if bw >= min_w
                && bw <= max_w
                && bh >= min_h
                && (1.4..=5.5).contains(&aspect)
                && fill >= 0.42
            {
                let cx = x_lo as f32 + (min_x + max_x) as f32 * 0.5;
                let cy = y_lo as f32 + (min_y + max_y) as f32 * 0.5;
                let center_dist = ((cx / sw as f32) - 0.5).abs();
                // Verify rectangular button top/bottom horizontal bars (center rows may hold white
                // button text like "確認"), rejecting irregular green spotlight cones or stage blobs.
                let bw_usize = (max_x - min_x + 1).max(1);
                let row_fill = |ry_row: usize| -> f32 {
                    let mut hits = 0usize;
                    for rx_col in min_x..=max_x {
                        if mask[ry_row * rw + rx_col] != 0 {
                            hits += 1;
                        }
                    }
                    hits as f32 / bw_usize as f32
                };
                let top_row_fill = row_fill(min_y).max(row_fill((min_y + 1).min(max_y)));
                let bot_row_fill =
                    row_fill(max_y).max(row_fill(max_y.saturating_sub(1).max(min_y)));
                if fill < 0.48 || top_row_fill < 0.55 || bot_row_fill < 0.55 {
                    continue;
                }

                let sample_light =
                    |x_start: usize, x_end: usize, y_start: usize, y_end: usize| -> (u32, u32) {
                        if x_start > x_end || y_start > y_end {
                            return (0, 0);
                        }
                        let mut tot = 0u32;
                        let mut light = 0u32;
                        for py in y_start..=y_end {
                            let orig_y = ((((y_lo + py as u32) as f32 + 0.5) / scale) as u32)
                                .min(h - 1) as usize;
                            let row_off = orig_y * src_stride;
                            for px in (x_start..=x_end).step_by(2) {
                                let off = row_off + x_map[px];
                                if raw[off + 3] == 0 {
                                    continue;
                                }
                                let r = raw[off];
                                let g = raw[off + 1];
                                let b = raw[off + 2];
                                let lum = (u16::from(r) + u16::from(g) + u16::from(b)) / 3;
                                let sat = r.max(g).max(b) - r.min(g).min(b);
                                tot += 1;
                                if lum >= 175 && sat <= 40 {
                                    light += 1;
                                }
                            }
                        }
                        (tot, light)
                    };

                // Verify a light/neutral dialog surface immediately flanks the button (above and
                // left/right), rejecting green stage spotlights or glowing background particles.
                let pad_y = (bh * 0.7).round().max(4.0) as usize;
                let pad_x = (bw * 0.35).round().max(4.0) as usize;
                let sy0 = min_y.saturating_sub(pad_y);
                let sy1 = min_y.saturating_sub(1);
                let sx0 = min_x.saturating_sub(pad_x);
                let sx1 = (max_x + pad_x).min(rw.saturating_sub(1));
                let (above_tot, above_light) = sample_light(sx0, sx1, sy0, sy1);
                let (left_tot, left_light) = if min_x >= 2 {
                    sample_light(min_x.saturating_sub(pad_x), min_x - 2, min_y, max_y)
                } else {
                    (0, 0)
                };
                let (right_tot, right_light) = if max_x + 2 < rw {
                    sample_light(max_x + 2, (max_x + pad_x).min(rw - 1), min_y, max_y)
                } else {
                    (0, 0)
                };
                let has_above = above_tot >= 6 && (above_light as f32 / above_tot as f32) >= 0.40;
                let has_left = left_tot >= 4 && (left_light as f32 / left_tot as f32) >= 0.35;
                let has_right = right_tot >= 4 && (right_light as f32 / right_tot as f32) >= 0.35;
                let has_dialog_body = has_above && has_left && has_right;
                if center_dist <= 0.22 && has_dialog_body {
                    let score = area as f32 * fill * (1.0 - center_dist);
                    if best.is_none_or(|b| score > b.0) {
                        best = Some((score, cx, cy));
                    }
                }
            }
        }
    }

    let (_, cx, cy) = best?;
    let inv = 1.0 / scale;
    Some((
        (cx * inv).round().clamp(0.0, (w - 1) as f32) as u32,
        (cy * inv).round().clamp(0.0, (h - 1) as f32) as u32,
    ))
}
