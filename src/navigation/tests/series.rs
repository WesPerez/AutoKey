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
    GlobalStop,
    LongDelay,
    LostAtArrival,
}
pub(super) struct Prompt {
    pub started: bool,
    pub collect: u16,
    pub gate: Arc<OutputGate>,
    case: Case,
    cancel: Arc<AtomicBool>,
    binding: Arc<WindowBinding>,
    tasks: Tasks,
    scans: usize,
    events: Vec<(u16, bool)>,
}
impl Prompt {
    pub fn observe(&mut self, key: u16, up: bool) -> Result<()> {
        self.started = true;
        self.events.push((key, up));
        if self.events.len() <= 2 {
            assert_eq!(key, self.collect);
            assert_eq!(self.scans, 0);
        } else {
            assert!(self.scans >= 2);
            assert_eq!(key, SEQUENCE[(self.events.len() - 3) / 2]);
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
            assert_eq!(self.events, [(self.collect, false), (self.collect, true)]);
            assert!(self.gate.automatic_paused());
        } else {
            assert!(self.events.is_empty());
            assert!(!self.gate.automatic_paused());
        }
        match self.case {
            Case::NoPrompt => return Ok(prompt(&[])),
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
        Case::GlobalStop,
        Case::LongDelay,
        Case::LostAtArrival,
    ] {
        let win = HiddenWindow::create(Default::default());
        let binding = Arc::new(WindowBinding::for_hidden_window(win.0, win.0));
        let gate = Arc::new(OutputGate::default());
        let cancel = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let task = Task {
            repeat_count: 0,
            start_delay_ms: if case == Case::LongDelay { 2500 } else { 25 },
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
        let id = task.id;
        let tasks = Tasks {
            book: Default::default(),
            commands: tx.clone(),
        };
        if case != Case::MissingTask {
            tasks.book.write().tasks.push(task);
        }
        let mut engine = AutomationEngine::spawn(
            rx,
            tx.clone(),
            tasks.book.clone(),
            Default::default(),
            Default::default(),
            Default::default(),
            binding.clone(),
            Default::default(),
            Default::default(),
            Default::default(),
            gate.clone(),
        )
        .unwrap();
        let collect = if case == Case::Climb { 86 } else { 90 };
        let start_below = matches!(case, Case::Climb | Case::NoJump);
        let jump = if case == Case::NoJump { None } else { Some(32) };
        SIM.with_borrow_mut(|s| {
            *s = Sim {
                x: if start_below { 116 } else { 88 },
                on_top: !start_below,
                // Wait, detect, confirm, re-read with output lease, then lose
                // the goal only on the final arrival review.
                hide_goal_on_frame: (case == Case::LostAtArrival).then_some(5),
                jump,
                collection: Some(Prompt {
                    started: false,
                    collect,
                    case,
                    gate: gate.clone(),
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
                arrow_gap: 40,
                follow: Some(id),
                ..Default::default()
            },
            gate: gate.clone(),
            snap: binding.snapshot().unwrap(),
            binding: binding.clone(),
            cancel: cancel.clone(),
            epoch: 0,
            escape: crate::hook::escape_epoch(),
            state: Default::default(),
            vision: Default::default(),
            roi: None,
            last_preview: None,
            step_px: None,
            target: None,
            tasks,
        };
        let watcher = (case == Case::LongDelay).then(|| {
            thread::spawn(move || {
                let start = Instant::now();
                while !workflow::scheduler::RUNTIME
                    .read()
                    .get(&id)
                    .is_some_and(|v| v.active)
                {
                    if start.elapsed() > Duration::from_secs(5) {
                        cancel.store(true, Ordering::Release);
                        panic!("task never became active");
                    }
                    thread::sleep(Duration::from_millis(5));
                }
                cancel.store(true, Ordering::Release);
            })
        });
        let result = if case == Case::Preview {
            worker.scan_prompt(false).map(|s| s.text())
        } else {
            worker.run(false)
        };
        if let Some(w) = watcher {
            w.join().unwrap();
        }
        engine.join();
        assert!(!gate.automatic_paused() && gate.continuation.lock().is_none());
        assert!(!keys::unreleased());
        let success = matches!(case, Case::Normal | Case::Climb);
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
                    assert_eq!(s.frames, 5);
                }
                assert!(s.events.is_empty());
                if case != Case::Preview {
                    assert_eq!(p.scans, 0);
                }
            } else if success || matches!(case, Case::ChangedTask | Case::LongDelay) {
                assert_eq!(p.events.len(), 10);
                assert_eq!(worker.state.lock().sent, 4);
                assert_eq!(p.scans, if case == Case::Normal { 5 } else { 2 });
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
                assert_eq!(p.events.len(), 2);
                assert_eq!(worker.state.lock().sent, 0);
            }
        });
        if success {
            for _ in 0..2 {
                assert_eq!(win.key_message().unwrap().wParam.0, 75);
            }
            let views = workflow::scheduler::RUNTIME.read();
            assert_eq!(views[&id].runs, 1);
            assert_eq!(views[&id].total_runs, Some(1));
            assert!(!views[&id].active);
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
    assert!(s.plan_with_jump(&[], false).is_none());
    std::mem::swap(&mut s.player, &mut s.goal);
    assert!(s.plan_with_jump(&[], false).is_some());
}
