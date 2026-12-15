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
        let mut detector = Detector::default();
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
                    reading.log(self.run_id, self.frames, grabbed, elapsed, &im, &found);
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
                            return Ok(seq);
                        }
                        previous = Some((seq, size));
                    } else {
                        previous = None;
                        reason = reading.note;
                    }
                }
                Err(e) => {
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
        self.state.lock().prompts = vec![Reading {
            sequence: None,
            note: reason.clone(),
        }];
        bail!("方向识别超时 · {reason}，未发送方向")
    }
    pub(super) fn collect(&mut self, key: u16) -> Result<()> {
        self.status("已到达紫点 · 发送采集键");
        self.tap_once(key, 0)?;
        self.wait(55, true)?;
        let sequence = self.scan_prompt(true)?;
        self.status(format!("已确认 {} · 正在按序输入", sequence.text()));
        for (i, k) in sequence.keys().into_iter().enumerate() {
            if i != 0 {
                self.wait(self.options.arrow_gap, true)?;
            }
            self.tap_once(k, i + 1)?;
            self.state.lock().sent = i + 1;
        }
        self.check(true)?;
        self.event("nav_sequence", "sent=4");
        Ok(())
    }
    fn tap_once(&self, key: u16, index: usize) -> Result<()> {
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
        self.wait(55, true)?;
        held.release(key)?;
        self.check(true)
    }
}
