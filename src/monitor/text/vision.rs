//! Locate lines at bounded resolution, then read the original pixels.
//! Localization reuse requires identical model inputs and source dimensions.
//! Recognition always checks current visibility and exact line pixels.
use super::{
    model::{self, Apartment, Backend, Model},
    normalize,
};
use anyhow::{ensure, Result};
use image::RgbaImage;
use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Weak,
    },
};

#[derive(Debug, Clone, Copy)]
struct Area {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}
#[derive(Debug, Clone)]
pub(super) struct Line {
    area: Area,
    pub text: String,
}
impl Line {
    pub fn follows(&self, prev: &Self) -> bool {
        let (a, b) = (prev.area, self.area);
        let h = a.h.max(b.h);
        let delta_y = b.y.saturating_sub(a.y);
        if a.h.min(b.h) * 2 < h {
            return false;
        }
        let overlap = (a.x + a.w).min(b.x + b.w).saturating_sub(a.x.max(b.x));
        let vertical = delta_y >= h / 3 && delta_y <= h * 2 && overlap * 2 >= a.w.min(b.w);
        let horizontal = delta_y < h / 3 && b.x >= a.x && b.x.abs_diff(a.x + a.w) <= h;
        vertical || horizontal
    }
}

// Fast non-cryptographic hash used strictly as a prefilter before exact pixel equality.
fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for chunk in bytes.chunks_exact(8) {
        let word = u64::from_le_bytes(chunk.try_into().unwrap());
        hash ^= word;
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    for &b in bytes.chunks_exact(8).remainder() {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

// Quantized BGR before normalization is lossless here: bilinear sampling
// already rounds each channel to an integer in [0,255]. These are only
// candidate boxes, never recognized text or a decision to trigger an alert.
struct Layout {
    source: [u32; 2],
    hash: u64,
    pixels: Vec<u8>,
    boxes: Vec<Area>,
}
const LAYOUT_BYTES: usize = 2 * 1024 * 1024;
const CACHE_BYTES: usize = 12 * 1024 * 1024;

struct Cached {
    hash: u64,
    crop: RgbaImage,
    text: String,
    score: f32,
}

struct DetailEntry {
    hash: u64,
    patch: RgbaImage,
    lines: Vec<Line>,
}

pub(super) struct Engine {
    backend: Backend,
    detector: Model,
    reader: Option<Model>,
    dictionary: Vec<&'static str>,
    input: Vec<f32>,
    output: Vec<f32>,
    sampled: Vec<u8>,
    layouts: VecDeque<Layout>,
    cache: VecDeque<Cached>,
    cache_bytes: usize,
    details: Vec<DetailEntry>,
    previous: Weak<RgbaImage>,
    groups: Vec<Vec<Line>>,
    complete: bool,
    // Declared last so both model sessions are released before RoUninitialize.
    _apartment: Option<Apartment>,
}

fn check(cancel: &AtomicBool) -> Result<()> {
    ensure!(!cancel.load(Ordering::Acquire), "文字检测已取消");
    Ok(())
}

// Trim only proven uniform margins. Stop scanning once the full frame
// is needed, regardless of the position of the text.
fn content(frame: &RgbaImage) -> Option<Area> {
    let (w, h) = frame.dimensions();
    let first = frame[(0, 0)];
    let mut area = Area { x: 0, y: 0, w, h };
    let stride = w as usize * 4;
    let mut blank = [0u8; 1024];
    for px in blank.chunks_exact_mut(4) {
        px.copy_from_slice(&first.0);
    }
    let mut top = h;
    let mut bottom = 0;
    let mut left = w;
    let mut right = 0;
    for (y, row) in frame.as_raw().chunks_exact(stride).enumerate() {
        if row
            .chunks(blank.len())
            .all(|part| part == &blank[..part.len()])
        {
            continue;
        }
        let y = y as u32;
        top = top.min(y);
        bottom = y + 1;
        if left > 0 {
            if let Some(i) = row[..left as usize * 4]
                .chunks_exact(4)
                .position(|p| p != first.0)
            {
                left = i as u32;
            }
        }
        if right < w {
            if let Some(i) = row[right as usize * 4..]
                .rchunks_exact(4)
                .position(|p| p != first.0)
            {
                right = w - i as u32;
            }
        }
        if left == 0 && right == w && top == 0 && (w.max(h) <= 960 || y + 1 == h) {
            return Some(area);
        }
    }
    if bottom == 0 {
        return None;
    }
    if w.max(h) > 960 {
        area.x = left.saturating_sub(16);
        area.y = top.saturating_sub(16);
        area.w = (right + 16).min(w) - area.x;
        area.h = (bottom + 16).min(h) - area.y;
    }
    Some(area)
}

// Look for repeated local extrema in any channel, even on backgrounds
// with almost the same luminance. This is only a hint for extra native
// resolution passes. A miss here never rules out scanning the whole page.
fn has_strokes(tile: &[u8]) -> bool {
    let mut count = 0;
    for x in (2..(tile.len() / 4).saturating_sub(2)).step_by(2) {
        let k = 4 * x;
        if [k - 8, k, k + 8].iter().any(|i| tile[i + 3] == 0) {
            continue;
        }
        if (k..k + 3).any(|c| {
            let p = tile[c];
            p.saturating_sub(tile[c - 8].max(tile[c + 8])) >= 6
                || tile[c - 8].min(tile[c + 8]).saturating_sub(p) >= 6
        }) {
            count += 1;
            if count == 3 {
                return true;
            }
        }
    }
    false
}

fn detail_areas(frame: &RgbaImage) -> Vec<Area> {
    let (w, h) = frame.dimensions();
    let mut clusters = Vec::<Area>::new();
    let stride = w as usize * 4;
    for (y, row) in frame.as_raw().chunks_exact(stride).enumerate().step_by(3) {
        for (i, tile) in row.chunks(32 * 4).enumerate() {
            if !has_strokes(tile) {
                continue;
            }
            let mut x = i as u32 * 32;
            let mut t = y as u32;
            let mut r = x + 32;
            let mut b = t + 1;
            clusters.retain(|a| {
                if a.x > r + 32 || x > a.x + a.w + 32 || y as u32 > a.y + a.h + 36 {
                    return true;
                }
                x = x.min(a.x);
                t = t.min(a.y);
                r = r.max(a.x + a.w);
                b = b.max(a.y + a.h);
                false
            });
            clusters.push(Area {
                x,
                y: t,
                w: r - x,
                h: b - t,
            });
            // A page full of detail is better handled by the global pass.
            if clusters.len() > 64 {
                return vec![];
            }
        }
    }
    clusters.retain(|a| a.h >= 4 && a.w <= 896 && a.h <= 896);
    clusters.sort_by_key(|a| std::cmp::Reverse(a.w * a.h));
    let mut pixels = 0;
    clusters
        .into_iter()
        .filter_map(|a| {
            let (x, y) = (a.x.saturating_sub(32), a.y.saturating_sub(24));
            let w = (a.x + a.w + 32).min(w) - x;
            let h = (a.y + a.h + 24).min(h) - y;
            if pixels + w * h > 384 * 1024 {
                return None;
            }
            pixels += w * h;
            Some(Area { x, y, w, h })
        })
        .take(6)
        .collect()
}

impl Area {
    fn intersects(self, b: Self) -> bool {
        self.x < b.x + b.w && b.x < self.x + self.w && self.y < b.y + b.h && b.y < self.y + self.h
    }

    fn covered_by_existing(self, existing: &[Self]) -> bool {
        let area = u64::from(self.w) * u64::from(self.h);
        if area == 0 {
            return false;
        }
        existing.iter().any(|&g| {
            let ix = (self.x + self.w)
                .min(g.x + g.w)
                .saturating_sub(self.x.max(g.x));
            let iy = (self.y + self.h)
                .min(g.y + g.h)
                .saturating_sub(self.y.max(g.y));
            let inter = u64::from(ix) * u64::from(iy);
            let g_area = u64::from(g.w) * u64::from(g.h);
            inter * 10 >= area * 7 && area * 10 >= g_area * 6
        })
    }
}

// Bound the exact RGBA changes (including visibility). Only walk to
// individual edges on rows that actually grow the changed rectangle.
fn changed(prev: &RgbaImage, frame: &RgbaImage) -> Option<Vec<Area>> {
    let (w, h) = frame.dimensions();
    if prev.dimensions() != (w, h) || w.max(h) < 256 {
        return None;
    }
    let stride = w as usize * 4;
    let (mut left, mut right, mut top, mut bottom) = (stride, 0, h, 0);
    for (y, (a, b)) in prev
        .as_raw()
        .chunks_exact(stride)
        .zip(frame.as_raw().chunks_exact(stride))
        .enumerate()
    {
        if a == b {
            continue;
        }
        top = top.min(y as u32);
        bottom = y as u32 + 1;
        if bottom - top > 768 {
            return sparse_patches(prev, frame);
        }
        if a[..left] != b[..left] {
            left = a[..left]
                .iter()
                .zip(&b[..left])
                .position(|(x, y)| x != y)
                .unwrap()
                & !3;
        }
        if a[right..] != b[right..] {
            let trailing = a[right..]
                .iter()
                .zip(&b[right..])
                .rev()
                .position(|(x, y)| x != y)
                .unwrap();
            right = stride - (trailing & !3);
        }
        if right.saturating_sub(left) > 768 * 4 {
            return sparse_patches(prev, frame);
        }
    }
    if bottom == 0 {
        return None;
    }
    let x = left as u32 / 4;
    let area = Area {
        x,
        y: top,
        w: right as u32 / 4 - x,
        h: bottom - top,
    };
    (area.w * area.h < w * h / 2).then(|| vec![area])
}

// Large spans may be two unrelated small changes. Bound every changed
// RGBA byte, including alpha, and merge patches with overlapping OCR margins.
// Fall back to global layout for dense, fragmented or contiguous large edits.
fn sparse_patches(prev: &RgbaImage, frame: &RgbaImage) -> Option<Vec<Area>> {
    let (w, h) = frame.dimensions();
    let stride = w as usize * 4;
    let mut areas: Vec<Area> = Vec::with_capacity(4);
    for (y, (a, b)) in prev
        .as_raw()
        .chunks_exact(stride)
        .zip(frame.as_raw().chunks_exact(stride))
        .enumerate()
    {
        if a == b {
            continue;
        }
        for (chunk, (old, new)) in a.chunks(256).zip(b.chunks(256)).enumerate() {
            if old == new {
                continue;
            }
            let left = old.iter().zip(new).position(|(a, b)| a != b)? / 4;
            let right = old.iter().zip(new).rposition(|(a, b)| a != b)? / 4 + 1;
            let mut p = Area {
                x: (chunk * 64 + left) as u32,
                y: y as u32,
                w: (right - left) as u32,
                h: 1,
            };
            while let Some(i) = areas
                .iter()
                .position(|&other| margin(p, w, h).intersects(margin(other, w, h)))
            {
                let other = areas.swap_remove(i);
                let x = p.x.min(other.x);
                let y = p.y.min(other.y);
                p = Area {
                    x,
                    y,
                    w: (p.x + p.w).max(other.x + other.w) - x,
                    h: (p.y + p.h).max(other.y + other.h) - y,
                };
            }
            if areas.len() == 4 || p.w.max(p.h) > 768 {
                return None;
            }
            areas.push(p);
        }
    }
    let pixels = areas
        .iter()
        .map(|&p| {
            let a = margin(p, w, h);
            u64::from(a.w) * u64::from(a.h)
        })
        .sum::<u64>();
    areas.sort_unstable_by_key(|p| (p.y, p.x));
    (areas.len() > 1 && pixels * 4 < u64::from(w) * u64::from(h)).then_some(areas)
}

// Four changed corners on a sizeable patch typically indicate a newly
// opened panel. Including unrelated text across its borders can distort OCR.
fn panel(a: Area, prev: &RgbaImage, frame: &RgbaImage) -> bool {
    a.w >= 96
        && a.h >= 64
        && [a.x, a.x + a.w - 1].into_iter().all(|x| {
            [a.y, a.y + a.h - 1]
                .into_iter()
                .all(|y| prev[(x, y)] != frame[(x, y)])
        })
}
fn margin(a: Area, w: u32, h: u32) -> Area {
    let x = a.x.saturating_sub(48);
    let y = a.y.saturating_sub(32);
    Area {
        x,
        y,
        w: (a.x + a.w + 48).min(w) - x,
        h: (a.y + a.h + 32).min(h) - y,
    }
}

fn expanded(a: Area, w: u32, h: u32) -> Area {
    let x = a.x.saturating_sub(a.h);
    let padding = (a.h + 5) / 10;
    let y = a.y.saturating_sub(padding);
    Area {
        x,
        y,
        w: (a.x + a.w + a.h).min(w) - x,
        h: (a.y + a.h + padding).min(h) - y,
    }
}

impl Engine {
    pub fn new() -> Result<Self> {
        let backend = Backend::selected(model::windows_build());
        let apartment = (backend == Backend::WinMl)
            .then(Apartment::new)
            .transpose()?;
        let dictionary = std::iter::once("")
            .chain(include_str!("../../../vendor/ocr/characters.txt").lines())
            .chain(std::iter::once(" "))
            .collect::<Vec<_>>();
        ensure!(dictionary.len() == model::CLASSES, "文字字典不完整");
        Ok(Self {
            backend,
            detector: Model::detector(backend)?,
            reader: None,
            dictionary,
            input: vec![],
            output: vec![],
            sampled: Vec::new(),
            layouts: VecDeque::new(),
            cache: VecDeque::new(),
            cache_bytes: 0,
            details: vec![],
            previous: Weak::new(),
            groups: vec![],
            complete: false,
            _apartment: apartment,
        })
    }
    pub fn read(
        &mut self,
        frame: &Arc<RgbaImage>,
        cancel: &AtomicBool,
        mut visit: impl FnMut(&[Line]) -> bool,
    ) -> Result<()> {
        check(cancel)?;
        let (w, h) = frame.dimensions();
        if w < 6 || h < 6 {
            return Ok(());
        }
        let delta = self.previous.upgrade().and_then(|prev| {
            changed(&prev, frame).map(|patches| {
                patches
                    .into_iter()
                    .map(|p| {
                        let is_panel = panel(p, &prev, frame);
                        let region = if is_panel { p } else { margin(p, w, h) };
                        (p, region, is_panel)
                    })
                    .collect::<Vec<_>>()
            })
        });
        // The weak reference only allows reuse while the caller retains
        // this exact input. Invalidate it before starting fallible work.
        self.previous = Weak::new();
        let mut groups = vec![];
        if let Some(patches) = delta {
            // Retain only runs unaffected by *all* patches. Keep independent
            // crops separate so a phrase can never be joined across columns.
            let mut intact = self.complete;
            for lines in &self.groups {
                let touched = |line: &Line| {
                    patches
                        .iter()
                        .any(|&(p, _, _)| expanded(line.area, w, h).intersects(p))
                };
                if intact
                    && lines.iter().any(|line| {
                        patches.iter().any(|&(p, region, is_panel)| {
                            !is_panel
                                && (expanded(line.area, w, h).intersects(p)
                                    || region.intersects(line.area))
                        })
                    })
                {
                    intact = false;
                }
                for run in lines.split(touched).filter(|run| !run.is_empty()) {
                    groups.push(run.to_vec());
                    if visit(run) {
                        return self.remember(frame, groups, false);
                    }
                }
            }
            let retained = groups.len();
            let mut patches = patches.into_iter().peekable();
            while let Some((_, region, _)) = patches.next() {
                check(cancel)?;
                let lines = self.read_region(frame, region, cancel)?;
                let done = visit(&lines);
                if !lines.is_empty() {
                    groups.push(lines);
                }
                if done {
                    return self.remember(frame, groups, intact && patches.peek().is_none());
                }
            }
            if intact && groups.len() < 64 {
                return self.remember(frame, groups, true);
            }
            // A partial line or incomplete previous result requires the page
            // on a miss. Only carry over the newly recognized native crops.
            groups.drain(..retained);
        }
        let Some(region) = content(frame) else {
            return self.remember(frame, vec![], true);
        };
        check(cancel)?;
        let lines = self.read_region(frame, region, cancel)?;
        let global_done = visit(&lines);
        let mut global_boxes: Vec<Area> = Vec::new();
        if !lines.is_empty() {
            global_boxes.extend(lines.iter().map(|l| l.area));
            groups.push(lines);
        }
        if global_done {
            return self.remember(frame, groups, true);
        }
        // Global `det.onnx` runs up to 960px on the long edge and crops text from
        // native-resolution pixels. At <= 1440px (e.g. 1280x720, 1366x768) the
        // downscale factor is >= 0.67x, where global detection already resolves UI
        // text cleanly; running up to 6 extra `detail_areas` passes on animated
        // game screens wastes >50% of OCR CPU on non-text HUD/background textures.
        // Keep `detail_areas` for genuinely downscaled high-res frames (> 1440px,
        // such as 1080p at 0.5x and 1440p at 0.375x).
        if region.w.max(region.h) > 1440 {
            let mut next = Vec::new();
            for area in detail_areas(frame) {
                check(cancel)?;
                // Skip detail regions already cleanly covered by global OCR boxes
                // unless they are very compact (where downscaling could hide small text).
                let covered_by_global = !global_boxes.is_empty()
                    && area.w.max(area.h) > 220
                    && global_boxes.iter().filter(|b| b.intersects(area)).count() >= 2;
                if covered_by_global {
                    continue;
                }
                let patch =
                    image::imageops::crop_imm(frame.as_ref(), area.x, area.y, area.w, area.h)
                        .to_image();
                let hash = fnv1a_64(patch.as_raw());
                let lines = match self
                    .details
                    .iter()
                    .position(|prev| prev.hash == hash && prev.patch == patch)
                {
                    Some(i) => self.details.swap_remove(i).lines,
                    None => self.read_region_excluding(
                        &patch,
                        Area {
                            x: 0,
                            y: 0,
                            w: area.w,
                            h: area.h,
                        },
                        area.x,
                        area.y,
                        &global_boxes,
                        cancel,
                    )?,
                };
                let done = visit(&lines);
                let mut absolute = lines.clone();
                for line in &mut absolute {
                    line.area.x += area.x;
                    line.area.y += area.y;
                }
                if !absolute.is_empty() {
                    groups.push(absolute);
                }
                next.push(DetailEntry { hash, patch, lines });
                if done {
                    self.details = next;
                    return self.remember(frame, groups, false);
                }
            }
            self.details = next;
        }
        self.remember(frame, groups, true)
    }

    fn remember(
        &mut self,
        frame: &Arc<RgbaImage>,
        groups: Vec<Vec<Line>>,
        complete: bool,
    ) -> Result<()> {
        self.previous = Arc::downgrade(frame);
        self.groups = groups;
        self.complete = complete;
        Ok(())
    }
    fn locate_region(
        &mut self,
        frame: &RgbaImage,
        region: Area,
        cancel: &AtomicBool,
    ) -> Result<Vec<Area>> {
        let (w, h) = (region.w, region.h);
        let factor = (960.0 / w.max(h) as f32).min(1.0);
        let scaled = |d: u32| (((d as f32 * factor / 32.).round() as usize).max(1)) * 32;
        let size = [scaled(w), scaled(h)];
        sample(frame, region, size, &mut self.sampled);
        check(cancel)?;
        let sampled_hash = fnv1a_64(&self.sampled);
        if let Some(i) = self.layouts.iter().position(|layout| {
            layout.hash == sampled_hash && layout.source == [w, h] && layout.pixels == self.sampled
        }) {
            let entry = self.layouts.remove(i).unwrap();
            let boxes = entry.boxes.clone();
            self.layouts.push_back(entry);
            return Ok(boxes);
        }
        normalize_pixels(&self.sampled, true, &mut self.input);
        self.detector.run(size, &self.input, &mut self.output)?;
        let boxes = locate(&mut self.output, size, [w, h])?;
        check(cancel)?;
        let len = self.sampled.len();
        if len <= LAYOUT_BYTES {
            let mut bytes = self.layouts.iter().map(|l| l.pixels.len()).sum::<usize>();
            while self.layouts.len() >= 8 || bytes + len > LAYOUT_BYTES {
                bytes -= self.layouts.pop_front().unwrap().pixels.len();
            }
            self.layouts.push_back(Layout {
                source: [w, h],
                hash: sampled_hash,
                pixels: self.sampled.clone(),
                boxes: boxes.clone(),
            });
            self.trim_cache();
        }
        Ok(boxes)
    }
    fn trim_cache(&mut self) {
        let layouts = self.layouts.iter().map(|l| l.pixels.len()).sum::<usize>();
        while self.cache.len() > 128 || self.cache_bytes + layouts > CACHE_BYTES {
            self.cache_bytes -= self.cache.pop_front().unwrap().crop.len();
        }
    }

    fn read_region(
        &mut self,
        frame: &RgbaImage,
        region: Area,
        cancel: &AtomicBool,
    ) -> Result<Vec<Line>> {
        self.read_region_excluding(frame, region, 0, 0, &[], cancel)
    }

    fn read_region_excluding(
        &mut self,
        frame: &RgbaImage,
        region: Area,
        origin_x: u32,
        origin_y: u32,
        already_read: &[Area],
        cancel: &AtomicBool,
    ) -> Result<Vec<Line>> {
        let areas = self.locate_region(frame, region, cancel)?;
        let mut lines = Vec::new();
        for mut area in areas {
            area.x += region.x;
            area.y += region.y;
            check(cancel)?;
            if !already_read.is_empty() {
                let abs = Area {
                    x: area.x + origin_x,
                    y: area.y + origin_y,
                    w: area.w,
                    h: area.h,
                };
                if abs.covered_by_existing(already_read) {
                    continue;
                }
            }
            if !crate::image_match::visible_rect(frame, [area.x, area.y, area.w, area.h]) {
                continue;
            }
            let crop = image::imageops::crop_imm(frame, area.x, area.y, area.w, area.h).to_image();
            let (mut text, score) = self.cached(crop)?;
            // A broad crop helps a clipped leading glyph. Never replace a
            // confident reading just because a second pass looks sharper.
            if (0.70..0.94).contains(&score) && area.w >= 3 * area.h && text.chars().count() >= 4 {
                check(cancel)?;
                let a = expanded(area, frame.width(), frame.height());
                if crate::image_match::visible_rect(frame, [a.x, a.y, a.w, a.h]) {
                    let extra = image::imageops::crop_imm(frame, a.x, a.y, a.w, a.h).to_image();
                    let noisy = score < 0.89;
                    let enhanced = if noisy {
                        image::imageops::blur(&extra, 0.8)
                    } else {
                        extra
                    };
                    let (other, confidence) = self.cached(enhanced)?;
                    let extends = other.len() > text.len() && other.contains(&text);
                    if (extends && confidence >= 0.85)
                        || (noisy
                            && confidence > score + 0.06
                            && other.chars().count() >= text.chars().count())
                    {
                        text = other;
                    }
                }
            }
            if !text.is_empty() {
                lines.push(Line { area, text });
            }
        }
        Ok(lines)
    }
    fn cached(&mut self, crop: RgbaImage) -> Result<(String, f32)> {
        let hash = fnv1a_64(crop.as_raw());
        if let Some(index) = self
            .cache
            .iter()
            .position(|c| c.hash == hash && c.crop == crop)
        {
            let item = self.cache.remove(index).unwrap();
            let result = (item.text.clone(), item.score);
            self.cache.push_back(item);
            return Ok(result);
        }
        let (text, score) = self.recognize(&crop)?;
        if crop.len() <= 2 * 1024 * 1024 {
            self.cache_bytes += crop.len();
            self.cache.push_back(Cached {
                hash,
                crop,
                text: text.clone(),
                score,
            });
            self.trim_cache();
        }
        Ok((text, score))
    }
    fn recognize(&mut self, crop: &RgbaImage) -> Result<(String, f32)> {
        if self.reader.is_none() {
            self.reader = Some(Model::reader(self.backend)?);
        }
        let width = ((crop.width() as usize * 48 + crop.height() as usize / 2)
            / crop.height() as usize)
            .clamp(32, 1536);
        let size = [width, 48];
        sample(
            crop,
            Area {
                x: 0,
                y: 0,
                w: crop.width(),
                h: crop.height(),
            },
            size,
            &mut self.sampled,
        );
        normalize_pixels(&self.sampled, false, &mut self.input);
        self.reader
            .as_ref()
            .unwrap()
            .run(size, &self.input, &mut self.output)?;
        let classes = self.dictionary.len();
        ensure!(
            self.output.len().is_multiple_of(classes),
            "文字输出与字典不匹配"
        );
        let mut text = String::new();
        let (mut prior, mut total, mut n) = (0, 0., 0);
        for row in self.output.chunks_exact(classes) {
            let mut best = 0;
            for i in 1..row.len() {
                if row[i] > row[best] {
                    best = i;
                }
            }
            if best != 0 && best != prior {
                text.push_str(self.dictionary[best]);
                total += row[best];
                n += 1;
            }
            prior = best;
        }
        if n == 0 || total / (n as f32) < 0.62 {
            return Ok((String::new(), 0.));
        }
        Ok((normalize(&text), total / n as f32))
    }
}

// Bilinear BGR, channels first. Masked desktop pixels must never reach OCR.
fn sample(frame: &RgbaImage, region: Area, [w, h]: [usize; 2], out: &mut Vec<u8>) {
    let (sw, sh) = (region.w, region.h);
    let raw = frame.as_raw();
    let stride = frame.width() as usize * 4;
    let plane = w * h;
    out.resize(plane * 3, 0);
    let (b_plane, rest) = out.split_at_mut(plane);
    let (g_plane, r_plane) = rest.split_at_mut(plane);

    // Fast 1:1 copy path when no scaling is needed.
    if sw as usize == w && sh as usize == h {
        let x_off = region.x as usize * 4;
        for y in 0..h {
            let src_row = &raw[(region.y as usize + y) * stride + x_off..];
            let dst_off = y * w;
            for x in 0..w {
                let p = x * 4;
                if src_row[p + 3] == 0 {
                    b_plane[dst_off + x] = 0;
                    g_plane[dst_off + x] = 0;
                    r_plane[dst_off + x] = 0;
                } else {
                    b_plane[dst_off + x] = src_row[p + 2];
                    g_plane[dst_off + x] = src_row[p + 1];
                    r_plane[dst_off + x] = src_row[p];
                }
            }
        }
        return;
    }

    let axis = |at: usize, original: u32, len: usize| {
        let x = ((at as f32 + 0.5) * original as f32 / len as f32 - 0.5)
            .clamp(0., (original - 1) as f32);
        let left = x as u32;
        (left, (left + 1).min(original - 1), x - left as f32)
    };
    let cols: Vec<(usize, usize, f32, f32)> = (0..w)
        .map(|x| {
            let (l, r, fx) = axis(x, sw, w);
            (
                (l + region.x) as usize * 4,
                (r + region.x) as usize * 4,
                1.0 - fx,
                fx,
            )
        })
        .collect();
    for y in 0..h {
        let (t, b, fy) = axis(y, sh, h);
        let top_row = &raw[(t + region.y) as usize * stride..];
        let bot_row = &raw[(b + region.y) as usize * stride..];
        let wy0 = 1.0 - fy;
        let wy1 = fy;
        let dst_off = y * w;
        for (x, &(lo, ro, wx0, wx1)) in cols.iter().enumerate() {
            let (a0, a1, a2) = if top_row[lo + 3] == 0 {
                (0.0, 0.0, 0.0)
            } else {
                (
                    top_row[lo + 2] as f32,
                    top_row[lo + 1] as f32,
                    top_row[lo] as f32,
                )
            };
            let (b0, b1, b2) = if top_row[ro + 3] == 0 {
                (0.0, 0.0, 0.0)
            } else {
                (
                    top_row[ro + 2] as f32,
                    top_row[ro + 1] as f32,
                    top_row[ro] as f32,
                )
            };
            let (c0, c1, c2) = if bot_row[lo + 3] == 0 {
                (0.0, 0.0, 0.0)
            } else {
                (
                    bot_row[lo + 2] as f32,
                    bot_row[lo + 1] as f32,
                    bot_row[lo] as f32,
                )
            };
            let (d0, d1, d2) = if bot_row[ro + 3] == 0 {
                (0.0, 0.0, 0.0)
            } else {
                (
                    bot_row[ro + 2] as f32,
                    bot_row[ro + 1] as f32,
                    bot_row[ro] as f32,
                )
            };
            b_plane[dst_off + x] =
                ((a0 * wx0 + b0 * wx1) * wy0 + (c0 * wx0 + d0 * wx1) * wy1).round() as u8;
            g_plane[dst_off + x] =
                ((a1 * wx0 + b1 * wx1) * wy0 + (c1 * wx0 + d1 * wx1) * wy1).round() as u8;
            r_plane[dst_off + x] =
                ((a2 * wx0 + b2 * wx1) * wy0 + (c2 * wx0 + d2 * wx1) * wy1).round() as u8;
        }
    }
}

fn normalize_pixels(pixels: &[u8], det: bool, out: &mut Vec<f32>) {
    let (offset, div) = if det {
        ([0.485, 0.456, 0.406], [0.229, 0.224, 0.225])
    } else {
        ([0.5; 3], [0.5; 3])
    };
    let plane = pixels.len() / 3;
    out.resize(pixels.len(), 0.);
    for (k, (src, dst)) in pixels
        .chunks_exact(plane)
        .zip(out.chunks_exact_mut(plane))
        .enumerate()
    {
        for (&pixel, v) in src.iter().zip(dst) {
            *v = (f32::from(pixel) / 255. - offset[k]) / div[k];
        }
    }
}

fn locate(scores: &mut [f32], [w, h]: [usize; 2], [sw, sh]: [u32; 2]) -> Result<Vec<Area>> {
    ensure!(scores.len() == w * h, "文字定位输出尺寸异常");
    let mut areas = vec![];
    let mut queue = Vec::new();
    for i in 0..scores.len() {
        if scores[i] < 0.30 {
            continue;
        }
        let (mut l, mut r, mut t, mut b) = (i % w, i % w, i / w, i / w);
        let mut sum = scores[i];
        scores[i] = 0.;
        queue.push(i);
        let mut count = 0;
        while let Some(at) = queue.pop() {
            count += 1;
            let (x, y) = (at % w, at / w);
            l = l.min(x);
            r = r.max(x);
            t = t.min(y);
            b = b.max(y);
            for j in y.saturating_sub(1)..=(y + 1).min(h - 1) {
                for k in x.saturating_sub(1)..=(x + 1).min(w - 1) {
                    let v = &mut scores[j * w + k];
                    if *v >= 0.30 {
                        sum += *v;
                        *v = 0.;
                        queue.push(j * w + k);
                    }
                }
            }
        }
        let (a, bh) = (r + 1 - l, b + 1 - t);
        if a < 3 || bh < 3 || count < 10 || sum / (count as f32) < 0.50 {
            continue;
        }
        let gap = (3 * a * bh + 2 * (a + bh)) / (4 * (a + bh));
        let x = (l.saturating_sub(gap) * sw as usize / w) as u32;
        let y = (t.saturating_sub(gap) * sh as usize / h) as u32;
        let right = (((r + 1 + gap).min(w) * sw as usize + w / 2) / w) as u32;
        let bottom = (((b + 1 + gap).min(h) * sh as usize + h / 2) / h) as u32;
        if right >= x + 5 && bottom >= y + 5 {
            areas.push(Area {
                x,
                y,
                w: right - x,
                h: bottom - y,
            });
        }
    }
    areas.sort_by_key(|a| (a.y, a.x));
    Ok(areas)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_changes_cover_all_modified_pixels_and_do_not_join_distant_columns() {
        let old = RgbaImage::from_pixel(1920, 1080, image::Rgba([10, 20, 30, 255]));
        let mut new = old.clone();
        for (x, y) in [(63, 0), (64, 1), (1919, 1079), (1915, 1070)] {
            new[(x, y)][3] = 0;
        }
        let areas = changed(&old, &new).unwrap();
        assert_eq!(areas.len(), 2);
        assert_eq!(
            (areas[0].x, areas[0].y, areas[0].w, areas[0].h),
            (63, 0, 2, 2)
        );
        assert_eq!(
            (areas[1].x, areas[1].y, areas[1].w, areas[1].h),
            (1915, 1070, 5, 10)
        );
        assert!(content(&old).is_none());
        assert_eq!(content(&new).unwrap().w, 1920 - (63 - 16));
        for x in 0..1000 {
            new[(x, 10)][0] += 1;
        }
        assert!(changed(&old, &new).is_none());
        assert!(changed(&old, &old).is_none());
    }

    #[test]
    fn sampling_preserves_every_normalized_channel_and_mask() {
        let frame = RgbaImage::from_fn(256, 33, |x, y| {
            image::Rgba([
                x as u8,
                (255 - x) as u8,
                (x + y) as u8,
                if y == 32 { 0 } else { 255 },
            ])
        });
        let mut bytes = Vec::new();
        let mut out = Vec::new();
        sample(
            &frame,
            Area {
                x: 0,
                y: 0,
                w: 256,
                h: 33,
            },
            [256, 33],
            &mut bytes,
        );
        for det in [true, false] {
            normalize_pixels(&bytes, det, &mut out);
            for (i, p) in frame.pixels().enumerate() {
                for k in 0..3 {
                    let pixel = if p[3] == 0 { 0.0 } else { f32::from(p[2 - k]) };
                    let expected = if det {
                        (pixel / 255.0 - [0.485, 0.456, 0.406][k]) / [0.229, 0.224, 0.225][k]
                    } else {
                        (pixel / 255.0 - 0.5) / 0.5
                    };
                    assert_eq!(out[k * 256 * 33 + i], expected);
                }
            }
        }
    }

    #[test]
    fn layout_reuse_never_reuses_text_at_new_or_masked_coordinates() {
        let mut engine = Engine::new().unwrap();
        let notice =
            image::load_from_memory(include_bytes!("../../../tests/fixtures/text-notice.png"))
                .unwrap()
                .into_rgba8();
        let (w, h) = notice.dimensions();
        let mut page = RgbaImage::new(2 * w, h);
        image::imageops::replace(&mut page, &notice, 0, 0);
        image::imageops::replace(&mut page, &notice, i64::from(w), 0);
        let cancel = AtomicBool::new(false);
        let read = |engine: &mut Engine, page: &RgbaImage, x| {
            engine
                .read_region(page, Area { x, y: 0, w, h }, &cancel)
                .unwrap()
        };
        let a = read(&mut engine, &page, 0);
        assert!(!a.is_empty());
        let b = read(&mut engine, &page, w);
        assert_eq!(engine.layouts.len(), 1);
        assert_eq!(a.len(), b.len());
        for (left, right) in a.iter().zip(&b) {
            assert_eq!(left.text, right.text);
            assert_eq!(left.area.x + w, right.area.x);
        }
        for p in page.pixels_mut() {
            p[3] = 0;
        }
        assert!(read(&mut engine, &page, w).is_empty());
        assert!(engine.layouts.len() >= 2);
        assert!(engine
            .locate_region(&page, Area { x: 0, y: 0, w, h }, &AtomicBool::new(true))
            .is_err());
    }

    #[test]
    #[ignore = "paired offline OCR measurement on retained consecutive frames"]
    fn bench_rten_sparse_frames() {
        let src = image::open("tests/fixtures/mushroom-video-arrow.png")
            .unwrap()
            .into_rgba8();
        let frame = image::imageops::resize(&src, 1366, 768, image::imageops::FilterType::Triangle);
        let mut altered = frame.clone();
        altered.put_pixel(10, 10, image::Rgba([1, 2, 3, 255]));
        altered.put_pixel(1350, 750, image::Rgba([3, 2, 1, 255]));
        let frames = [Arc::new(frame), Arc::new(altered)];
        assert_eq!(changed(&frames[0], &frames[1]).unwrap().len(), 2);
        let cancel = AtomicBool::new(false);
        let mut engines = [Engine::new().unwrap(), Engine::new().unwrap()];
        let mut times = [Vec::new(), Vec::new()];
        let mut reference = None;
        for i in 0..12 {
            for path in [i % 2, 1 - i % 2] {
                let engine = &mut engines[path];
                if path == 0 {
                    engine.previous = Weak::new();
                }
                let idx = i % 2;
                let mut lines = Vec::new();
                let start = std::time::Instant::now();
                engine
                    .read(&frames[idx], &cancel, |batch| {
                        lines.extend(batch.iter().map(|line| line.text.clone()));
                        false
                    })
                    .unwrap();
                let us = start.elapsed().as_micros();
                lines.sort();
                assert!(!lines.is_empty());
                if let Some(ref original) = reference {
                    assert_eq!(&lines, original);
                } else {
                    reference = Some(lines);
                }
                if i > 0 {
                    times[path].push(us);
                }
            }
        }
        for values in &mut times {
            values.sort_unstable();
        }
        eprintln!(
            "ocr_retained full_us={} sparse_us={} lines={}",
            times[0][5],
            times[1][5],
            reference.unwrap().len()
        );
    }

    #[test]
    #[ignore = "profiling benchmark for real user 1366x768 Rten OCR workload"]
    fn bench_rten_1366x768_breakdown() {
        std::env::set_var("AUTOKEY_OCR_BACKEND", "rten");
        std::env::set_var("RTEN_NUM_THREADS", model::threads().to_string());
        let mut engine = Engine::new().unwrap();
        let src = image::open("tests/fixtures/mushroom-video-arrow.png")
            .unwrap()
            .into_rgba8();
        let frame = Arc::new(image::imageops::resize(
            &src,
            1366,
            768,
            image::imageops::FilterType::Triangle,
        ));
        let cancel = AtomicBool::new(false);
        // Measure detail_areas count on this game screenshot
        let details = detail_areas(&frame);
        println!("detail_areas count={} areas={details:?}", details.len());
        // Measure global locate + read
        let t0 = std::time::Instant::now();
        let region = content(&frame).unwrap();
        let global_boxes = engine.locate_region(&frame, region, &cancel).unwrap();
        let t_det = t0.elapsed();
        let t1 = std::time::Instant::now();
        let global_lines = engine.read_region(&frame, region, &cancel).unwrap();
        let t_read_cached_det = t1.elapsed();
        // Now test full engine.read on slightly mutated frame (cold layout)
        let mut frame2 = (*frame).clone();
        frame2.put_pixel(10, 10, image::Rgba([1, 2, 3, 255]));
        frame2.put_pixel(1350, 750, image::Rgba([3, 2, 1, 255]));
        let frame2 = Arc::new(frame2);
        let mut total_lines = 0usize;
        let t2 = std::time::Instant::now();
        engine
            .read(&frame2, &cancel, |lines| {
                total_lines += lines.len();
                false
            })
            .unwrap();
        let t_full_miss = t2.elapsed();
        println!(
            "rten threads={} global_det={:?} global_boxes={} global_rec_after_det={:?} global_lines={} full_read_miss={:?} total_lines={}",
            model::threads(),
            t_det,
            global_boxes.len(),
            t_read_cached_det,
            global_lines.len(),
            t_full_miss,
            total_lines
        );
    }
}
