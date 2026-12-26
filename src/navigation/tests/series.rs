//! End-to-end: generated pixels -> controller -> in-memory event recorder ->
//! real command router & workflow scheduler -> an invisible test-only HWND.
use super::*;
use crate::{
    engine::AutomationEngine,
    input::tests::HiddenWindow,
    workflow::{self, Action, Step, Task},
};
use arrows::tests::prompt;
use std::sync::mpsc;
const SEQUENCE: [u16; 4] = [keys::LEFT, keys::UP, keys::UP, keys::DOWN];

#[derive(Clone, Copy, Debug, PartialEq)]
enum Case {
    Normal,
    Rotating,
    ManualDuringRotation,
    ReturnedRotating,
    RotatingPreview,
    SecondRowBeforeSend,
    FollowMiss,
    CaptureFailed,
    FollowLostFocus,
    FollowStopped,
    AlreadyRunning,
    Climb,
    NoJump,
    NoCollect,
    NoPrompt,
    Unstable,
    InterruptedCollect,
    CancelKey,
    Rebind,
    EditedWhileWaiting,
    ChangedTask,
    MissingTask,
    Preview,
    Incomplete,
    Retry,
    SingleFrameRetry,
    PromptReturned,
    ManualAnswer,
    ManualDuringSequence,
    UnevenRetry,
    EmptyRetry,
    Exhausted,
    Revisit,
    ManualAfterTimeout,
    LostOnRetry,
    GlobalStop,
    LongDelay,
    LostAtArrival,
}
pub(super) struct Prompt {
    between_frames: usize,
    pub started: bool,
    pub collect: u16,
    pub gate: Arc<OutputGate>,
    running: Arc<AtomicBool>,
    case: Case,
    cancel: Arc<AtomicBool>,
    binding: Arc<WindowBinding>,
    tasks: Tasks,
    scans: usize,
    animated_frames: usize,
    events: Vec<(u16, bool)>,
}
impl Case {
    fn retries(self) -> bool {
        matches!(
            self,
            Self::Retry | Self::EmptyRetry | Self::UnevenRetry | Self::SingleFrameRetry
        )
    }
}
impl Prompt {
    pub fn second_round(&self) -> bool {
        self.case == Case::Normal && self.between_frames >= 4
    }

    pub fn advance_round(&mut self, events: usize, x: &mut i32) {
        if matches!(self.case, Case::Revisit | Case::ManualAfterTimeout) && !self.gate.navigating()
        {
            if events == 4 {
                self.between_frames += 1;
                if self.between_frames == 3 {
                    *x = 102;
                    if self.case == Case::ManualAfterTimeout {
                        crate::release_recovery::passed_input(self.collect, true);
                        crate::release_recovery::passed_input(self.collect, false);
                        return;
                    }
                    self.events.clear();
                    self.started = false;
                    self.scans = 0;
                }
            }
            if events == 16 || self.between_frames > 15 {
                self.cancel.store(true, Ordering::Release);
            }
            return;
        }
        if matches!(self.case, Case::PromptReturned | Case::ReturnedRotating)
            && self.events.len() == 2
        {
            self.between_frames += 1;
        }
        if self.case == Case::EditedWhileWaiting && events == 0 && self.between_frames == 0 {
            self.tasks.book.write().tasks[0].name.push('!');
            self.between_frames = 1;
        }
        if (matches!(
            self.case,
            Case::FollowMiss | Case::CaptureFailed | Case::FollowLostFocus | Case::FollowStopped
        ) && self.events.len() == 10)
            || (matches!(self.case, Case::LostOnRetry | Case::InterruptedCollect)
                && self.events.len() == 2)
        {
            self.between_frames += 1;
            if self.between_frames >= 3 {
                self.cancel.store(true, Ordering::Release);
            }
            return;
        }
        if self.case != Case::Normal || self.events.len() != 10 {
            return;
        }
        if events == 22 {
            self.cancel.store(true, Ordering::Release);
            return;
        }
        // Leave the old marker visible for three polls before a new encounter.
        self.between_frames += 1;
        if self.second_round() {
            *x = 130;
            self.events.clear();
            self.scans = 0;
            self.started = false;
        }
    }

    pub fn observe(&mut self, key: u16, up: bool) -> Result<()> {
        assert!(self.gate.collecting() && self.gate.automatic_paused());
        assert!(self.gate.navigating());
        assert!(!self.running.load(Ordering::Acquire));
        self.started = true;
        self.events.push((key, up));
        let offset = if self.case.retries()
            || matches!(self.case, Case::Exhausted | Case::ManualAfterTimeout)
            || (self.case == Case::Revisit && self.between_frames == 0)
        {
            4
        } else {
            2
        };
        if self.events.len() <= offset {
            assert_eq!(key, self.collect);
            if self.events.len() <= 2 {
                assert_eq!(self.scans, 0);
            } else {
                assert!(self.scans >= 2);
            }
        } else {
            assert!(self.scans >= 2);
            assert_eq!(key, SEQUENCE[(self.events.len() - offset - 1) / 2]);
        }
        match self.case {
            Case::ManualDuringSequence if self.events.len() == 4 => {
                crate::release_recovery::passed_input(self.collect, true);
                crate::release_recovery::passed_input(self.collect, false);
            }
            Case::CancelKey if self.events.len() == 5 => self.cancel.store(true, Ordering::Release),
            Case::ChangedTask if self.events.len() == 8 => {
                self.tasks.book.write().tasks[0].name.push('!')
            }
            _ => (),
        }
        Ok(())
    }
    pub fn capture(&mut self) -> Result<RgbaImage> {
        self.scans += 1;
        if !matches!(self.case, Case::Preview | Case::RotatingPreview) {
            assert!(self.events.len() == 2 || self.events.len() == 4);
            for pair in self.events.chunks_exact(2) {
                assert_eq!(pair, [(self.collect, false), (self.collect, true)]);
            }
            assert!(self.gate.automatic_paused() && self.gate.collecting());
        } else {
            assert!(self.events.is_empty());
            assert!(!self.gate.automatic_paused());
        }
        match self.case {
            Case::ReturnedRotating if self.between_frames < 2 => {
                return Ok(prompt(&SEQUENCE[..2]));
            }
            Case::Rotating
            | Case::ManualDuringRotation
            | Case::ReturnedRotating
            | Case::RotatingPreview
            | Case::SecondRowBeforeSend => {
                self.animated_frames += 1;
                if self.case == Case::ManualDuringRotation && self.scans == 9 {
                    crate::release_recovery::passed_input(keys::LEFT, true);
                    crate::release_recovery::passed_input(keys::LEFT, false);
                }
                // First and last slots reverse six samples apart. The first
                // is no longer pointing left when the last one is resolved.
                let tick = self.animated_frames as i32 - 1;
                let mut page = RgbaImage::from_pixel(470, 370, image::Rgba([23, 44, 74, 255]));
                let row = arrows::tests::staggered(SEQUENCE, 0b1001, tick, 1.);
                image::imageops::replace(&mut page, &row, 50, 145);
                if self.case == Case::SecondRowBeforeSend && tick >= 13 {
                    image::imageops::replace(&mut page, &row, 50, 5);
                }
                return Ok(page);
            }
            Case::NoPrompt => return Ok(prompt(&[])),
            Case::EmptyRetry if self.events.len() == 2 => {
                // Visible background features, no valid arrow before the second press.
                let mut page = prompt(&[]);
                for y in 0i32..41 {
                    for x in 0i32..41 {
                        if (x - 20).abs() + (y - 20).abs() <= 20 {
                            page[(50 + x as u32, 40 + y as u32)] = image::Rgba([220, 110, 20, 255]);
                        }
                    }
                }
                return Ok(page);
            }
            Case::UnevenRetry if self.events.len() == 2 => {
                let mut page = RgbaImage::from_pixel(600, 150, image::Rgba([23, 44, 74, 255]));
                for (x, key) in [20, 210, 265, 455].into_iter().zip(SEQUENCE) {
                    let icon =
                        image::imageops::crop_imm(&prompt(&[key]), 20, 15, 44, 50).to_image();
                    image::imageops::replace(&mut page, &icon, x, 15);
                }
                return Ok(page);
            }
            Case::PromptReturned if self.between_frames >= 2 => return Ok(prompt(&SEQUENCE)),
            Case::SingleFrameRetry | Case::ManualAnswer | Case::PromptReturned
                if self.events.len() == 2 =>
            {
                // The first prompt flashed once, then fell back to one candidate.
                // On retry we must use only the new prompt's directions.
                if self.scans == 2 {
                    return Ok(prompt(&[39, 37, 37, 40]));
                }
                if self.case == Case::ManualAnswer && self.scans == 3 {
                    crate::release_recovery::passed_input(keys::RIGHT, true);
                    crate::release_recovery::passed_input(keys::RIGHT, false);
                }
                return Ok(prompt(&[39]));
            }
            Case::Retry if self.events.len() == 2 => return Ok(prompt(&SEQUENCE[..2])),
            Case::Revisit if self.between_frames == 0 => return Ok(prompt(&SEQUENCE[..3])),
            Case::Exhausted | Case::ManualAfterTimeout | Case::LostOnRetry => {
                return Ok(prompt(&SEQUENCE[..3]))
            }
            Case::Incomplete => return Ok(prompt(&SEQUENCE[..3])),
            Case::Unstable if self.scans % 2 == 1 => return Ok(prompt(&[keys::RIGHT; 4])),
            Case::Rebind if self.scans == 2 => self.binding.clear(),
            Case::GlobalStop if self.scans == 2 => self.gate.cancel_navigation(),
            Case::Normal if self.scans == 1 => bail!("temporary capture busy"),
            Case::Normal if self.scans == 2 => return Ok(prompt(&SEQUENCE[..3])),
            Case::Normal if self.scans == 3 => return Ok(prompt(&[keys::DOWN; 4])),
            _ => (),
        }
        Ok(prompt(&SEQUENCE))
    }
}
#[test]
#[ignore = "isolated navigation output lease and hidden scheduler window"]
fn rotating_collection_preview_retry_and_manual_takeover() {
    keys::OBSERVER.with_borrow_mut(|v| *v = Some(observe));
    exercise_cases(&[
        Case::Rotating,
        Case::RotatingPreview,
        Case::ManualDuringRotation,
        Case::ReturnedRotating,
        Case::SecondRowBeforeSend,
    ]);
    crate::logging::flush_navigation();
    keys::OBSERVER.with_borrow_mut(|v| *v = None);
}

pub(super) fn exercise() {
    exercise_cases(&[
        Case::Normal,
        Case::FollowMiss,
        Case::CaptureFailed,
        Case::FollowLostFocus,
        Case::FollowStopped,
        Case::AlreadyRunning,
        Case::Climb,
        Case::NoJump,
        Case::NoCollect,
        Case::NoPrompt,
        Case::Unstable,
        Case::InterruptedCollect,
        Case::CancelKey,
        Case::Rebind,
        Case::EditedWhileWaiting,
        Case::ChangedTask,
        Case::MissingTask,
        Case::Preview,
        Case::Incomplete,
        Case::Retry,
        Case::SingleFrameRetry,
        Case::PromptReturned,
        Case::ManualAnswer,
        Case::ManualDuringSequence,
        Case::UnevenRetry,
        Case::EmptyRetry,
        Case::Exhausted,
        Case::Revisit,
        Case::ManualAfterTimeout,
        Case::LostOnRetry,
        Case::GlobalStop,
        Case::LongDelay,
        Case::LostAtArrival,
    ]);
}

fn exercise_cases(cases: &[Case]) {
    let _lock = workflow::scheduler::TEST_LOCK.lock();
    for &case in cases {
        let win = HiddenWindow::create(Default::default());
        // Hidden windows have no message pump during navigation. Make an
        // actual miss and an unavailable frame deterministic on all systems.
        let mut binding = WindowBinding::for_hidden_window(win.0, win.0);
        binding.test_capture = match case {
            Case::FollowMiss => Some(|| {
                Ok(RgbaImage::from_pixel(
                    40,
                    40,
                    image::Rgba([60, 60, 60, 255]),
                ))
            }),
            Case::CaptureFailed => Some(|| anyhow::bail!("capture unavailable")),
            _ => None,
        };
        let binding = Arc::new(binding);
        let gate = Arc::new(OutputGate::default());
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let mut task = Task {
            repeat_count: if case == Case::EditedWhileWaiting {
                2
            } else {
                1
            },
            interval_ms: 900,
            start_delay_ms: if matches!(
                case,
                Case::LongDelay | Case::FollowLostFocus | Case::FollowStopped
            ) {
                2500
            } else {
                25
            },
            steps: vec![Step {
                enabled: true,
                delay_ms: 0,
                action: Action::Keys {
                    value: "K".into(),
                    text: false,
                    interval_ms: 0,
                },
            }],
            ..Default::default()
        };
        if matches!(case, Case::FollowMiss | Case::CaptureFailed) {
            // In both cases the preceding K
            // should run once, the final B should never be sent.
            task.steps.push(Step::new(Action::Find {
                templates: vec![workflow::Picture::from_image(
                    "missing".into(),
                    &RgbaImage::from_fn(12, 12, |x, y| {
                        image::Rgba([(x * 20) as u8, (y * 19) as u8, 110, 255])
                    }),
                )
                .unwrap()],
                threshold: 999,
                timeout_ms: 150,
                poll_ms: 100,
                region: None,
            }));
            task.steps.push(Step::new(Action::Keys {
                value: "B".into(),
                text: false,
                interval_ms: 0,
            }));
        }
        let id = task.id;
        let tasks = Tasks {
            book: Default::default(),
            commands: tx.clone(),
        };
        if case != Case::MissingTask {
            tasks.book.write().tasks.push(task);
        }
        if case == Case::AlreadyRunning {
            workflow::scheduler::RUNTIME.write().insert(
                id,
                workflow::scheduler::TaskStatus {
                    active: true,
                    ..Default::default()
                },
            );
        }
        let running = Arc::new(AtomicBool::new(false));
        let mut config = crate::config::Config::default();
        if matches!(
            case,
            Case::Normal
                | Case::SingleFrameRetry
                | Case::EditedWhileWaiting
                | Case::FollowMiss
                | Case::CaptureFailed
                | Case::FollowLostFocus
                | Case::FollowStopped
        ) {
            config.keys[0] = crate::config::KeyConfig {
                enabled: true,
                key_name: "A".into(),
                vk_code: 65,
                base_delay: 100,
                ..Default::default()
            };
        }
        let mut engine = AutomationEngine::spawn(
            rx,
            tx.clone(),
            tasks.book.clone(),
            Arc::new(parking_lot::RwLock::new(config)),
            running.clone(),
            Arc::new(parking_lot::RwLock::new(vec![
                false;
                crate::config::KEY_SLOT_COUNT
            ])),
            binding.clone(),
            Default::default(),
            Default::default(),
            Default::default(),
            gate.clone(),
        )
        .unwrap();
        if matches!(case, Case::FollowMiss | Case::CaptureFailed) {
            // Real order from run 256: A was active before both points appeared.
            tx.send(crate::AppCommand::Start).unwrap();
            let deadline = Instant::now() + Duration::from_secs(3);
            while win.key_message().is_none() {
                assert!(
                    Instant::now() < deadline,
                    "initial automatic key never arrived"
                );
                thread::sleep(Duration::from_millis(5));
            }
            assert!(running.load(Ordering::Acquire));
        }
        let collect = if case == Case::Climb { 86 } else { 90 };
        let start_below = matches!(case, Case::Climb | Case::NoJump);
        let jump = if case == Case::NoJump { None } else { Some(32) };
        SIM.with_borrow_mut(|s| {
            *s = Sim {
                x: if start_below {
                    116
                } else if case == Case::Normal {
                    102
                } else {
                    88
                },
                on_top: !start_below,
                busy_once: case == Case::Normal,
                interrupt_once: match case {
                    Case::Normal => Some(keys::LEFT),
                    Case::InterruptedCollect => Some(collect),
                    _ => None,
                },
                // Wait, detect, confirm, re-read with output lease, then lose
                // the goal only on the final arrival review.
                hide_goal_on_frame: match case {
                    Case::LostAtArrival => Some(6),
                    Case::LostOnRetry => Some(7),
                    _ => None,
                },
                jump,
                collection: Some(Prompt {
                    between_frames: 0,
                    started: false,
                    collect,
                    case,
                    gate: gate.clone(),
                    running: running.clone(),
                    cancel: cancel.clone(),
                    binding: binding.clone(),
                    tasks: tasks.clone(),
                    scans: 0,
                    animated_frames: 0,
                    events: vec![],
                }),
                ..Default::default()
            };
        });
        let mut worker = Worker {
            run_id: keys::owner(),
            frames: 0,
            options: Options {
                idle: 100,
                moving: 25,
                tap: 20,
                jump,
                collect: (case != Case::NoCollect).then_some(collect),
                arrow_timeout: if matches!(
                    case,
                    Case::Normal
                        | Case::Rotating
                        | Case::ReturnedRotating
                        | Case::RotatingPreview
                        | Case::SecondRowBeforeSend
                        | Case::PromptReturned
                ) {
                    1600
                } else {
                    650
                },
                collect_retries: if case == Case::Incomplete { 0 } else { 1 },
                follow: Some(id),
                ..Default::default()
            },
            gate: gate.clone(),
            snap: binding.snapshot().unwrap(),
            binding: binding.clone(),
            cancel: cancel.clone(),
            epoch: 0,
            escape: None,
            state: Default::default(),
            vision: Default::default(),
            roi: None,
            wide_capture: false,
            last_preview: None,
            target: None,
            tasks,
        };
        let watcher = matches!(
            case,
            Case::LongDelay | Case::FollowLostFocus | Case::FollowStopped
        )
        .then(|| {
            let running = running.clone();
            let output = gate.clone();
            thread::spawn(move || {
                let start = Instant::now();
                while !workflow::scheduler::RUNTIME
                    .read()
                    .get(&id)
                    .is_some_and(|v| v.active)
                {
                    if start.elapsed() > Duration::from_secs(8) {
                        cancel.store(true, Ordering::Release);
                        panic!("task never became active");
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                if case == Case::FollowStopped {
                    tx.send(crate::AppCommand::StopTask(id)).unwrap();
                } else if case == Case::FollowLostFocus {
                    assert!(!running.load(Ordering::Acquire));
                    assert!(output.automatic_paused());
                    binding.set_test_foreground(false);
                    thread::sleep(Duration::from_millis(950));
                    let gated = output.automatic_paused();
                    binding.set_test_foreground(true);
                    assert!(gated, "output resumed while focus was lost");
                } else {
                    cancel.store(true, Ordering::Release);
                }
            })
        });
        let result = if matches!(case, Case::Preview | Case::RotatingPreview) {
            worker.scan_prompt().map(|s| s.text())
        } else if matches!(
            case,
            Case::FollowMiss
                | Case::CaptureFailed
                | Case::FollowLostFocus
                | Case::FollowStopped
                | Case::LostOnRetry
                | Case::InterruptedCollect
        ) {
            let stopped = worker.monitor();
            assert!(stopped.is_err());
            let expected = match case {
                Case::FollowMiss => "后续任务首轮已跳过",
                Case::CaptureFailed => "capture unavailable",
                Case::FollowStopped => "后续任务已取消",
                _ => "本轮采集不重复执行",
            };
            let message = worker.state.lock().message.clone();
            assert!(message.contains(expected), "{case:?} {message} {stopped:?}");
            SIM.with_borrow(|s| assert_eq!(s.collection.as_ref().unwrap().between_frames, 3));
            if case == Case::InterruptedCollect {
                SIM.with_borrow(|s| {
                    assert!(s.interrupt_once.is_none());
                    assert_eq!(s.collection.as_ref().unwrap().scans, 0);
                    assert_eq!(s.events, [(collect, false), (collect, true)]);
                });
                stopped
            } else if case == Case::LostOnRetry {
                assert!(worker.state.lock().message.contains("取消重试"));
                stopped
            } else {
                Ok("listening after failed follow".into())
            }
        } else if case == Case::ManualAfterTimeout {
            let stopped = worker.monitor();
            assert!(stopped.is_err() && worker.cancel.load(Ordering::Acquire));
            assert!(worker.state.lock().message.contains("已取消原目标重试"));
            SIM.with_borrow(|s| assert_eq!(s.events.len(), 4));
            stopped
        } else if case == Case::Revisit {
            let stopped = worker.monitor();
            assert!(stopped.is_err() && worker.cancel.load(Ordering::Acquire));
            SIM.with_borrow(|s| {
                assert_eq!(s.events.len(), 16);
                assert_eq!(
                    s.events[..6],
                    [
                        (90, false),
                        (90, true),
                        (90, false),
                        (90, true),
                        (keys::LEFT, false),
                        (keys::LEFT, true)
                    ]
                );
            });
            Ok("returned to the same visible goal after moving".into())
        } else if case == Case::Normal {
            let stopped = worker.monitor();
            assert!(worker.escape.is_none(), "Esc must disarm between goals");
            assert!(worker.cancel.load(Ordering::Acquire), "{stopped:?}");
            assert!(stopped.is_err());
            SIM.with_borrow(|s| {
                assert!(!s.busy_once && s.interrupt_once.is_none());
                assert_eq!(s.events.len(), 22);
                assert_eq!(s.events[..2], [(keys::LEFT, false), (keys::LEFT, true)]);
            });
            Ok("two rounds".into())
        } else {
            worker.run(false)
        };
        if let Some(w) = watcher {
            w.join().unwrap();
        }
        if matches!(
            case,
            Case::CaptureFailed | Case::FollowLostFocus | Case::FollowStopped
        ) {
            assert!(!running.load(Ordering::Acquire), "{case:?}");
        }
        if matches!(
            case,
            Case::Normal | Case::SingleFrameRetry | Case::EditedWhileWaiting | Case::FollowMiss
        ) {
            let deadline = Instant::now() + Duration::from_secs(2);
            while !running.load(Ordering::Acquire) {
                assert!(
                    Instant::now() < deadline,
                    "automatic keys not started after directions: {result:?}"
                );
                thread::sleep(Duration::from_millis(5));
            }
            thread::sleep(Duration::from_millis(80));
        }
        if case == Case::EditedWhileWaiting {
            // Real receiver, not just the green running indicator. Stop and
            // restart using the same toggle as Left Alt during the countdown.
            assert!(!gate.automatic_paused());
            let wait_running = |expected| {
                let deadline = Instant::now() + Duration::from_secs(2);
                while running.load(Ordering::Acquire) != expected {
                    assert!(Instant::now() < deadline);
                    thread::sleep(Duration::from_millis(5));
                }
            };
            worker
                .tasks
                .commands
                .send(crate::AppCommand::ToggleRunning)
                .unwrap();
            wait_running(false);
            let first: Vec<_> = std::iter::from_fn(|| win.key_message())
                .map(|m| m.wParam.0)
                .collect();
            assert!(first.starts_with(&[75, 75, 65, 65]), "{first:?}");
            assert!(first[2..].iter().all(|&vk| vk == 65));
            worker
                .tasks
                .commands
                .send(crate::AppCommand::ToggleRunning)
                .unwrap();
            wait_running(true);
            let deadline = Instant::now() + Duration::from_secs(4);
            while workflow::scheduler::RUNTIME.read()[&id].active {
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(5));
            }
            thread::sleep(Duration::from_millis(250));
        }
        engine.join();
        assert!(!gate.automatic_paused() && gate.continuation.lock().is_none());
        assert!(!keys::unreleased());
        let success = matches!(
            case,
            Case::Normal
                | Case::Rotating
                | Case::ReturnedRotating
                | Case::FollowMiss
                | Case::CaptureFailed
                | Case::FollowLostFocus
                | Case::FollowStopped
                | Case::AlreadyRunning
                | Case::EditedWhileWaiting
                | Case::MissingTask
                | Case::ChangedTask
                | Case::Climb
                | Case::PromptReturned
                | Case::Revisit
        ) || case.retries();
        println!(
            "case={case:?} result={result:?} sent={} frames={}",
            worker.state.lock().sent,
            worker.frames
        );
        assert_eq!(
            result.is_ok(),
            success
                || matches!(
                    case,
                    Case::NoCollect | Case::Preview | Case::RotatingPreview
                ),
            "{result:?} {case:?}"
        );
        SIM.with_borrow(|s| {
            assert!(s.held.is_empty());
            let p = s.collection.as_ref().unwrap();
            if matches!(
                case,
                Case::NoCollect
                    | Case::NoJump
                    | Case::Preview
                    | Case::RotatingPreview
                    | Case::LostAtArrival
            ) {
                if case == Case::LostAtArrival {
                    assert_eq!(s.frames, 6);
                }
                assert!(s.events.is_empty());
                if case == Case::RotatingPreview {
                    assert_eq!(
                        worker.state.lock().prompts[0].sequence.unwrap().keys(),
                        SEQUENCE
                    );
                    assert_eq!(p.animated_frames, 15);
                } else if case != Case::Preview {
                    assert_eq!(p.scans, 0);
                }
            } else if success || case == Case::LongDelay {
                assert_eq!(p.events.len(), if case.retries() { 12 } else { 10 });
                assert_eq!(worker.state.lock().sent, 4);
                if matches!(case, Case::Rotating | Case::ReturnedRotating) {
                    assert_eq!(p.animated_frames, 15, "14 poses plus full-client recheck");
                    let state = worker.state.lock();
                    assert_eq!(state.prompts[0].sequence.unwrap().keys(), SEQUENCE);
                } else if case.retries() || case == Case::PromptReturned {
                    assert!(p.scans >= 4);
                } else {
                    if case == Case::Normal {
                        // The normal fixture deliberately includes a capture
                        // error and two incomplete rows. Confirmation then
                        // needs stable samples, so scheduler jitter can add
                        // a few reads after the historical minimum of five.
                        assert!((5..=8).contains(&p.scans), "scans={}", p.scans);
                    } else {
                        assert!((2..=8).contains(&p.scans), "scans={}", p.scans);
                    }
                }
                if case == Case::Climb {
                    assert_eq!(
                        s.events[..4],
                        [(32, false), (keys::UP, false), (32, true), (keys::UP, true)]
                    );
                }
            } else if matches!(case, Case::CancelKey | Case::ManualDuringSequence) {
                assert_eq!(p.events.len(), if case == Case::CancelKey { 6 } else { 4 });
                assert_eq!(worker.state.lock().sent, 1);
            } else {
                if case == Case::SecondRowBeforeSend {
                    assert!(p.animated_frames >= 15);
                    assert!(worker.state.lock().prompts[0].sequence.is_none());
                }
                assert_eq!(
                    p.events.len(),
                    if matches!(case, Case::Exhausted | Case::ManualAfterTimeout) {
                        4
                    } else {
                        2
                    }
                );
                assert_eq!(worker.state.lock().sent, 0);
            }
        });
        if matches!(
            case,
            Case::ManualAnswer | Case::ManualDuringSequence | Case::ManualDuringRotation
        ) {
            assert!(result
                .unwrap_err()
                .to_string()
                .contains("外部采集键或方向键输入"));
            assert!(!workflow::scheduler::RUNTIME.read().contains_key(&id));
        } else if matches!(case, Case::ChangedTask | Case::MissingTask) {
            assert!(result.unwrap().contains("跳过后续任务"));
            assert!(!workflow::scheduler::RUNTIME.read().contains_key(&id));
        } else if case == Case::AlreadyRunning {
            assert!(result.unwrap().contains("未重复启动"));
            assert!(workflow::scheduler::RUNTIME.read()[&id].active);
        } else if matches!(case, Case::FollowLostFocus | Case::FollowStopped) {
            let views = workflow::scheduler::RUNTIME.read();
            assert_eq!(views[&id].finished_rounds(), 0);
            assert!(!views[&id].active);
        } else if case == Case::EditedWhileWaiting {
            let events: Vec<_> = std::iter::from_fn(|| win.key_message())
                .map(|m| m.wParam.0)
                .collect();
            let k = events.iter().position(|&vk| vk == 75).unwrap();
            assert!(
                k >= 2 && events[..k].iter().all(|&vk| vk == 65),
                "{events:?}"
            );
            assert_eq!(events[k..k + 2], [75, 75]);
            assert!(
                events.len() >= k + 4 && events[k + 2..].iter().all(|&vk| vk == 65),
                "{events:?}"
            );
            let views = workflow::scheduler::RUNTIME.read();
            assert!(views[&id].name.ends_with('!'));
            assert_eq!((views[&id].runs, views[&id].total_runs), (2, Some(2)));
        } else if success {
            let mut first = win.key_message().unwrap();
            let skipped = matches!(case, Case::FollowMiss | Case::CaptureFailed);
            while skipped && first.wParam.0 == 65 {
                first = win.key_message().unwrap();
            }
            assert_eq!(first.wParam.0, 75);
            assert_eq!(win.key_message().unwrap().wParam.0, 75);
            let views = workflow::scheduler::RUNTIME.read();
            if matches!(case, Case::FollowMiss | Case::SingleFrameRetry) {
                assert_eq!(win.key_message().unwrap().wParam.0, 65);
                while let Some(message) = win.key_message() {
                    assert_eq!(message.wParam.0, 65);
                }
            }
            assert_eq!(views[&id].runs, u64::from(!skipped));
            assert_eq!(views[&id].skipped, u64::from(skipped));
            assert_eq!(views[&id].total_runs, Some(1));
            assert!(!views[&id].active);
        }
        if case == Case::Normal {
            let mut keys = Vec::new();
            while let Some(m) = win.key_message() {
                keys.push(m.wParam.0);
            }
            assert_eq!(keys.first(), Some(&65));
            assert_eq!(keys.last(), Some(&65));
            assert_eq!(
                keys.into_iter().filter(|&k| k != 65).collect::<Vec<_>>(),
                vec![75, 75]
            );
        }
        assert!(
            win.key_message().is_none(),
            "{case:?} unexpected continuation"
        );
        workflow::scheduler::RUNTIME.write().remove(&id);
        SIM.with_borrow_mut(|s| *s = Sim::default());
    }
}

#[test]
fn older_settings_and_cleared_keys() {
    let mut options: Options = serde_json::from_str(r#"{"moving":20,"timeout":1400}"#).unwrap();
    options.clamp();
    assert_eq!(options.jump, Some(keys::JUMP));
    assert!(options.collect.is_none() && options.follow.is_none());
    assert_eq!(options.moving, 25);
    options.jump = None;
    options.collect = Some(90);
    options.follow = Some(6);
    let loaded: Options = serde_json::from_slice(&serde_json::to_vec(&options).unwrap()).unwrap();
    assert_eq!(
        (loaded.jump, loaded.collect, loaded.follow),
        (None, Some(90), Some(6))
    );
    options.jump = Some(keys::UP);
    options.collect = Some(27);
    options.clamp();
    assert!(options.collect.is_none() && options.jump.is_none());
    let mut s = sample();
    assert!(s.plan_with_jump(&[], false, None).is_none());
    std::mem::swap(&mut s.player, &mut s.goal);
    assert!(s.plan_with_jump(&[], false, None).is_some());
}
