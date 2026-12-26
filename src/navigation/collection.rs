//! Scan only between a collection key-up and confirmation, or during preview.
use super::*;
use arrows::{Confirmation, Detection, Detector, Sequence};
use image::RgbaImage;

#[derive(Clone, Debug)]
pub(super) struct Reading {
    pub sequence: Option<Sequence>,
    pub note: String,
}
impl Reading {
    pub fn new(result: &Detection) -> Self {
        let sequence = result.sequence.filter(|s| !s.rotating());
        let note = if let Some(s) = sequence {
            format!("最低匹配 {}%", s.min_score())
        } else if result.sequence.is_some() {
            "检测到旋转箭头，需连续画面判断回摆方向".into()
        } else if result.conflict == Some("masked_prompt") {
            "方向区域有遮挡，请保持可见".into()
        } else if result.conflict.is_some() {
            "多组或冲突，未确认".into()
        } else {
            format!("候选 {} 个，未找到完整一组", result.candidates.len())
        };
        Self { sequence, note }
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
// End this encounter but keep the monitor listening. Cancellation, loss of
// focus and binding errors propagate separately and never authorize a retry.
#[derive(Debug)]
pub(super) enum CollectionStopped {
    Stop(String),
    Exhausted(String, Box<Scene>),
}
impl std::fmt::Display for CollectionStopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stop(note) | Self::Exhausted(note, _) => f.write_str(note),
        }
    }
}
impl std::error::Error for CollectionStopped {}

#[derive(Clone, Copy, PartialEq)]
enum ScanMode {
    Preview,
    Collect,
    BeforeRetry,
}

enum Scan {
    Confirmed(Sequence),
    Timeout { note: String, retryable: bool },
}

// Keep the full width so another symbol on the same row is never cropped
// away. Recheck the whole client before accepting any tracked answer.
struct PromptFrame {
    image: RgbaImage,
    client: (u32, u32),
    top: u32,
}

fn capture_region(size: (u32, u32), tracking: Option<(Sequence, (u32, u32))>) -> Rect {
    let (width, height) = size;
    if let Some((seq, old)) = tracking {
        if size == old {
            let [_, y, _, h] = seq.region(size);
            // Overscan both edges. A diagonal shaft can become vertical
            // between captures, increasing the height of its bounding box.
            let top = y.saturating_sub(h / 2);
            return [0, top, width, (y + h + h / 2).min(height) - top];
        }
    }
    [0, 0, width, height]
}

#[derive(Default)]
struct Evidence {
    partial: u32,
    peak: usize,
    complete: Option<Sequence>,
    conflict: bool,
}
impl Evidence {
    fn observe(&mut self, found: &Detection) {
        // A single full frame interrupts the incomplete streak, but is not
        // a conflict. Only the consecutive-frame check can authorize output.
        let count = found.candidates.len();
        self.peak = self.peak.max(count);
        self.conflict |= found.conflict.is_some() || (count >= 4 && !found.same_row());
        if let Some(seq) = found.sequence {
            self.conflict |= self.complete.is_some_and(|old| !old.agrees(seq));
            self.complete = Some(seq);
            self.partial = 0;
        } else if found.components > 0 && !self.conflict {
            self.partial += 1;
        } else {
            self.partial = 0;
        }
    }
    fn timeout(&self, last: String) -> Scan {
        let rotating = self.complete.is_some_and(Sequence::rotating);
        let retryable = !self.conflict && !rotating && self.partial >= 2;
        let note = if self.conflict {
            format!("扫描期间有冲突或遮挡，取消重试 · {last}")
        } else if rotating {
            "旋转箭头的回摆方向未全部确认".into()
        } else if self.complete.is_some() {
            "曾识别四个方向，未连续两帧确认".into()
        } else if retryable && self.peak == 4 {
            "检测到四个箭头，排列未通过复核".into()
        } else if retryable && self.peak == 0 {
            "未检测到方向箭头".into()
        } else if retryable {
            format!("最多确认 {} / 4 个箭头，未形成完整一组", self.peak)
        } else {
            last
        };
        Scan::Timeout { note, retryable }
    }
}
fn retry_position_matches(arrival: &Scene, current: &Scene, origin: Point, target: Point) -> bool {
    let Some(player) = current.player else {
        return false;
    };
    !current.ambiguous
        && current.frame == arrival.frame
        && current.terrain.consistent_with(&arrival.terrain)
        && current.terrain.at_target(player, target)
        && player.0.abs_diff(origin.0) <= 2
        && player.1.abs_diff(origin.1) <= 2
        && current
            .goal
            .map_or(arrival.tracked && current.terrain.anchored, |goal| {
                near(goal, target) && player.0.abs_diff(goal.0) <= 3
            })
}

impl Worker {
    fn prompt_image(&self, tracking: Option<(Sequence, (u32, u32))>) -> Result<PromptFrame> {
        #[cfg(not(test))]
        let client = platform::client_size(self.snap.target())?;
        #[cfg(test)]
        let full = tests::capture_prompt()?;
        #[cfg(test)]
        let client = full.dimensions();
        let region @ [_, top, _, _] = capture_region(client, tracking);
        #[cfg(not(test))]
        let image = {
            let target = self.snap.target();
            let frame = platform::navigation_frame(target, Some(region))?;
            ensure!(
                platform::client_size(target)? == client,
                "方向识别期间窗口尺寸变化"
            );
            frame
        };
        #[cfg(test)]
        let image = if full.height() == region[3] {
            full
        } else {
            image::imageops::crop_imm(&full, 0, top, client.0, region[3]).to_image()
        };
        Ok(PromptFrame { image, client, top })
    }
    pub(super) fn scan_prompt(&mut self) -> Result<Sequence> {
        match self.scan(ScanMode::Preview, &mut Detector::default(), || Ok(()))? {
            Scan::Confirmed(seq) => Ok(seq),
            Scan::Timeout { note, .. } => bail!("方向识别超时 · {note}，未发送方向"),
        }
    }
    fn scan(
        &mut self,
        mode: ScanMode,
        detector: &mut Detector,
        check_input: impl Fn() -> Result<()>,
    ) -> Result<Scan> {
        let active = mode != ScanMode::Preview;
        let mut samples = 0;
        let mut evidence = Evidence::default();
        let mut last_log = None;
        let start = Instant::now();
        let budget = Duration::from_millis(self.options.arrow_timeout);
        let mut confirmation = Confirmation::default();
        let mut tracking = None;
        let mut reason = String::from("没有读到完整画面");
        self.status(match mode {
            ScanMode::Preview => "正在识别窗口方向 · 仅预览",
            ScanMode::Collect => "已发送采集键 · 等待四个方向",
            ScanMode::BeforeRetry => "重试前复核方向提示",
        });
        loop {
            self.check(active)?;
            if start.elapsed() >= budget {
                break;
            }
            check_input()?;
            samples += 1;
            self.frames += 1;
            let begin = Instant::now();
            let image = self.prompt_image(tracking.take());
            let captured = Instant::now();
            let grabbed = captured.duration_since(begin);
            self.check(active)?;
            check_input()?;
            match image {
                Ok(PromptFrame {
                    image: im,
                    client: size,
                    top,
                }) => {
                    let whole_client = im.dimensions() == size;
                    let classify = Instant::now();
                    let mut found = detector.read(&im);
                    if let Some(row) = &mut found.sequence {
                        row.offset(0, top);
                    }
                    let elapsed = classify.elapsed();
                    let reading = Reading::new(&found);
                    let new_peak = found.candidates.len() > evidence.peak;
                    evidence.observe(&found);
                    if new_peak
                        || reading.sequence.is_some()
                        || last_log
                            .is_none_or(|t: Instant| t.elapsed() >= Duration::from_millis(500))
                    {
                        reading.log(self.run_id, self.frames, grabbed, elapsed, &im, &found);
                        last_log = Some(Instant::now());
                    }
                    self.check(active)?;
                    check_input()?;
                    if let Some(row) = found.sequence {
                        reason = reading.note;
                        let answer = confirmation.observe(row, size, captured);
                        if row.rotating() && answer.is_none() {
                            tracking = Some((row, size));
                        }
                        if let Some(seq) =
                            answer.filter(|_| whole_client && start.elapsed() < budget)
                        {
                            self.state.lock().prompts = vec![Reading {
                                sequence: Some(seq),
                                note: format!("最低匹配 {}%", seq.min_score()),
                            }];
                            self.event(
                                "nav_confirm",
                                format!(
                                    "active={active} keys={:?} rotating={:?} roi={:?} elapsed_ms={}",
                                    seq.keys(),
                                    seq.0.map(|a| a.angle.is_some()),
                                    seq.region(size),
                                    start.elapsed().as_millis()
                                ),
                            );
                            return Ok(Scan::Confirmed(seq));
                        }
                    } else {
                        confirmation.clear();
                        reason = reading.note;
                    }
                }
                Err(e) => {
                    evidence.partial = 0;
                    reason = format!("{e:#}");
                    self.event("nav_arrows", format!("capture_error={reason}"));
                    confirmation.clear();
                }
            }
            // A delayed prompt may have appeared during the retry pause.
            // Give a returned spinning row the same time to turn as a new one.
            let complete = evidence.complete.is_some();
            let rotating = evidence.complete.is_some_and(Sequence::rotating);
            if mode == ScanMode::BeforeRetry
                && (evidence.conflict
                    || (!complete && !rotating && (evidence.partial >= 2 || samples >= 3)))
            {
                break;
            }
            // Charge capture and classification against the interval. An extra
            // 25 ms sleep after each read can skip the whole backward motion.
            let interval = if rotating {
                25
            } else if evidence.peak > 0 {
                50
            } else {
                95
            };
            let wait = Duration::from_millis(interval)
                .saturating_sub(begin.elapsed())
                .min(budget.saturating_sub(start.elapsed()));
            self.wait(wait.as_millis() as u64 + 1, active)?;
        }
        self.event(
            "nav_arrows",
            format!(
                "timeout={} before_retry={} peak={} complete_seen={} partial_streak={} conflict={}",
                start.elapsed() >= budget,
                mode == ScanMode::BeforeRetry,
                evidence.peak,
                evidence.complete.is_some(),
                evidence.partial,
                evidence.conflict
            ),
        );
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
                .read(MapRead::Strict)?
                .context(SceneLost("采集重试时地图不可见"))?;
            self.check(true)?;
            ensure!(
                retry_position_matches(arrival, &current, origin, target),
                SceneLost("采集位置或目标已变化，取消重试")
            );
        }
        Ok(())
    }
    pub(super) fn collect(
        &mut self,
        key: u16,
        arrival: &Scene,
        round: &mut RoundInput,
    ) -> Result<Sequence> {
        let mut detector = Detector::default();
        // The hook excludes our own tagged input. A manual collection or
        // arrow press invalidates pending retries and remaining answer keys.
        let input = || {
            [key, keys::LEFT, keys::RIGHT, keys::UP, keys::DOWN]
                .map(crate::release_recovery::passed_input_stamp)
        };
        let baseline = input();
        round.check_manual(self.options)?;
        let phase = &mut round.stage;
        let check_input = || -> Result<()> {
            ensure!(
                input() == baseline,
                CollectionStopped::Stop("检测到外部采集键或方向键输入，本轮不再发键".into())
            );
            Ok(())
        };
        let mut retries = 0;
        let sequence = loop {
            check_input()?;
            self.status("已到达紫点 · 发送采集键");
            self.state.lock().prompts.clear();
            self.tap_once(key, 0, phase)?;
            self.wait(55, true)?;
            let scan = self.scan(ScanMode::Collect, &mut detector, check_input)?;
            check_input()?;
            match scan {
                Scan::Confirmed(seq) => break seq,
                Scan::Timeout { note, retryable } => {
                    if !retryable || retries >= self.options.collect_retries {
                        let message =
                            format!("方向识别超时 · {note}，已重试 {retries} 次，未发送方向");
                        return Err(if retryable && retries > 0 {
                            CollectionStopped::Exhausted(message, Box::new(arrival.clone()))
                        } else {
                            CollectionStopped::Stop(message)
                        }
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
                    check_input()?;
                    self.review_arrival(arrival)?;
                    self.event(
                        "nav_retry",
                        format!("attempt={retries} position_verified=true"),
                    );
                    match self.scan(ScanMode::BeforeRetry, &mut detector, check_input)? {
                        Scan::Confirmed(seq) => {
                            self.event("nav_retry", "prompt_confirmed=true skipped_collect=true");
                            break seq;
                        }
                        Scan::Timeout {
                            retryable: true, ..
                        } => (),
                        Scan::Timeout { note, .. } => {
                            return Err(CollectionStopped::Stop(format!(
                                "重试前方向提示未通过复核 · {note}，未重按采集键"
                            ))
                            .into());
                        }
                    }
                }
            }
        };
        self.status(format!("已确认 {} · 正在按序输入", sequence.text()));
        for (i, k) in sequence.keys().into_iter().enumerate() {
            let delay = arrow_interval();
            self.event("nav_delay", format!("index={} delay_ms={delay}", i + 1));
            self.wait(delay, true)?;
            check_input()?;
            self.tap_once(k, i + 1, phase)?;
            self.state.lock().sent = i + 1;
            check_input()?;
        }
        self.check(true)?;
        self.event("nav_sequence", "sent=4");
        Ok(sequence)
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
fn single_complete_frame_requires_new_evidence_before_retry() {
    let mut detector = Detector::default();
    let read = |detector: &mut Detector, keys: &[u16]| detector.read(&arrows::tests::prompt(keys));
    let full = read(&mut detector, &[39, 37, 37, 40]);
    let partial = read(&mut detector, &[39]);
    let other = read(&mut detector, &[39, 37, 37, 38]);
    assert!(full.sequence.is_some() && other.sequence.is_some());
    let retry = |e: &Evidence| {
        matches!(
            e.timeout(String::new()),
            Scan::Timeout {
                retryable: true,
                ..
            }
        )
    };
    let mut e = Evidence::default();
    e.observe(&partial);
    e.observe(&partial);
    e.observe(&full);
    assert!(!retry(&e));
    e.observe(&partial);
    assert!(!retry(&e));
    e.observe(&Detection::default());
    e.observe(&partial);
    assert!(!retry(&e));
    e.observe(&partial);
    assert!(retry(&e));
    e.observe(&full);
    assert!(!retry(&e));
    e.observe(&partial);
    e.observe(&partial);
    assert!(retry(&e));
    e.observe(&other);
    e.observe(&partial);
    e.observe(&partial);
    assert!(!retry(&e));
}

#[test]
fn conflicting_positions_or_masked_prompt_block_a_retry_after_a_flash() {
    let mut detector = Detector::default();
    let mut full = detector.read(&arrows::tests::prompt(&[39, 37, 37, 40]));
    let partial = detector.read(&arrows::tests::prompt(&[39]));
    for masked in [false, true] {
        let mut e = Evidence::default();
        e.observe(&full);
        e.observe(&partial);
        if masked {
            e.observe(&Detection {
                conflict: Some("masked_prompt"),
                ..Default::default()
            });
        } else {
            full.sequence.as_mut().unwrap().offset(100, 0);
        }
        e.observe(&full);
        e.observe(&partial);
        e.observe(&partial);
        assert!(e.conflict);
        assert!(matches!(
            e.timeout(String::new()),
            Scan::Timeout {
                retryable: false,
                ..
            }
        ));
    }
}

#[test]
fn empty_candidates_need_visible_frames_and_no_conflicting_reading() {
    let mut evidence = Evidence::default();
    let visible = Detection {
        components: 416,
        best_rejected: 75,
        ..Default::default()
    };
    let retries = |e: &Evidence| {
        matches!(
            e.timeout(String::new()),
            Scan::Timeout {
                retryable: true,
                ..
            }
        )
    };
    evidence.observe(&visible);
    assert!(!retries(&evidence));
    evidence.observe(&visible);
    assert!(retries(&evidence));
    evidence.observe(&Detection::default());
    assert!(!retries(&evidence));
    evidence.observe(&Detection {
        conflict: Some("masked_prompt"),
        ..Default::default()
    });
    evidence.observe(&visible);
    evidence.observe(&visible);
    assert!(!retries(&evidence));
}

#[test]
fn occluded_goal_at_logged_arrival_requires_the_same_position_and_terrain() {
    let arrival = Scene {
        frame: [11, 102, 277, 117],
        player: Some((136, 94)),
        goal: Some((138, 93)),
        tracked: true,
        terrain: plan::Terrain {
            anchored: true,
            shelves: vec![plan::Shelf {
                l: 110,
                r: 160,
                y: 95,
            }],
            ..Default::default()
        },
        ..Default::default()
    };
    let (origin, target) = arrival.pair().unwrap();
    let valid = |s: &Scene| retry_position_matches(&arrival, s, origin, target);
    let mut s = Scene {
        goal: None,
        tracked: false,
        ..arrival.clone()
    };
    assert!(valid(&s));
    s.player = Some((132, 94));
    assert!(!valid(&s));
    s.player = arrival.player;
    s.goal = Some((150, 93));
    assert!(!valid(&s));
    s.goal = None;
    s.terrain.shelves[0].y = 82;
    assert!(!valid(&s));
}

#[test]
fn collection_retry_rejects_a_player_slipping_onto_the_rope() {
    let origin = (50, 32);
    let target = (50, 30);
    let arrival = Scene {
        frame: [0, 0, 220, 150],
        player: Some(origin),
        goal: Some(target),
        terrain: plan::Terrain {
            dark: true,
            anchored: true,
            shelves: [30, 55].map(|y| plan::Shelf { l: 10, r: 90, y }).to_vec(),
            ropes: vec![plan::Rope {
                x: 50,
                upper: 0,
                lower: 1,
                score: 95,
            }],
            ..Default::default()
        },
        ..Default::default()
    };
    let mut current = arrival.clone();
    for (y, expected) in [(32, true), (33, true), (34, false)] {
        current.player = Some((50, y));
        assert_eq!(
            retry_position_matches(&arrival, &current, origin, target),
            expected
        );
    }
}

#[test]
fn first_and_subsequent_delays_stay_in_range() {
    let _guard = crate::humanizer::TEST_LOCK.lock();
    for _ in 0..256 {
        assert!((500..=1000).contains(&arrow_interval()));
    }
}
