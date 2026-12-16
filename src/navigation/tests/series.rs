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
    FollowFailed,
    FollowLostFocus,
    FollowStopped,
    AlreadyRunning,
    Climb,
    NoJump,
    NoCollect,
    NoPrompt,
    Unstable,
    CancelKey,
    Rebind,
    ChangedTask,
    MissingTask,
    Preview,
    Incomplete,
    Retry,
    UnevenRetry,
    Exhausted,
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
    events: Vec<(u16, bool)>,
}
impl Prompt {
    pub fn second_round(&self) -> bool {
        self.between_frames >= 4
    }

    pub fn advance_round(&mut self, events: usize, x: &mut i32) {
        if (matches!(
            self.case,
            Case::FollowFailed | Case::FollowLostFocus | Case::FollowStopped
        ) && self.events.len() == 10)
            || (self.case == Case::LostOnRetry && self.events.len() == 2)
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
        let offset = if matches!(self.case, Case::Retry | Case::UnevenRetry | Case::Exhausted) {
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
        if self.case != Case::Preview {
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
            Case::NoPrompt => return Ok(prompt(&[])),
            Case::UnevenRetry if self.events.len() == 2 => {
                let mut page = RgbaImage::from_pixel(600, 150, image::Rgba([23, 44, 74, 255]));
                for (x, key) in [20, 210, 265, 455].into_iter().zip(SEQUENCE) {
                    let icon =
                        image::imageops::crop_imm(&prompt(&[key]), 20, 15, 44, 50).to_image();
                    image::imageops::replace(&mut page, &icon, x, 15);
                }
                return Ok(page);
            }
            Case::Retry if self.events.len() == 2 => return Ok(prompt(&SEQUENCE[..2])),
            Case::Exhausted | Case::LostOnRetry => return Ok(prompt(&SEQUENCE[..3])),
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
pub(super) fn exercise() {
    let _lock = workflow::scheduler::TEST_LOCK.lock();
    for case in [
        Case::Normal,
        Case::FollowFailed,
        Case::FollowLostFocus,
        Case::FollowStopped,
        Case::AlreadyRunning,
        Case::Climb,
        Case::NoJump,
        Case::NoCollect,
        Case::NoPrompt,
        Case::Unstable,
        Case::CancelKey,
        Case::Rebind,
        Case::ChangedTask,
        Case::MissingTask,
        Case::Preview,
        Case::Incomplete,
        Case::Retry,
        Case::UnevenRetry,
        Case::Exhausted,
        Case::LostOnRetry,
        Case::GlobalStop,
        Case::LongDelay,
        Case::LostAtArrival,
    ] {
        let win = HiddenWindow::create(Default::default());
        let binding = Arc::new(WindowBinding::for_hidden_window(win.0, win.0));
        let gate = Arc::new(OutputGate::default());
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let mut task = Task {
            repeat_count: 1,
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
        if case == Case::FollowFailed {
            // The hidden receiver has no visible image. The preceding K
            // should run once, the final B should never be sent.
            task.steps.push(Step::new(Action::Find {
                templates: vec![workflow::Picture::from_image(
                    "missing".into(),
                    &prompt(&SEQUENCE),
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
            Case::Normal | Case::FollowFailed | Case::FollowLostFocus | Case::FollowStopped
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
        if case == Case::FollowFailed {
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
                arrow_timeout: if case == Case::Normal { 1600 } else { 650 },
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
                    let until = Instant::now() + Duration::from_secs(1);
                    while !running.load(Ordering::Acquire) {
                        if Instant::now() > until {
                            cancel.store(true, Ordering::Release);
                            panic!("schedule must start before the follow-up finishes");
                        }
                        thread::sleep(Duration::from_millis(5));
                    }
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
        let result = if case == Case::Preview {
            worker.scan_prompt(false).map(|s| s.text())
        } else if matches!(
            case,
            Case::FollowFailed | Case::FollowLostFocus | Case::FollowStopped | Case::LostOnRetry
        ) {
            let stopped = worker.monitor();
            assert!(stopped.is_err());
            let expected = match case {
                Case::FollowFailed => "后续任务失败",
                Case::FollowStopped => "后续任务已取消",
                _ => "本轮采集不重复执行",
            };
            assert!(
                worker.state.lock().message.contains(expected),
                "{stopped:?}"
            );
            SIM.with_borrow(|s| assert_eq!(s.collection.as_ref().unwrap().between_frames, 3));
            if case == Case::LostOnRetry {
                assert!(worker.state.lock().message.contains("取消重试"));
                stopped
            } else {
                Ok("listening after failed follow".into())
            }
        } else if case == Case::Normal {
            let stopped = worker.monitor();
            assert!(worker.escape.is_none(), "Esc must disarm between goals");
            assert!(worker.cancel.load(Ordering::Acquire), "{stopped:?}");
            assert!(stopped.is_err());
            SIM.with_borrow(|s| {
                assert!(!s.busy_once);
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
            Case::Normal | Case::FollowFailed | Case::FollowLostFocus | Case::FollowStopped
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
        engine.join();
        assert!(!gate.automatic_paused() && gate.continuation.lock().is_none());
        assert!(!keys::unreleased());
        let success = matches!(
            case,
            Case::Normal
                | Case::FollowFailed
                | Case::FollowLostFocus
                | Case::FollowStopped
                | Case::AlreadyRunning
                | Case::Climb
                | Case::Retry
                | Case::UnevenRetry
        );
        println!(
            "case={case:?} result={result:?} sent={} frames={}",
            worker.state.lock().sent,
            worker.frames
        );
        assert_eq!(
            result.is_ok(),
            success || matches!(case, Case::NoCollect | Case::Preview),
            "{result:?} {case:?}"
        );
        SIM.with_borrow(|s| {
            assert!(s.held.is_empty());
            let p = s.collection.as_ref().unwrap();
            if matches!(
                case,
                Case::MissingTask
                    | Case::NoCollect
                    | Case::NoJump
                    | Case::Preview
                    | Case::LostAtArrival
            ) {
                if case == Case::LostAtArrival {
                    assert_eq!(s.frames, 6);
                }
                assert!(s.events.is_empty());
                if case != Case::Preview {
                    assert_eq!(p.scans, 0);
                }
            } else if success || matches!(case, Case::ChangedTask | Case::LongDelay) {
                assert_eq!(
                    p.events.len(),
                    if matches!(case, Case::Retry | Case::UnevenRetry) {
                        12
                    } else {
                        10
                    }
                );
                assert_eq!(worker.state.lock().sent, 4);
                if matches!(case, Case::Retry | Case::UnevenRetry) {
                    assert!(p.scans >= 4);
                } else {
                    assert_eq!(p.scans, if case == Case::Normal { 5 } else { 2 });
                }
                if case == Case::Climb {
                    assert_eq!(
                        s.events[..4],
                        [(32, false), (keys::UP, false), (32, true), (keys::UP, true)]
                    );
                }
            } else if case == Case::CancelKey {
                assert_eq!(p.events.len(), 6);
                assert_eq!(worker.state.lock().sent, 1);
            } else {
                assert_eq!(p.events.len(), if case == Case::Exhausted { 4 } else { 2 });
                assert_eq!(worker.state.lock().sent, 0);
            }
        });
        if case == Case::AlreadyRunning {
            assert!(result.unwrap().contains("未重复启动"));
            assert!(workflow::scheduler::RUNTIME.read()[&id].active);
        } else if matches!(case, Case::FollowLostFocus | Case::FollowStopped) {
            let views = workflow::scheduler::RUNTIME.read();
            assert_eq!(views[&id].finished_rounds(), 0);
            assert!(!views[&id].active);
        } else if success {
            let mut first = win.key_message().unwrap();
            while case == Case::FollowFailed && first.wParam.0 == 65 {
                first = win.key_message().unwrap();
            }
            assert_eq!(first.wParam.0, 75);
            assert_eq!(win.key_message().unwrap().wParam.0, 75);
            let views = workflow::scheduler::RUNTIME.read();
            assert_eq!(views[&id].runs, u64::from(case != Case::FollowFailed));
            assert_eq!(views[&id].skipped, u64::from(case == Case::FollowFailed));
            assert_eq!(views[&id].total_runs, Some(1));
            assert!(!views[&id].active);
        }
        if matches!(
            case,
            Case::Normal | Case::FollowFailed | Case::FollowLostFocus | Case::FollowStopped
        ) {
            let mut keys = Vec::new();
            while let Some(m) = win.key_message() {
                keys.push(m.wParam.0);
            }
            assert_eq!(keys.first(), Some(&65));
            assert_eq!(keys.last(), Some(&65));
            assert_eq!(
                keys.into_iter().filter(|&k| k != 65).collect::<Vec<_>>(),
                if case == Case::Normal {
                    vec![75, 75]
                } else {
                    vec![]
                }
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
