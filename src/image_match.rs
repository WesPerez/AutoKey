//! Shared Screen Watch preparation, pixels and bounded execution for both features.
use anyhow::Result;
use screen_watch_detector::{
    config::WatchConfig,
    detect::{DetectError, PreparedDetector, RgbFrame},
};
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};

pub(crate) fn prepare(
    images: impl IntoIterator<Item = (u64, RgbFrame)>,
    threshold: u16,
) -> Result<Option<Arc<PreparedDetector>>> {
    // Leave CPU time for the foreground application. The same bounded pool
    // serves monitoring and every workflow, including single-image scans.
    let workers = std::thread::available_parallelism().map_or(1, |n| match n.get() {
        1..=2 => 1,
        3..=7 => 2,
        _ => 4,
    });

    anyhow::ensure!(
        (500..=1000).contains(&threshold),
        "匹配阈值必须在 50% 到 100% 之间"
    );
    let mut frames = BTreeMap::new();
    let mut targets = Vec::new();
    for (id, frame) in images {
        let id = id.to_string();
        frames.insert(std::path::PathBuf::from(&id), frame);
        targets.push(serde_json::json!({"kind":"template", "name":id, "id":id,
            "path":id, "threshold":threshold as f32 / 1000.0, "scales":1.0}));
    }
    if targets.is_empty() {
        return Ok(None);
    }
    let config: WatchConfig = serde_json::from_value(serde_json::json!({
        "template_workers":workers, "targets":targets
    }))?;
    Ok(Some(Arc::new(PreparedDetector::from_config_with_loader(
        &config,
        "",
        |path| {
            frames
                .remove(path)
                .ok_or_else(|| DetectError::TemplateDecode {
                    path: path.into(),
                    message: "template missing".into(),
                })
        },
    )?)))
}

pub(crate) fn rgb_frame(image: image::RgbaImage) -> screen_watch_detector::detect::RgbFrame {
    let rgb = image::DynamicImage::ImageRgba8(image).into_rgb8();
    screen_watch_detector::detect::RgbFrame {
        width: rgb.width(),
        height: rgb.height(),
        pixels: rgb.into_raw(),
    }
}
type Job = Box<dyn FnOnce() + Send>;

#[derive(Default)]
pub(crate) struct FrameWorker {
    sender: parking_lot::Mutex<Option<std::sync::mpsc::SyncSender<Job>>>,
}

impl FrameWorker {
    // The lease serializes admission. A rendezvous cannot queue a frame or
    // lose it as an idle worker times out. A disconnected worker is replaced.
    pub(crate) fn dispatch(
        &self,
        name: &'static str,
        init: fn(),
        work: impl FnOnce() + Send + 'static,
    ) -> Result<()> {
        let mut job: Job = Box::new(work);
        let mut worker = self.sender.lock();
        if let Some(sender) = worker.as_ref() {
            match sender.try_send(job) {
                Ok(()) => return Ok(()),
                Err(
                    std::sync::mpsc::TrySendError::Disconnected(pending)
                    | std::sync::mpsc::TrySendError::Full(pending),
                ) => job = pending,
            }
        }
        let (sender, receiver) = std::sync::mpsc::sync_channel::<Job>(0);
        thread::Builder::new().name(name.into()).spawn(move || {
            init();
            job();
            while let Ok(next) = receiver.recv_timeout(Duration::from_secs(5)) {
                next();
            }
        })?;
        *worker = Some(sender);
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct MatchGate {
    pub busy: AtomicBool,
    wait_lock: parking_lot::Mutex<()>,
    wake: parking_lot::Condvar,
    worker: FrameWorker,
}

pub(crate) static MATCH_GATE: once_cell::sync::Lazy<Arc<MatchGate>> =
    once_cell::sync::Lazy::new(Arc::default);
struct MatchLease(Arc<MatchGate>);
impl Drop for MatchLease {
    fn drop(&mut self) {
        let _guard = self.0.wait_lock.lock();
        self.0.busy.store(false, Ordering::Release);
        self.0.wake.notify_one();
    }
}
struct CancelMatch(Arc<AtomicBool>);
impl Drop for CancelMatch {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}
pub(crate) fn run_detection<T: Send + 'static>(
    gate: Arc<MatchGate>,
    work: impl FnOnce() -> T + Send + 'static,
    check: &mut impl FnMut() -> Result<()>,
) -> Result<T> {
    loop {
        check()?;
        if gate
            .busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            break;
        }
        let mut guard = gate.wait_lock.lock();
        if gate.busy.load(Ordering::Acquire) {
            gate.wake.wait_for(&mut guard, Duration::from_millis(10));
        }
    }
    let lease = MatchLease(gate.clone());
    let cancelled = Arc::new(AtomicBool::new(false));
    let _cancel = CancelMatch(cancelled.clone());
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    gate.worker.dispatch(
        "image-match",
        screen_watch_detector::detect::enter_background_work_mode,
        move || {
            let _lease = lease;
            let result = screen_watch_detector::detect::with_cancellation(cancelled, work);
            let _ = tx.send(result);
        },
    )?;
    loop {
        check()?;
        match rx.recv_timeout(Duration::from_millis(10)) {
            Ok(result) => {
                check()?;
                return Ok(result);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => anyhow::bail!("识图线程已退出"),
        }
    }
}

// Test groups of alpha bytes together, including odd-width row tails.
// Alpha 1..254 is visible just like 255. RGB has no bearing on coverage.
pub(crate) fn fully_visible(rgba: &[u8]) -> bool {
    let (groups, tail) = rgba.as_chunks::<64>();
    groups.iter().all(|group| {
        let mut covered = false;
        for pixel in group.chunks_exact(4) {
            covered |= pixel[3] == 0;
        }
        !covered
    }) && tail.chunks_exact(4).all(|pixel| pixel[3] != 0)
}

pub(crate) fn visible_rect(frame: &image::RgbaImage, [x, y, w, h]: [u32; 4]) -> bool {
    (y..y + h).all(|row| {
        let start = (row as usize * frame.width() as usize + x as usize) * 4;
        fully_visible(&frame.as_raw()[start..start + w as usize * 4])
    })
}

/// Derive maximal visible rectangles before matching. Splitting into overlapping
/// bands preserves templates crossing an arbitrary partition boundary.
fn visible_regions(frame: &image::RgbaImage) -> Result<Vec<[u32; 4]>> {
    if fully_visible(frame.as_raw()) {
        return Ok(vec![[0, 0, frame.width(), frame.height()]]);
    }
    let mut covered = Vec::<[u32; 4]>::new();
    let mut active = BTreeMap::<(u32, u32), usize>::new();
    let width = frame.width();
    let stride = width as usize * 4;
    let raw = frame.as_raw();
    for y in 0..frame.height() {
        let row = &raw[y as usize * stride..(y as usize + 1) * stride];
        if fully_visible(row) {
            active.clear();
            continue;
        }
        let mut next = BTreeMap::new();
        let mut x = 0u32;
        while x < width {
            if row[x as usize * 4 + 3] != 0 {
                x += 1;
                continue;
            }
            let start = x;
            while x < width && row[x as usize * 4 + 3] == 0 {
                x += 1;
            }
            let index = if let Some(index) = active.get(&(start, x)) {
                covered[*index][3] = y + 1;
                *index
            } else {
                covered.push([start, y, x, y + 1]);
                covered.len() - 1
            };
            next.insert((start, x), index);
        }
        active = next;
    }
    let mut regions = vec![[0, 0, frame.width(), frame.height()]];
    for [l, t, r, b] in covered {
        let mut split = Vec::new();
        for [x, y, right, bottom] in regions {
            if l >= right || r <= x || t >= bottom || b <= y {
                split.push([x, y, right, bottom]);
                continue;
            }
            if l > x {
                split.push([x, y, l.min(right), bottom]);
            }
            if r < right {
                split.push([r.max(x), y, right, bottom]);
            }
            if t > y {
                split.push([x, y, right, t.min(bottom)]);
            }
            if b < bottom {
                split.push([x, b.max(y), right, bottom]);
            }
        }
        split.sort_unstable();
        split.dedup();
        regions = split
            .iter()
            .copied()
            .enumerate()
            .filter(|(i, a)| {
                !split.iter().enumerate().any(|(j, b)| {
                    i != &j && b[0] <= a[0] && b[1] <= a[1] && b[2] >= a[2] && b[3] >= a[3]
                })
            })
            .map(|(_, r)| r)
            .collect();
        anyhow::ensure!(regions.len() <= 128, "目标被过多窗口遮挡，请保持识图区可见");
    }
    Ok(regions)
}

/// Subtract already-searched rectangles while keeping an exact `(max_w - 1, max_h - 1)`
/// overlap collar around newly exposed strips so no template straddling the boundary can
/// ever be missed, eliminating 2x-4x duplicate full-frame scans caused by small edge overlays.
fn trim_overlapping_regions(
    mut regions: Vec<[u32; 4]>,
    max_dims: Option<(u32, u32)>,
) -> Vec<[u32; 4]> {
    let Some((max_w, max_h)) = max_dims else {
        return regions;
    };
    if regions.len() <= 1 {
        return regions;
    }
    let pad_x = max_w.saturating_sub(1);
    let pad_y = max_h.saturating_sub(1);
    // Scan the largest visible rectangle first so subsequent strips shrink maximally.
    regions.sort_by(|a, b| {
        let area_a = u64::from(a[2] - a[0]) * u64::from(a[3] - a[1]);
        let area_b = u64::from(b[2] - b[0]) * u64::from(b[3] - b[1]);
        area_b.cmp(&area_a).then_with(|| a.cmp(b))
    });
    let mut scanned: Vec<[u32; 4]> = Vec::with_capacity(regions.len());
    let mut out: Vec<[u32; 4]> = Vec::with_capacity(regions.len());
    for rect in regions {
        let mut pending = vec![rect];
        for &[sl, st, sr, sb] in &scanned {
            let mut next = Vec::with_capacity(pending.len());
            for [x, y, r, b] in pending {
                if sl >= r || sr <= x || st >= b || sb <= y {
                    next.push([x, y, r, b]);
                    continue;
                }
                // Every placement strictly inside `scanned` was already evaluated.
                // Only keep strips outside `scanned`, expanded inward by `(pad_x, pad_y)`
                // and clamped back to `[x, y, r, b]`.
                if x < sl {
                    next.push([x, y, sl.saturating_add(pad_x).min(r), b]);
                }
                if r > sr {
                    next.push([sr.saturating_sub(pad_x).max(x), y, r, b]);
                }
                if y < st {
                    next.push([x, y, r, st.saturating_add(pad_y).min(b)]);
                }
                if b > sb {
                    next.push([x, sb.saturating_sub(pad_y).max(y), r, b]);
                }
            }
            pending = next;
            if pending.is_empty() {
                break;
            }
        }
        if pending.is_empty() {
            continue;
        }
        pending.sort_unstable();
        pending.dedup();
        // Drop sub-rectangles already covered by another pending strip.
        let filtered: Vec<[u32; 4]> = pending
            .iter()
            .copied()
            .enumerate()
            .filter(|(i, a)| {
                !pending.iter().enumerate().any(|(j, b)| {
                    i != &j && b[0] <= a[0] && b[1] <= a[1] && b[2] >= a[2] && b[3] >= a[3]
                })
            })
            .map(|(_, r)| r)
            .collect();
        // Only adopt trimmed strips when they actually reduce total pixel area.
        let orig_area = u64::from(rect[2] - rect[0]) * u64::from(rect[3] - rect[1]);
        let trimmed_area: u64 = filtered
            .iter()
            .map(|r| u64::from(r[2] - r[0]) * u64::from(r[3] - r[1]))
            .sum();
        if trimmed_area < orig_area {
            out.extend(filtered);
        } else {
            out.push(rect);
        }
        scanned.push(rect);
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ScanMode {
    Monitor,
    Presence,
    Click,
}

/// No visible rectangle is large enough to search any workflow template.
#[derive(Debug)]
pub(crate) struct NoVisibleSearchArea;
impl std::fmt::Display for NoVisibleSearchArea {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("识图区被遮挡或过小，可见区域放不下任何候选图片")
    }
}
impl std::error::Error for NoVisibleSearchArea {}

pub(crate) fn scan_visible(
    prepared: &PreparedDetector,
    frame: &image::RgbaImage,
    mode: ScanMode,
    previous: &[screen_watch_detector::detect::Match],
) -> Result<Vec<(screen_watch_detector::detect::Match, bool)>> {
    anyhow::ensure!(frame.width() > 0 && frame.height() > 0, "截图为空");
    let monitor = mode == ScanMode::Monitor;
    let mut hits = if !monitor || previous.is_empty() {
        Vec::new()
    } else {
        prepared
            .templates_at_previous_rgba(frame, previous)
            .into_iter()
            .filter(|hit| {
                let [x, y, right, bottom] = hit.box_xyxy;
                visible_rect(frame, [x, y, right - x, bottom - y])
            })
            .map(|hit| (hit, false))
            .collect::<Vec<_>>()
    };
    if monitor && hits.len() == prepared.template_count() {
        return Ok(hits);
    }
    let visible = visible_regions(frame)?;
    if !monitor
        && !visible.iter().any(|[left, top, right, bottom]| {
            prepared.any_template_fits_in(right - left, bottom - top)
        })
    {
        return Err(NoVisibleSearchArea.into());
    }
    let search_rects = trim_overlapping_regions(visible.clone(), prepared.max_template_dimensions());
    // In monitor mode with multiple overlapping visible rectangles (e.g. a small corner overlay)
    // and widely varying template sizes (e.g. 10x10 alongside 265x249), trimming strips by the
    // global max template size forces every small template to rescan a huge overlap collar that
    // was already covered by the primary visible rectangle. Split secondary strips into two size
    // tiers when there is a large spread so small templates only scan their exact narrow collar.
    if monitor && visible.len() > 1 {
        let dims = prepared.template_dimensions();
        if let Some((global_w, global_h)) = prepared.max_template_dimensions() {
            let small_limit_w = global_w / 2;
            let small_limit_h = global_h / 2;
            let small_ids: Vec<&str> = dims
                .iter()
                .filter(|(_, w, h)| *w <= small_limit_w && *h <= small_limit_h)
                .map(|(id, _, _)| id.as_str())
                .collect();
            let large_ids: Vec<&str> = dims
                .iter()
                .filter(|(_, w, h)| *w > small_limit_w || *h > small_limit_h)
                .map(|(id, _, _)| id.as_str())
                .collect();
            if !small_ids.is_empty() && !large_ids.is_empty() {
                let small_max = dims
                    .iter()
                    .filter(|(_, w, h)| *w <= small_limit_w && *h <= small_limit_h)
                    .fold((0u32, 0u32), |(mw, mh), (_, w, h)| (mw.max(*w), mh.max(*h)));
                let mut sorted_visible = visible;
                sorted_visible.sort_by(|a, b| {
                    let area_a = u64::from(a[2] - a[0]) * u64::from(a[3] - a[1]);
                    let area_b = u64::from(b[2] - b[0]) * u64::from(b[3] - b[1]);
                    area_b.cmp(&area_a).then_with(|| a.cmp(b))
                });
                let primary = sorted_visible[0];
                let small_rects =
                    trim_overlapping_regions(sorted_visible.clone(), Some(small_max));
                let large_rects =
                    trim_overlapping_regions(sorted_visible, Some((global_w, global_h)));
                // Scan the primary (largest) rectangle once for all unmatched templates.
                let scan_one = |rect: [u32; 4],
                                extra_exclude: &[&str],
                                hits: &mut Vec<(screen_watch_detector::detect::Match, bool)>| {
                    let [left, top, right, bottom] = rect;
                    if !prepared.any_template_fits_in(right - left, bottom - top) {
                        return;
                    }
                    let mut matched: Vec<&str> =
                        hits.iter().map(|(h, _)| h.target_id.as_str()).collect();
                    for &id in extra_exclude {
                        if !matched.contains(&id) {
                            matched.push(id);
                        }
                    }
                    if matched.len() >= prepared.template_count() {
                        return;
                    }
                    let cache = prepared.rgba_region(frame, rect);
                    for mut hit in prepared.templates_excluding(&cache, &matched) {
                        hit.box_xyxy[0] += left;
                        hit.box_xyxy[2] += left;
                        hit.box_xyxy[1] += top;
                        hit.box_xyxy[3] += top;
                        if !hits
                            .iter()
                            .any(|(h, _)| h.target_id == hit.target_id && h.box_xyxy == hit.box_xyxy)
                        {
                            hits.push((hit, false));
                        }
                    }
                };
                scan_one(primary, &[], &mut hits);
                if hits.len() < prepared.template_count() {
                    for rect in small_rects.into_iter().skip(1) {
                        scan_one(rect, &large_ids, &mut hits);
                    }
                }
                if hits.len() < prepared.template_count() {
                    for rect in large_rects.into_iter().skip(1) {
                        scan_one(rect, &small_ids, &mut hits);
                    }
                }
                return Ok(hits);
            }
        }
    }
    for [left, top, right, bottom] in search_rects {
        if !prepared.any_template_fits_in(right - left, bottom - top) {
            continue;
        }
        let rect = [left, top, right, bottom];
        let cache = prepared.rgba_region(frame, rect);
        let found = if mode == ScanMode::Click && prepared.template_count() == 1 {
            prepared.click_templates(&cache)
        } else if !monitor {
            prepared
                .best_alternative(&cache)
                .into_iter()
                .map(|h| (h, false))
                .collect()
        } else {
            let matched: Vec<_> = hits.iter().map(|(h, _)| h.target_id.as_str()).collect();
            prepared
                .templates_excluding(&cache, &matched)
                .into_iter()
                .map(|h| (h, false))
                .collect()
        };
        for (mut hit, ambiguous) in found {
            hit.box_xyxy[0] += left;
            hit.box_xyxy[2] += left;
            hit.box_xyxy[1] += top;
            hit.box_xyxy[3] += top;
            if !hits
                .iter()
                .any(|(h, _): &(screen_watch_detector::detect::Match, bool)| {
                    h.target_id == hit.target_id && h.box_xyxy == hit.box_xyxy
                })
            {
                hits.push((hit, ambiguous));
            } else if ambiguous {
                for (h, a) in &mut hits {
                    if h.target_id == hit.target_id && h.box_xyxy == hit.box_xyxy {
                        *a = true;
                    }
                }
            }
        }
        if monitor && hits.len() == prepared.template_count() {
            break;
        }
    }
    Ok(hits)
}

/// One overwritten diagnostic frame per feature, at most once a minute. Never
/// keep a sequence of screenshots; these show the actual input to the matcher.
pub(crate) fn record_miss(frame: &image::RgbaImage, workflow: bool) {
    #[cfg(not(test))]
    {
        static LAST: std::sync::Mutex<[Option<std::time::Instant>; 2]> =
            std::sync::Mutex::new([None, None]);
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let index = usize::from(workflow);
        let now = std::time::Instant::now();
        if last[index].is_some_and(|t| now.duration_since(t) < Duration::from_secs(60)) {
            return;
        }
        last[index] = Some(now);
        drop(last);
        let directory = crate::config::app_directory().join("logs");
        let _ = std::fs::create_dir_all(&directory);
        let name = if workflow {
            "workflow-last-miss.png"
        } else {
            "monitor-last-miss.png"
        };
        let path = directory.join(name);
        match frame.save(&path) {
            Ok(()) => crate::logging::log_event(
                "image_miss",
                &format!(
                    "source={} frame={}x{} capture={}",
                    if workflow { "workflow" } else { "monitor" },
                    frame.width(),
                    frame.height(),
                    path.display()
                ),
            ),
            Err(error) => crate::logging::log_error("image_miss_save", &error),
        }
    }
    #[cfg(test)]
    let _ = (frame, workflow);
}

/// Common cadence for long-lived image conditions and background monitoring.
pub(crate) fn scan_delay(interval_ms: u32, elapsed: Duration, failed: bool) -> Duration {
    if failed {
        return Duration::from_secs(2);
    }
    let interval = Duration::from_millis(interval_ms.into());
    if elapsed >= interval {
        Duration::from_millis(250)
    } else {
        interval
            .saturating_sub(elapsed)
            .max(Duration::from_millis(80))
    }
}

#[cfg(test)]
mod worker_tests {
    use super::*;

    #[test]
    fn opaque_fast_path_checks_all_alphas_including_partial_groups() {
        for n in 1..66 {
            let mut data = vec![0; 4 * n];
            for (i, p) in data.chunks_exact_mut(4).enumerate() {
                p[3] = (i + 1) as u8;
            }
            assert!(fully_visible(&data));
            for x in 0..n {
                data[x * 4 + 3] = 0;
                assert!(!fully_visible(&data));
                data[x * 4 + 3] = 255;
            }
        }
    }
    #[test]
    fn isolated_worker_can_restart_after_its_channel_closes() {
        let gate = Arc::new(MatchGate::default());
        let run =
            || run_detection(gate.clone(), || thread::current().id(), &mut || Ok(())).unwrap();
        let first = run();
        // Model the idle receive timeout without adding a five-second sleep.
        let (closed, rx) = std::sync::mpsc::sync_channel(0);
        drop(rx);
        *gate.worker.sender.lock() = Some(closed);
        assert_ne!(first, run());
        for _ in 0..40 {
            assert_eq!(
                run_detection(gate.clone(), || 42, &mut || Ok(())).unwrap(),
                42
            );
        }
    }

    #[test]
    fn trim_overlapping_regions_removes_redundant_pixels_without_missing_boundary_templates() {
        let frame_w = 1366u32;
        let frame_h = 768u32;
        let mut frame = image::RgbaImage::from_pixel(frame_w, frame_h, image::Rgba([20, 40, 60, 255]));
        // Simulate a 1% edge overlay (like covered_rects=1 masked_percent=1 in production logs).
        for y in 0..60 {
            for x in 1200..1366 {
                frame.put_pixel(x, y, image::Rgba([0, 0, 0, 0]));
            }
        }
        let visible = visible_regions(&frame).unwrap();
        assert_eq!(visible.len(), 2);
        let orig_pixels: u64 = visible
            .iter()
            .map(|r| u64::from(r[2] - r[0]) * u64::from(r[3] - r[1]))
            .sum();
        let tpl_w = 32u32;
        let tpl_h = 24u32;
        let trimmed = trim_overlapping_regions(visible.clone(), Some((tpl_w, tpl_h)));
        let trimmed_pixels: u64 = trimmed
            .iter()
            .map(|r| u64::from(r[2] - r[0]) * u64::from(r[3] - r[1]))
            .sum();
        // Almost cuts searched pixel area in half (from ~1.93M down to ~1.06M).
        assert!(
            trimmed_pixels * 10 < orig_pixels * 6,
            "expected major area reduction: orig={orig_pixels}, trimmed={trimmed_pixels}"
        );
        // Verify every valid template placement inside the visible frame is covered by at least one trimmed rect.
        for y in (0..=frame_h - tpl_h).step_by(7) {
            for x in (0..=frame_w - tpl_w).step_by(11) {
                let in_visible = visible.iter().any(|r| {
                    x >= r[0] && y >= r[1] && x + tpl_w <= r[2] && y + tpl_h <= r[3]
                });
                let in_trimmed = trimmed.iter().any(|r| {
                    x >= r[0] && y >= r[1] && x + tpl_w <= r[2] && y + tpl_h <= r[3]
                });
                assert_eq!(
                    in_visible, in_trimmed,
                    "placement mismatch at ({x},{y}) for {tpl_w}x{tpl_h}"
                );
            }
        }
    }

    #[test]
    #[ignore = "profiling benchmark for real user 9-template 1366x768 workload"]
    fn bench_user_9_templates_1366x768() {
        let src = image::open("tests/fixtures/mushroom-video-arrow.png")
            .unwrap()
            .into_rgba8();
        let mut frame = image::imageops::resize(
            &src,
            1366,
            768,
            image::imageops::FilterType::Triangle,
        );
        // Simulate 1% corner occlusion (covered_rects=1, masked_percent=1).
        for y in 0..80 {
            for x in 1240..1366 {
                frame.put_pixel(x, y, image::Rgba([0, 0, 0, 0]));
            }
        }
        let dims: [(u64, u32, u32); 9] = [
            (1, 6, 9),
            (2, 10, 10),
            (3, 10, 6),
            (4, 33, 34),
            (5, 51, 23),
            (6, 265, 249),
            (7, 72, 15),
            (8, 86, 21),
            (9, 93, 23),
        ];
        // Synthetic textured templates not present in the frame (miss case = worst case).
        let mut seed = 0x1234_5678u32;
        let mut next_u8 = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed as u8
        };
        let templates: Vec<(u64, RgbFrame)> = dims
            .iter()
            .map(|&(id, w, h)| {
                let img = image::RgbaImage::from_fn(w, h, |_, _| {
                    image::Rgba([next_u8(), next_u8(), next_u8(), 255])
                });
                (id, rgb_frame(img))
            })
            .collect();
        let prepared = prepare(templates.clone(), 900).unwrap().unwrap();
        // Warmup
        let _ = scan_visible(&prepared, &frame, ScanMode::Monitor, &[]).unwrap();
        let mut times = Vec::new();
        for _ in 0..5 {
            let t0 = std::time::Instant::now();
            let hits = scan_visible(&prepared, &frame, ScanMode::Monitor, &[]).unwrap();
            assert!(hits.is_empty());
            times.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        println!("9-templates 1366x768 (1% masked) runs_ms={times:?}");
        // Also test opaque frame
        let opaque = image::imageops::resize(
            &src,
            1366,
            768,
            image::imageops::FilterType::Triangle,
        );
        let mut opaque_times = Vec::new();
        for _ in 0..5 {
            let t0 = std::time::Instant::now();
            let hits = scan_visible(&prepared, &opaque, ScanMode::Monitor, &[]).unwrap();
            assert!(hits.is_empty());
            opaque_times.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        println!("9-templates 1366x768 (opaque) runs_ms={opaque_times:?}");
    }

    #[test]
    fn monitor_two_tier_trim_matches_small_and_large_templates_across_occlusion_seams() {
        let mut frame =
            image::RgbaImage::from_fn(640, 360, |x, y| {
                let v = ((x.wrapping_mul(37) ^ y.wrapping_mul(91)) & 0x7f) as u8;
                image::Rgba([v, v.wrapping_add(30), v.wrapping_add(60), 255])
            });
        // Corner overlay splitting visible area into two maximal overlapping rectangles:
        // [0, 0, 560, 360] (primary) and [0, 48, 640, 360] (secondary).
        for y in 0..48 {
            for x in 560..640 {
                frame.put_pixel(x, y, image::Rgba([0, 0, 0, 0]));
            }
        }
        let small = image::RgbaImage::from_fn(14, 12, |x, y| {
            image::Rgba([
                ((x * 53 + y * 29) % 251) as u8,
                ((x * 17 + y * 71) % 251) as u8,
                ((x * 97 + y * 13) % 251) as u8,
                255,
            ])
        });
        let large = image::RgbaImage::from_fn(120, 100, |x, y| {
            image::Rgba([
                ((x * 19 + y * 43) % 241) as u8,
                ((x * 61 + y * 11) % 241) as u8,
                ((x * 31 + y * 83) % 241) as u8,
                255,
            ])
        });
        // Place small template straddling the x=560 seam inside the secondary strip (y>=48).
        image::imageops::replace(&mut frame, &small, 554, 120);
        // Place large template straddling the x=560 seam inside the secondary strip (y>=48).
        image::imageops::replace(&mut frame, &large, 500, 180);
        let prepared = prepare(
            vec![(1, rgb_frame(small)), (2, rgb_frame(large))],
            950,
        )
        .unwrap()
        .unwrap();
        let hits = scan_visible(&prepared, &frame, ScanMode::Monitor, &[]).unwrap();
        assert_eq!(hits.len(), 2, "both seam-straddling templates must be found");
        let h1 = hits.iter().find(|(h, _)| h.target_id == "1").unwrap();
        let h2 = hits.iter().find(|(h, _)| h.target_id == "2").unwrap();
        assert_eq!(h1.0.box_xyxy, [554, 120, 568, 132]);
        assert_eq!(h2.0.box_xyxy, [500, 180, 620, 280]);
    }
}
