//! The whole-client detector is only alive between a collection key-up and
//! confirmation, or while the user explicitly runs a read-only preview.
use super::*;
use arrows::{Detection, Detector, Sequence};
use image::RgbaImage;

#[derive(Clone, Debug)]
pub(super) struct Reading {
    pub sequence: Option<Sequence>,
    pub note: String,
}
impl Reading {
    pub fn new(result: &Detection) -> Self {
        let note = if let Some(s) = result.sequence {
            format!("最低匹配 {}%", s.min_score())
        } else if result.conflict == Some("masked_prompt") {
            "方向区域有遮挡，请保持可见".into()
        } else if result.conflict.is_some() {
            "多组或冲突，未确认".into()
        } else {
            format!("候选 {} 个，未找到完整一组", result.candidates.len())
        };
        Self {
            sequence: result.sequence,
            note,
        }
    }
    pub fn log(
        &self,
        run: u64,
        frame: u64,
        capture: Duration,
        classify: Duration,
        image: &RgbaImage,
        result: &Detection,
    ) {
        let quality = if result.sequence.is_none() {
            vision::sample_quality(image)
        } else {
            String::new()
        };
        crate::logging::navigation(
            "nav_arrows",
            &format!(
                "run={run} frame={frame} size={:?} capture_us={} vision_us={} reason={} native_band={:?} components={} ambiguous={} best_rejected={} sequence={:?} boxes={:?} {quality}",
                image.dimensions(),
                capture.as_micros(),
                classify.as_micros(),
                result.reason(),
                result.native_band,
                result.components,
                result.conflict.is_some(),
                result.best_rejected,
                self.sequence.map(Sequence::keys),
                &result.candidates[..result.candidates.len().min(10)]
            ),
        );
    }
}
// Timeouts are data. Cancellation, loss of focus and binding errors must
// propagate directly and can never authorize another collection press.
#[derive(Debug)]
pub(super) struct PromptTimeout(String);
impl std::fmt::Display for PromptTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for PromptTimeout {}

enum Scan {
    Confirmed(Sequence),
    Timeout { note: String, retryable: bool },
}
#[derive(Default)]
struct Evidence {
    partial: u32,
    peak: usize,
    conflict: bool,
}
impl Evidence {
    fn observe(&mut self, found: &Detection) {
        self.conflict |= found.conflict.is_some();
        if (found.reason() == "incomplete" && found.candidates.len() >= 2)
            || (found.reason() == "row_geometry" && found.same_row())
        {
            self.partial += 1;
            self.peak = self.peak.max(found.candidates.len());
        }
    }
    fn timeout(&self, last: String) -> Scan {
        let retryable = !self.conflict && self.partial >= 2;
        let note = if retryable && self.peak == 4 {
            "检测到四个箭头，排列未通过复核".into()
        } else if retryable {
            format!("最多确认 {} / 4 个箭头，未形成完整一组", self.peak)
        } else {
            last
        };
        Scan::Timeout { note, retryable }
    }
}
impl Worker {
    fn prompt_image(&self) -> Result<RgbaImage> {
        #[cfg(not(test))]
        {
            let target = self.snap.target();
            let (w, h) = platform::client_size(target)?;
            platform::navigation_frame(target, Some([0, 0, w, h]))
        }
        #[cfg(test)]
        {
            tests::capture_prompt()
        }
    }
    pub(super) fn scan_prompt(&mut self, active: bool) -> Result<Sequence> {
        match self.scan(active, &mut Detector::default())? {
            Scan::Confirmed(seq) => Ok(seq),
            Scan::Timeout { note, .. } => bail!("方向识别超时 · {note}，未发送方向"),
        }
    }
    fn scan(&mut self, active: bool, detector: &mut Detector) -> Result<Scan> {
        let mut evidence = Evidence::default();
        let mut last_log = None;
        let start = Instant::now();
        let budget = Duration::from_millis(self.options.arrow_timeout);
        let mut previous: Option<(Sequence, (u32, u32))> = None;
        let mut reason = String::from("没有读到完整画面");
        self.status(if active {
            "已发送采集键 · 等待四个方向"
        } else {
            "正在识别窗口方向 · 仅预览"
        });
        loop {
            self.check(active)?;
            if start.elapsed() >= budget {
                break;
            }
            self.frames += 1;
            let begin = Instant::now();
            let image = self.prompt_image();
            let grabbed = begin.elapsed();
            self.check(active)?;
            match image {
                Ok(im) => {
                    let size = im.dimensions();
                    let classify = Instant::now();
                    let found = detector.read(&im);
                    let elapsed = classify.elapsed();
                    let reading = Reading::new(&found);
                    evidence.observe(&found);
                    if found.sequence.is_some()
                        || last_log
                            .is_none_or(|t: Instant| t.elapsed() >= Duration::from_millis(500))
                    {
                        reading.log(self.run_id, self.frames, grabbed, elapsed, &im, &found);
                        last_log = Some(Instant::now());
                    }
                    self.check(active)?;
                    if let Some(seq) = reading.sequence {
                        reason = "方向或位置未连续稳定".into();
                        if previous.is_some_and(|(old, frame)| frame == size && old.agrees(seq))
                            && start.elapsed() < budget
                        {
                            self.state.lock().prompts = vec![reading];
                            self.event(
                                "nav_confirm",
                                format!(
                                    "active={active} keys={:?} roi={:?} elapsed_ms={}",
                                    seq.keys(),
                                    seq.region(size),
                                    start.elapsed().as_millis()
                                ),
                            );
                            return Ok(Scan::Confirmed(seq));
                        }
                        previous = Some((seq, size));
                    } else {
                        previous = None;
                        reason = reading.note;
                    }
                }
                Err(e) => {
                    evidence.partial = 0;
                    reason = format!("{e:#}");
                    self.event("nav_arrows", format!("capture_error={reason}"));
                    previous = None;
                }
            }
            // No continuous scan: review at most ~11x/s, including capture cost.
            let wait = Duration::from_millis(95)
                .saturating_sub(begin.elapsed())
                .max(Duration::from_millis(25))
                .min(budget.saturating_sub(start.elapsed()));
            self.wait(wait.as_millis() as u64 + 1, active)?;
        }
        let timeout = evidence.timeout(reason);
        if let Scan::Timeout { note, .. } = &timeout {
            self.state.lock().prompts = vec![Reading {
                sequence: None,
                note: note.clone(),
            }];
        }
        Ok(timeout)
    }
    fn review_arrival(&mut self, arrival: &Scene) -> Result<()> {
        let (origin, target) = arrival.pair().context("没有已确认的采集位置")?;
        // The purple diamond can be covered by the player. This check
        // authorizes a stationary retry only, never a new movement or route.
        for n in 0..2 {
            if n != 0 {
                self.wait(self.options.moving, true)?;
            }
            let current = self
                .read(false)?
                .context(SceneLost("采集重试时地图不可见"))?;
            self.check(true)?;
            let player = current.player.context(SceneLost("采集重试时黄点不可见"))?;
            let support = current.terrain.on(player);
            ensure!(
                !current.ambiguous
                    && current.frame == arrival.frame
                    && current.terrain.consistent_with(&arrival.terrain)
                    && support.is_some()
                    && support == current.terrain.on(target)
                    && player.0.abs_diff(origin.0) <= 2
                    && player.1.abs_diff(origin.1) <= 2
                    && player.0.abs_diff(target.0) <= 3
                    && current.goal.map_or(
                        arrival.tracked && current.terrain.anchored,
                        |goal| near(goal, target) && player.0.abs_diff(goal.0) <= 3
                    ),
                SceneLost("采集位置或目标已变化，取消重试")
            );
        }
        Ok(())
    }
    pub(super) fn collect(&mut self, key: u16, arrival: &Scene, phase: &mut Stage) -> Result<()> {
        let mut detector = Detector::default();
        let mut retries = 0;
        let sequence = loop {
            self.status("已到达紫点 · 发送采集键");
            self.state.lock().prompts.clear();
            self.tap_once(key, 0, phase)?;
            self.wait(55, true)?;
            match self.scan(true, &mut detector)? {
                Scan::Confirmed(seq) => break seq,
                Scan::Timeout { note, retryable } => {
                    if !retryable || retries >= self.options.collect_retries {
                        return Err(PromptTimeout(format!(
                            "方向识别超时 · {note}，已重试 {retries} 次，未发送方向"
                        ))
                        .into());
                    }
                    retries += 1;
                    self.event(
                        "nav_retry",
                        format!("attempt={retries} delay_ms=3000 reason={note}"),
                    );
                    self.status(format!(
                        "{note} · 3 秒后重试采集 {retries}/{}",
                        self.options.collect_retries
                    ));
                    self.wait(3000, true)?;
                    self.review_arrival(arrival)?;
                }
            }
        };
        self.status(format!("已确认 {} · 正在按序输入", sequence.text()));
        for (i, k) in sequence.keys().into_iter().enumerate() {
            let delay = arrow_interval();
            self.event("nav_delay", format!("index={} delay_ms={delay}", i + 1));
            self.wait(delay, true)?;
            self.tap_once(k, i + 1, phase)?;
            self.state.lock().sent = i + 1;
        }
        self.check(true)?;
        self.event("nav_sequence", "sent=4");
        Ok(())
    }
    fn tap_once(&self, key: u16, index: usize, phase: &mut Stage) -> Result<()> {
        let mut held = Held::new();
        let stage = if index == 0 {
            "nav_collect"
        } else {
            "nav_sequence"
        };
        self.event(
            stage,
            format!("owner={} index={index} vk={key} tap_ms=55", held.owner),
        );
        held.press(self, key)?;
        // A blocked first key has produced no output and can safely be retried.
        *phase = Stage::Collecting;
        self.wait(55, true)?;
        held.release(key)?;
        self.check(true)
    }
}

// First arrow and all subsequent arrows share one independent timing profile.
fn arrow_interval() -> u64 {
    u64::from(crate::humanizer::next_delay(750, 250, usize::MAX).clamp(500, 1000))
}

#[test]
fn first_and_subsequent_delays_stay_in_range() {
    let _guard = crate::humanizer::TEST_LOCK.lock();
    for _ in 0..256 {
        assert!((500..=1000).contains(&arrow_interval()));
    }
}
