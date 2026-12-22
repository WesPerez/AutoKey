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
    worker: FrameWorker,
}

pub(crate) static MATCH_GATE: once_cell::sync::Lazy<Arc<MatchGate>> =
    once_cell::sync::Lazy::new(Arc::default);
struct MatchLease(Arc<MatchGate>);
impl Drop for MatchLease {
    fn drop(&mut self) {
        self.0.busy.store(false, Ordering::Release);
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
        thread::sleep(Duration::from_millis(10));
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
    for y in 0..frame.height() {
        let mut next = BTreeMap::new();
        let mut x = 0;
        while x < frame.width() {
            if frame.get_pixel(x, y)[3] != 0 {
                x += 1;
                continue;
            }
            let start = x;
            while x < frame.width() && frame.get_pixel(x, y)[3] == 0 {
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
    for [left, top, right, bottom] in visible {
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
}
