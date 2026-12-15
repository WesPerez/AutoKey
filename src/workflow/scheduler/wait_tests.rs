//! Real scheduler, detector, and key messages. Only the captured pixels are synthetic.
use super::*;
use crate::input::tests::HiddenWindow;
use std::sync::mpsc;
use windows::Win32::{
    Foundation::HWND,
    UI::WindowsAndMessaging::{WM_KEYDOWN, WM_KEYUP},
};

fn target() -> RgbaImage {
    RgbaImage::from_fn(12, 12, |x, y| {
        image::Rgba([(x * 21) as u8, (y * 19) as u8, (x * y * 13) as u8, 255])
    })
}
fn blank() -> RgbaImage {
    RgbaImage::from_pixel(64, 48, image::Rgba([60, 60, 60, 255]))
}
fn wait_step(poll_ms: u32) -> Step {
    Step::new(Action::WaitImage {
        templates: vec![Picture::for_monitor("trigger".into(), &target()).unwrap()],
        threshold: 950,
        poll_ms,
        region: None,
    })
}
fn tap(key: u16) -> Step {
    Step {
        enabled: true,
        delay_ms: 0,
        action: Action::KeySequence {
            keys: vec![key],
            mode: KeyMode::Tap,
            interval_ms: 0,
            hold_ms: 0,
        },
    }
}
fn assert_keys(root: &HiddenWindow, keys: &[u8]) {
    let events: Vec<_> = std::iter::from_fn(|| root.key_message())
        .map(|m| (m.message, m.wParam.0))
        .collect();
    let expected: Vec<_> = keys
        .iter()
        .flat_map(|&k| [(WM_KEYDOWN, k as usize), (WM_KEYUP, k as usize)])
        .collect();
    assert_eq!(events, expected);
}

#[test]
fn navigation_follow_wait_resumes_once_and_cancellation_discards_parked_output() {
    let _guard = TEST_LOCK.lock();
    for case in ["success", "cancel", "stop_task", "cancel_at_hit"] {
        let root = HiddenWindow::create(HWND::default());
        let binding = Arc::new(WindowBinding::for_hidden_window(root.0, root.0));
        let output = Arc::new(OutputGate::default());
        let task = Task {
            steps: vec![tap(65), wait_step(250), tap(66)],
            repeat_count: 0,
            ..Default::default()
        };
        let id = task.id;
        let (command, result) =
            crate::navigation::Continuation::enqueue_test(task.clone(), &binding, &output);
        let (tx, rx) = mpsc::channel();
        let mut captures = 0;
        let status = RwLock::new(String::new());
        assert!(!run_with_executor(
            command,
            &rx,
            &Arc::new(RwLock::new(TaskBook { tasks: vec![task] })),
            &Arc::new(RwLock::new(AppPreferences::default())),
            &Arc::new(Mutex::new(())),
            &binding,
            &output,
            &status,
            |workflow, round, commands, binding, snapshot, gate, status, current| {
                assert_eq!(current, id);
                assert!(round.follow.is_some());
                assert!(result.try_recv().is_err());
                let outcome = execute_slice(
                    workflow,
                    round,
                    commands,
                    binding,
                    snapshot,
                    gate,
                    status,
                    current,
                    |_, check| {
                        check()?;
                        assert!(!gate.automatic_paused());
                        captures += 1;
                        match captures {
                            1 => Ok(blank()),
                            2 => {
                                if case == "cancel_at_hit" {
                                    gate.cancel_navigation();
                                }
                                Ok(target())
                            }
                            _ => panic!("one-shot task ran twice"),
                        }
                    },
                );
                if captures == 1 {
                    assert!(matches!(outcome.result, Ok(Progress::Waiting(_))));
                    match case {
                        "cancel" => gate.cancel_navigation(),
                        "stop_task" => tx.send(AppCommand::StopTask(id)).unwrap(),
                        _ => {}
                    }
                }
                outcome
            }
        ));
        let success = case == "success";
        assert_eq!(result.try_recv().unwrap().is_ok(), success);
        assert!(matches!(
            result.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
        assert!(!output.automatic_paused() && output.continuation.lock().is_none());
        let view = RUNTIME.write().remove(&id).unwrap();
        assert!(!view.active && view.next_due.is_none());
        assert_eq!(view.total_runs, Some(1));
        assert_eq!(view.finished_rounds(), u64::from(success));
        assert_eq!(
            captures,
            if success || case == "cancel_at_hit" {
                2
            } else {
                1
            }
        );
        assert_keys(&root, if success { b"AB" } else { b"A" });
    }
}

#[test]
fn mid_round_wait_yields_to_siblings_and_resumes_after_identical_misses() {
    let _guard = TEST_LOCK.lock();
    let root = HiddenWindow::create(HWND::default());
    let binding = Arc::new(WindowBinding::for_hidden_window(root.0, root.0));
    let task = Task {
        steps: vec![tap(65), wait_step(250), tap(66)],
        ..Default::default()
    };
    let sibling = Task {
        steps: vec![tap(67)],
        ..Default::default()
    };
    let (id, other) = (task.id, sibling.id);
    let (_tx, rx) = mpsc::channel();
    let mut slices = vec![];
    let mut captures = 0;
    let mut due = None;
    assert!(!run_with_executor(
        AppCommand::StartWorkflow,
        &rx,
        &Arc::new(RwLock::new(TaskBook {
            tasks: vec![task, sibling]
        })),
        &Arc::new(RwLock::new(AppPreferences::default())),
        &Arc::new(Mutex::new(())),
        &binding,
        &Arc::new(OutputGate::default()),
        &RwLock::new(String::new()),
        |workflow, round, commands, binding, snapshot, output, status, current| {
            slices.push(current);
            if current == id {
                if let Some(next) = due {
                    assert!(Instant::now() >= next);
                }
            } else {
                let views = RUNTIME.read();
                let v = &views[&id];
                assert!(v.active && v.next_due.is_none() && v.deadline.is_none());
                assert_eq!(
                    (v.finished_rounds(), v.step, v.phase.as_str()),
                    (0, 2, "等待图片出现")
                );
            }
            let outcome = execute_slice(
                workflow,
                round,
                commands,
                binding,
                snapshot,
                output,
                status,
                current,
                |_, check| {
                    check()?;
                    assert!(!output.automatic_paused());
                    captures += 1;
                    match captures {
                        1 | 2 => Ok(blank()),
                        3 => Ok(target()),
                        _ => panic!("unexpected repeat"),
                    }
                },
            );
            if let Ok(Progress::Waiting(next)) = outcome.result {
                assert_eq!(
                    round.detector_count(),
                    1,
                    "only the active wait detector remains resident"
                );
                assert_eq!(round.cached_bytes(), blank().len());
                due = Some(next);
            }
            assert!(outcome.result.is_ok(), "{:?}", outcome.result);
            outcome
        }
    ));
    assert_eq!(slices, [id, other, id, id]);
    for key in [id, other] {
        let v = RUNTIME.write().remove(&key).unwrap();
        assert_eq!((v.runs, v.skipped), (1, 0));
    }
    assert_keys(&root, b"ACB");
}

fn persistent_image(interval_ms: u32, repeat_count: u32) {
    let _guard = TEST_LOCK.lock();
    let root = HiddenWindow::create(HWND::default());
    let binding = Arc::new(WindowBinding::for_hidden_window(root.0, root.0));
    let mut last = tap(66);
    last.delay_ms = 45;
    let task = Task {
        repeat_count,
        interval_ms,
        steps: vec![wait_step(250), tap(65), last],
        ..Default::default()
    };
    let id = task.id;
    let (tx, rx) = mpsc::channel();
    let mut captures = 0;
    let mut ended: Option<Instant> = None;
    let status = RwLock::new(String::new());
    assert!(!run_with_executor(
        AppCommand::StartTask(id),
        &rx,
        &Arc::new(RwLock::new(TaskBook { tasks: vec![task] })),
        &Arc::new(RwLock::new(AppPreferences::default())),
        &Arc::new(Mutex::new(())),
        &binding,
        &Arc::new(OutputGate::default()),
        &status,
        |workflow, round, commands, binding, snapshot, output, status, current| {
            let outcome = execute_slice(
                workflow,
                round,
                commands,
                binding,
                snapshot,
                output,
                status,
                current,
                |_, check| {
                    check()?;
                    captures += 1;
                    assert!(captures <= 2);
                    if let Some(end) = ended {
                        let elapsed = end.elapsed();
                        eprintln!("end of final action to next capture: {elapsed:?}");
                        assert!(elapsed >= Duration::from_millis(interval_ms.into()));
                    }
                    Ok(target())
                },
            );
            assert!(
                matches!(outcome.result, Ok(Progress::Complete)),
                "{:?}",
                outcome.result
            );
            ended = Some(Instant::now());
            if captures == 2 && repeat_count == 0 {
                tx.send(AppCommand::StopTask(id)).unwrap();
            }
            outcome
        }
    ));
    let v = RUNTIME.write().remove(&id).unwrap();
    assert_eq!((captures, v.runs, v.skipped), (2, 2, 0));
    assert!(!v.active && v.next_due.is_none());
    if repeat_count == 0 {
        assert!(status.read().contains("已停止"));
    }
    assert_keys(&root, b"ABAB");
}

#[test]
fn same_image_can_trigger_each_round_after_final_action() {
    persistent_image(100, 2);
    persistent_image(100, 0);
}
#[test]
#[ignore = "real ten-second round interval"]
fn persistent_image_ten_second_cooldown() {
    persistent_image(10_000, 0);
}

#[test]
fn stop_wakes_long_poll_and_releases_wait_without_counting_round() {
    let _guard = TEST_LOCK.lock();
    let root = HiddenWindow::create(HWND::default());
    let binding = Arc::new(WindowBinding::for_hidden_window(root.0, root.0));
    let task = Task {
        repeat_count: 0,
        steps: vec![wait_step(60_000), tap(65)],
        ..Default::default()
    };
    let id = task.id;
    let (tx, rx) = mpsc::channel();
    let status = RwLock::new(String::new());
    let mut stop = None;
    assert!(!run_with_executor(
        AppCommand::StartTask(id),
        &rx,
        &Arc::new(RwLock::new(TaskBook { tasks: vec![task] })),
        &Arc::new(RwLock::new(AppPreferences::default())),
        &Arc::new(Mutex::new(())),
        &binding,
        &Arc::new(OutputGate::default()),
        &status,
        |workflow, round, commands, binding, snapshot, output, status, current| {
            assert!(stop.is_none());
            let outcome = execute_slice(
                workflow,
                round,
                commands,
                binding,
                snapshot,
                output,
                status,
                current,
                |_, _| Ok(blank()),
            );
            assert!(matches!(outcome.result, Ok(Progress::Waiting(_))));
            stop = Some(Instant::now());
            tx.send(AppCommand::StopTask(id)).unwrap();
            outcome
        }
    ));
    assert!(stop.unwrap().elapsed() < Duration::from_secs(1));
    let v = RUNTIME.write().remove(&id).unwrap();
    assert_eq!(v.finished_rounds(), 0);
    assert!(!v.active && status.read().contains("已停止"));
    assert_keys(&root, b"");
}

#[test]
fn failed_frame_retries_but_stop_or_rebind_beats_a_hit() {
    let _guard = TEST_LOCK.lock();
    for rebind in [false, true] {
        let root = HiddenWindow::create(HWND::default());
        let binding = Arc::new(WindowBinding::for_hidden_window(root.0, root.0));
        let snapshot = binding.snapshot().unwrap();
        let workflow = Workflow {
            steps: vec![tap(65), wait_step(250), tap(66)],
        };
        let (tx, rx) = mpsc::channel();
        let mut round = Round::default();
        let status = RwLock::new(String::new());
        let output = Arc::new(OutputGate::default());
        let before = Instant::now();
        let first = execute_slice(
            &workflow,
            &mut round,
            &rx,
            &binding,
            snapshot.clone(),
            &output,
            &status,
            23,
            |_, _| bail!("临时截图失败"),
        );
        assert!(
            matches!(first.result,Ok(Progress::Waiting(d)) if d>=before+Duration::from_secs(2))
        );
        assert!(status.read().contains("将重试"));
        let next = execute_slice(
            &workflow,
            &mut round,
            &rx,
            &binding,
            snapshot,
            &output,
            &status,
            23,
            |_, _| {
                if rebind {
                    binding.clear()
                } else {
                    tx.send(AppCommand::StopTask(23)).unwrap();
                }
                Ok(target())
            },
        );
        assert!(next.result.is_err());
        assert!(!output.automatic_paused());
        assert_keys(&root, b"A");
    }
}

#[test]
fn wait_settings_round_trip_and_cannot_hold_keys_or_supply_a_click_location() {
    let wait = wait_step(250);
    assert_eq!(wait.delay_ms, 0);
    let book = TaskBook {
        tasks: vec![Task {
            repeat_count: 0,
            interval_ms: 10_000,
            steps: vec![wait.clone(), tap(65)],
            ..Default::default()
        }],
    };
    let restored: TaskBook = serde_json::from_str(&serde_json::to_string(&book).unwrap()).unwrap();
    assert_eq!(restored, book);
    let mut down = tap(65);
    if let Action::KeySequence { mode, .. } = &mut down.action {
        *mode = KeyMode::Down;
    }
    let held = Workflow {
        steps: vec![down, wait.clone()],
    };
    assert!(held
        .validate_run()
        .unwrap_err()
        .to_string()
        .contains("先松开"));
    let click = Step::new(Action::Click {
        matched: true,
        x: 0,
        y: 0,
        right: false,
    });
    assert!(Workflow {
        steps: vec![wait, click]
    }
    .validate_run()
    .is_err());
    for poll in [0, 249, 60_001] {
        assert!(Workflow {
            steps: vec![wait_step(poll)]
        }
        .validate_run()
        .is_err());
    }
}

#[test]
fn presence_allows_duplicate_locations_and_respects_region() {
    let mut frame = blank();
    for x in [1, 36] {
        image::imageops::replace(&mut frame, &target(), x, 3);
    }
    let wait = wait_step(250);
    let spec = wait.action.recognition().unwrap();
    let matcher = spec.prepare(&mut 0, || Ok(())).unwrap();
    let hit = locate(&frame, &matcher, None, || Ok(())).unwrap().unwrap();
    assert!(!hit.ambiguous);
    let region = Some(Region {
        x: 0,
        y: 20,
        width: 60,
        height: 20,
    });
    assert!(locate(&frame, &matcher, region, || Ok(()))
        .unwrap()
        .is_none());
    let unique = vision::Template::new(&target())
        .unwrap()
        .find(&frame, 950, || Ok(()))
        .unwrap()
        .unwrap();
    assert!(unique.ambiguous);
    let preview = verify::Request {
        pictures: spec.pictures.to_vec(),
        mode: spec.mode,
        region: None,
        threshold: spec.threshold,
        poll_ms: 250,
        timeout_ms: 0,
    };
    let mut count = 0;
    let message = preview
        .run(
            || Ok(()),
            |_| {
                count += 1;
                Ok(frame.clone())
            },
        )
        .unwrap();
    assert!(message.contains("图片已出现"), "{message}");
    assert_eq!(count, 1);
}

#[test]
fn consecutive_waits_advance_once_and_preflight_invalid_late_images_before_keys() {
    let _guard = TEST_LOCK.lock();
    let root = HiddenWindow::create(HWND::default());
    let binding = Arc::new(WindowBinding::for_hidden_window(root.0, root.0));
    let (_tx, rx) = mpsc::channel();
    let mut flow = Workflow {
        steps: vec![tap(65), wait_step(250), tap(66), wait_step(250), tap(67)],
    };
    let mut round = Round::default();
    let mut frames = vec![target(), blank(), target()].into_iter();
    let run = |flow: &Workflow, round: &mut Round, frames: &mut std::vec::IntoIter<RgbaImage>| {
        execute_slice(
            flow,
            round,
            &rx,
            &binding,
            binding.snapshot().unwrap(),
            &Arc::new(OutputGate::default()),
            &RwLock::new(String::new()),
            42,
            |_, _| Ok(frames.next().unwrap()),
        )
        .result
    };
    assert!(matches!(
        run(&flow, &mut round, &mut frames),
        Ok(Progress::Waiting(_))
    ));
    assert_eq!(round.detector_count(), 1);
    assert_keys(&root, b"AB");
    assert!(matches!(
        run(&flow, &mut round, &mut frames),
        Ok(Progress::Complete)
    ));
    assert_keys(&root, b"C");
    if let Action::WaitImage { templates, .. } = &mut flow.steps[3].action {
        templates[0].png = Arc::new(vec![1, 2, 3]);
    }
    assert!(run(&flow, &mut Round::default(), &mut frames)
        .unwrap_err()
        .contains("第 4 步"));
    assert_keys(&root, b"");
}
