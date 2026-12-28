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
            repeat_count: 1,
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
        assert!(
            matches!((view.source, command), (Source::Navigation(run), AppCommand::RunNavigationTask(_, expected)) if run == expected)
        );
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
fn handoff_only_considers_the_first_enabled_keyboard_step() {
    let mut disabled = tap(65);
    disabled.enabled = false;
    let mut workflow = Workflow {
        steps: vec![disabled, wait_step(100), tap(66)],
    };
    assert_eq!(keyboard_handoff(&workflow), None);
    workflow.steps[1].action = Action::Keys {
        value: "A".into(),
        text: true,
        interval_ms: 0,
    };
    assert_eq!(keyboard_handoff(&workflow), None);
    workflow.steps[1].enabled = false;
    assert_eq!(
        keyboard_handoff(&workflow),
        Some(Duration::from_millis(500))
    );
}

#[test]
fn navigation_first_hold_waits_for_transition_and_keeps_the_configured_duration() {
    let _guard = TEST_LOCK.lock();
    let root = HiddenWindow::create(HWND::default());
    let binding = Arc::new(WindowBinding::for_hidden_window(root.0, root.0));
    let gate = Arc::new(OutputGate::default());
    let mut step = tap(65);
    step.action = Action::KeySequence {
        keys: vec![65],
        mode: KeyMode::Hold,
        interval_ms: 10,
        hold_ms: 200,
    };
    let task = Task {
        steps: vec![step],
        ..Default::default()
    };
    let id = task.id;
    let before = Instant::now();
    let (command, reply) =
        crate::navigation::Continuation::enqueue_test(task.clone(), &binding, &gate);
    // The original row stays visible across the deadline and then
    // disappears. Only one press is allowed after the final review.
    gate.continuation.lock().as_mut().unwrap().prompt_checks = [true, true, false].into();
    let (_tx, rx) = mpsc::channel();
    assert!(!run_with_executor(
        command,
        &rx,
        &Arc::new(RwLock::new(TaskBook { tasks: vec![task] })),
        &Default::default(),
        &Default::default(),
        &binding,
        &gate,
        &Default::default(),
        |flow, round, commands, binding, snapshot, output, status, current| {
            assert!(before.elapsed() >= Duration::from_millis(600));
            assert!(round.follow.as_ref().unwrap().prompt_checks.is_empty());
            let start = Instant::now();
            let result = execute_slice(
                flow,
                round,
                commands,
                binding,
                snapshot,
                output,
                status,
                current,
                |_, _| unreachable!(),
            );
            assert!(start.elapsed() >= Duration::from_millis(200));
            result
        }
    ));
    reply.try_recv().unwrap().unwrap();
    assert_keys(&root, b"A");
    RUNTIME.write().remove(&id);
}

#[test]
fn navigation_f5_click_v_and_second_choice_reach_the_bound_receiver_in_order() {
    for mode in [KeyMode::Tap, KeyMode::Hold] {
        verify_follow_keyboard_order(mode);
    }
}

fn verify_follow_keyboard_order(mode: KeyMode) {
    use windows::Win32::UI::WindowsAndMessaging::*;
    let _guard = TEST_LOCK.lock();
    let _dpi = platform::Dpi::enter();
    let root = HiddenWindow::create(HWND::default());
    let binding = Arc::new(WindowBinding::for_hidden_window(root.0, root.0));
    let gate = Arc::new(OutputGate::default());
    let size = platform::client_size(binding.snapshot().unwrap().target()).unwrap();
    let key = |vk| {
        Step::new(Action::KeySequence {
            keys: vec![vk],
            mode,
            interval_ms: 10,
            hold_ms: 500,
        })
    };
    let click = |templates, threshold| {
        Step::new(Action::ImageClick {
            templates,
            threshold,
            timeout_ms: 2000,
            poll_ms: 150,
            region: None,
            click: ClickOptions::background_test(),
            continue_on_miss: true,
        })
    };
    let a = target();
    let b = image::imageops::rotate180(&a);
    let first = Picture::from_image("first".into(), &a).unwrap();
    let other = Picture::from_image("other".into(), &b).unwrap();
    let task = Task {
        repeat_count: 2,
        interval_ms: 100,
        steps: vec![
            key(0x74),
            click(vec![first.clone(), other.clone()], 800),
            key(0x56),
            click(vec![first, other], 600),
        ],
        ..Default::default()
    };
    let id = task.id;
    let started = Instant::now();
    let (command, reply) =
        crate::navigation::Continuation::enqueue_test(task.clone(), &binding, &gate);
    let (_tx, rx) = mpsc::channel();
    let mut rounds = 0;
    let messages = || {
        let mut msg = MSG::default();
        let mut events = Vec::new();
        let mut down = None;
        while unsafe {
            PeekMessageW(&mut msg, root.0, WM_KEYFIRST, WM_MOUSELAST, PM_REMOVE).as_bool()
        } {
            match msg.message {
                WM_KEYDOWN => {
                    assert!(down.replace(msg.time).is_none());
                    events.push((msg.message, msg.wParam.0));
                }
                WM_KEYUP => {
                    // MSG.time has the resolution of the Windows tick.
                    let elapsed = msg.time.wrapping_sub(down.take().unwrap());
                    let minimum = if mode == KeyMode::Hold { 500 } else { 30 };
                    assert!(elapsed + 16 >= minimum, "short press: {elapsed} ms");
                    println!("{mode:?} vk={} received_ms={elapsed}", msg.wParam.0);
                    events.push((msg.message, msg.wParam.0));
                }
                WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP => {
                    events.push((msg.message, msg.lParam.0 as usize))
                }
                _ => {}
            }
        }
        assert!(down.is_none());
        events
    };
    let mouse =
        |x| [WM_MOUSEMOVE, WM_LBUTTONDOWN, WM_LBUTTONUP].map(|msg| (msg, (16usize << 16) | x));
    platform::accessibility::with_busy_provider(|| {
        assert!(!run_with_executor(
            command,
            &rx,
            &Arc::new(RwLock::new(TaskBook { tasks: vec![task] })),
            &Default::default(),
            &Default::default(),
            &binding,
            &gate,
            &Default::default(),
            |workflow, round, commands, binding, snapshot, gate, status, current| {
                assert!(started.elapsed() >= Duration::from_millis(500));
                rounds += 1;
                if rounds == 2 {
                    // The first round already released navigation and clicked B.
                    reply.try_recv().unwrap().unwrap();
                    assert_eq!(messages(), mouse(29));
                }
                let mut captures = 0;
                let mut second_search_reads = 0;
                execute_slice(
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
                        captures += 1;
                        let mut frame =
                            RgbaImage::from_pixel(size.0, size.1, image::Rgba([60, 60, 60, 255]));
                        let view = RUNTIME.read()[&id].clone();
                        match view.step {
                            2 => {
                                if captures == 1 {
                                    let minimum = if mode == KeyMode::Hold { 1000 } else { 500 };
                                    assert!(started.elapsed() >= Duration::from_millis(minimum));
                                    assert_eq!(messages(), [(WM_KEYDOWN, 0x74), (WM_KEYUP, 0x74)]);
                                } else {
                                    assert!(messages().is_empty(), "F5 was replayed");
                                }
                                if rounds == 1 {
                                    image::imageops::replace(&mut frame, &a, 5, 10);
                                } else if view.phase == "识图超时 · 原地复查一次" {
                                    // Reproduce a final read crossing the shared deadline.
                                    // Earlier frames were complete misses, so V must follow.
                                    std::thread::sleep(
                                        view.deadline
                                            .unwrap()
                                            .saturating_duration_since(Instant::now())
                                            + Duration::from_millis(10),
                                    );
                                    check()?;
                                    panic!("accepted an overdue capture");
                                }
                            }
                            4 => {
                                second_search_reads += 1;
                                if second_search_reads == 1 {
                                    let mut expected = if rounds == 1 {
                                        mouse(11).to_vec()
                                    } else {
                                        assert!(captures >= 3);
                                        vec![]
                                    };
                                    expected.extend([(WM_KEYDOWN, 0x56), (WM_KEYUP, 0x56)]);
                                    assert_eq!(messages(), expected);
                                    if rounds == 2 {
                                        // Force a read-only retry after the V pair was consumed.
                                        anyhow::bail!("transient capture failure");
                                    }
                                } else {
                                    assert!(messages().is_empty(), "prior input was replayed");
                                }
                                image::imageops::replace(&mut frame, &b, 23, 10);
                            }
                            _ => panic!("unexpected capture at step {}", view.step),
                        }
                        Ok(frame)
                    },
                )
            }
        ));
    });
    assert_eq!(rounds, 2);
    assert_eq!(messages(), mouse(29));
    let view = RUNTIME.write().remove(&id).unwrap();
    assert_eq!((view.runs, view.skipped), (2, 0));
}

#[test]
fn two_alternatives_click_once_or_follow_the_saved_miss_policy() {
    use windows::Win32::UI::WindowsAndMessaging::*;
    let _guard = TEST_LOCK.lock();
    let _dpi = platform::Dpi::enter();
    let root = HiddenWindow::create(HWND::default());
    let binding = Arc::new(WindowBinding::for_hidden_window(root.0, root.0));
    let size = platform::client_size(binding.snapshot().unwrap().target()).unwrap();
    let (_tx, rx) = mpsc::channel();
    let a = target();
    let b = image::imageops::rotate180(&a);
    let task = Task {
        steps: vec![
            Step::new(Action::ImageClick {
                templates: vec![
                    Picture::from_image("A".into(), &a).unwrap(),
                    Picture::from_image("B".into(), &b).unwrap(),
                ],
                threshold: 980,
                timeout_ms: 0,
                poll_ms: 150,
                region: None,
                click: ClickOptions::background_test(),
                continue_on_miss: true,
            }),
            tap(66),
        ],
        ..Default::default()
    };
    let saved = serde_json::to_vec(&TaskBook { tasks: vec![task] }).unwrap();
    let book: TaskBook = serde_json::from_slice(&saved).unwrap();
    let mut workflow = book.tasks[0].workflow();
    let Action::ImageClick {
        click,
        continue_on_miss,
        templates,
        ..
    } = &mut workflow.steps[0].action
    else {
        panic!()
    };
    assert!(*continue_on_miss && templates.len() == 2);
    // The production click route is never used against the desktop in tests.
    *click = ClickOptions::background_test();
    for (show_a, show_b, proceed, expected_x) in [
        (true, false, true, Some(11)),
        (false, true, true, Some(29)),
        (true, true, true, Some(11)),
        (false, false, true, None),
        (true, true, false, Some(11)),
        (false, false, false, None),
    ] {
        if let Action::ImageClick {
            continue_on_miss, ..
        } = &mut workflow.steps[0].action
        {
            *continue_on_miss = proceed;
        }
        let mut frame = RgbaImage::from_pixel(size.0, size.1, image::Rgba([60, 60, 60, 255]));
        if show_a {
            image::imageops::replace(&mut frame, &a, 5, 10);
        }
        if show_b {
            image::imageops::replace(&mut frame, &b, 23, 10);
        }
        let outcome = platform::accessibility::with_busy_provider(|| {
            execute_with_capture(
                &workflow,
                &rx,
                &binding,
                binding.snapshot().unwrap(),
                &Arc::new(OutputGate::default()),
                &RwLock::new(String::new()),
                0,
                |_, _| Ok(frame.clone()),
            )
        });
        let stopped = expected_x.is_none() && !proceed;
        assert_eq!(outcome.result.is_err(), stopped, "{:?}", outcome.result);
        assert_keys(&root, if stopped { b"" } else { b"B" });
        let mut msg = MSG::default();
        let mut clicks = vec![];
        while unsafe {
            PeekMessageW(&mut msg, root.0, WM_MOUSEFIRST, WM_MOUSELAST, PM_REMOVE).as_bool()
        } {
            if msg.message == WM_LBUTTONDOWN {
                clicks.push(msg.lParam.0);
            }
        }
        assert_eq!(
            clicks,
            expected_x
                .map(|x| (16 << 16) | x)
                .into_iter()
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn follow_review_only_repeats_capture_and_never_replays_keys_or_clicks() {
    use windows::Win32::UI::WindowsAndMessaging::*;
    let _guard = TEST_LOCK.lock();
    for case in [
        "late_hit",
        "timeout_during_capture",
        "optional_timeout",
        "optional_once",
        "capture_error",
        "capture_errors_timed",
        "miss_then_capture_error",
        "miss_then_hidden",
        "timeout_both_captures",
        "miss_then_capture_deadline",
        "optional_miss_then_capture_deadline",
        "optional_miss_then_match_deadline",
        "capture_error_then_hit",
        "blank_click",
        "ambiguous",
        "timeout",
        "cancel",
        "standalone",
        "standalone_optional_deadline",
        "single_frame",
    ] {
        let root = HiddenWindow::create(HWND::default());
        let binding = Arc::new(WindowBinding::for_hidden_window(root.0, root.0));
        let output = Arc::new(OutputGate::default());
        let size = platform::client_size(binding.snapshot().unwrap().target()).unwrap();
        let mut frame = RgbaImage::from_pixel(size.0, size.1, image::Rgba([60, 60, 60, 255]));
        let single = matches!(
            case,
            "single_frame" | "optional_once" | "capture_error" | "ambiguous" | "blank_click"
        );
        let picture = if case == "blank_click" {
            RgbaImage::from_fn(12, 12, |x, y| {
                let v = if (4..8).contains(&x) && (4..8).contains(&y) {
                    25
                } else {
                    60
                };
                image::Rgba([v, v, v, 255])
            })
        } else {
            target()
        };
        let task = Task {
            steps: vec![
                tap(65),
                Step::new(Action::ImageClick {
                    continue_on_miss: matches!(
                        case,
                        "optional_timeout"
                            | "optional_once"
                            | "capture_error"
                            | "capture_errors_timed"
                            | "miss_then_capture_error"
                            | "miss_then_hidden"
                            | "timeout_both_captures"
                            | "optional_miss_then_capture_deadline"
                            | "optional_miss_then_match_deadline"
                            | "standalone_optional_deadline"
                            | "ambiguous"
                            | "cancel"
                            | "late_hit"
                    ),
                    click: ClickOptions::background_test(),
                    templates: vec![Picture::from_image("target".into(), &picture).unwrap()],
                    threshold: if case == "blank_click" { 900 } else { 980 },
                    timeout_ms: if single { 0 } else { 180 },
                    poll_ms: if case == "standalone_optional_deadline" {
                        50
                    } else {
                        250
                    },
                    region: (case == "miss_then_hidden").then_some(Region {
                        x: 0,
                        y: 0,
                        width: 12,
                        height: 12,
                    }),
                }),
                tap(66),
            ],
            ..Default::default()
        };
        let id = task.id;
        let (command, reply) = if case.starts_with("standalone") {
            (AppCommand::RunTaskOnce(id), None)
        } else {
            let (c, r) =
                crate::navigation::Continuation::enqueue_test(task.clone(), &binding, &output);
            (c, Some(r))
        };
        let (_tx, rx) = mpsc::channel();
        let mut captures = 0;
        platform::accessibility::with_busy_provider(|| {
            assert!(!run_with_executor(
                command,
                &rx,
                &Arc::new(RwLock::new(TaskBook { tasks: vec![task] })),
                &Arc::new(RwLock::new(AppPreferences::default())),
                &Arc::new(Mutex::new(())),
                &binding,
                &output,
                &RwLock::new(String::new()),
                |workflow, round, commands, binding, snapshot, gate, status, current| {
                    execute_slice(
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
                            captures += 1;
                            if matches!(case, "capture_error" | "capture_errors_timed")
                                || (case == "capture_error_then_hit" && captures == 1)
                                || (case == "miss_then_capture_error" && captures == 2)
                            {
                                anyhow::bail!("read failed");
                            }
                            if case == "miss_then_hidden" && captures == 2 {
                                image::imageops::replace(&mut frame, &RgbaImage::new(12, 12), 0, 0);
                                return Ok(frame.clone());
                            }
                            if case == "ambiguous" {
                                image::imageops::replace(&mut frame, &target(), 10, 10);
                                image::imageops::replace(&mut frame, &target(), 24, 10);
                            }
                            if (matches!(
                                case,
                                "miss_then_capture_deadline"
                                    | "optional_miss_then_capture_deadline"
                                    | "standalone_optional_deadline"
                            ) && captures == 2)
                                || case == "timeout_both_captures"
                                || (case == "timeout_during_capture" && captures == 1)
                            {
                                std::thread::sleep(Duration::from_millis(200));
                                check()?;
                                panic!("overdue capture must not count as a match");
                            }
                            if captures == 2 {
                                if case == "optional_miss_then_match_deadline" {
                                    // The matcher must reject this late frame even though it
                                    // contains a target. Only the first complete miss counts.
                                    std::thread::sleep(Duration::from_millis(200));
                                }
                                if case == "cancel" {
                                    gate.cancel_navigation();
                                }
                                if !matches!(case, "timeout" | "optional_timeout") {
                                    image::imageops::replace(&mut frame, &target(), 10, 10);
                                }
                            }
                            assert!(captures <= 2);
                            Ok(frame.clone())
                        },
                    )
                }
            ));
        });
        let hit = matches!(
            case,
            "late_hit" | "timeout_during_capture" | "capture_error_then_hit"
        );
        let completed = hit
            || matches!(
                case,
                "optional_once"
                    | "optional_timeout"
                    | "ambiguous"
                    | "optional_miss_then_capture_deadline"
                    | "optional_miss_then_match_deadline"
                    | "standalone_optional_deadline"
            );
        if let Some(rx) = reply {
            let result = rx.recv().unwrap();
            if case == "miss_then_hidden" {
                assert!(format!("{result:?}").contains("被遮挡"), "{result:?}");
            }
            // Only a completed search can establish a miss. The optional
            // click proceeds, while a required click skips the round.
            let released = completed
                || matches!(
                    case,
                    "timeout" | "single_frame" | "blank_click" | "miss_then_capture_deadline"
                );
            assert_eq!(result.is_ok(), released, "{case} {result:?}");
            if matches!(
                case,
                "capture_error" | "capture_errors_timed" | "miss_then_capture_error"
            ) {
                assert!(
                    format!("{result:?}").contains("read failed"),
                    "{case} {result:?}"
                );
            }
        }
        assert_eq!(
            captures,
            if single || case == "standalone" { 1 } else { 2 },
            "{case}"
        );
        assert_keys(&root, if completed { b"AB" } else { b"A" });
        let mut messages = Vec::new();
        let mut msg = MSG::default();
        while unsafe {
            PeekMessageW(&mut msg, root.0, WM_MOUSEFIRST, WM_MOUSELAST, PM_REMOVE).as_bool()
        } {
            messages.push(msg.message);
        }
        if hit {
            assert_eq!(messages, [WM_MOUSEMOVE, WM_LBUTTONDOWN, WM_LBUTTONUP]);
        } else {
            assert!(messages.is_empty(), "{case}");
        }
        let view = RUNTIME.write().remove(&id).unwrap();
        assert_eq!(
            view.skipped,
            u64::from(!completed && case != "cancel"),
            "{case}"
        );
        assert!(!output.automatic_paused());
    }
}

#[test]
fn navigation_hold_then_image_pauses_without_replaying_input_or_losing_rounds() {
    use windows::Win32::UI::WindowsAndMessaging::*;
    let _guard = TEST_LOCK.lock();
    for case in [
        "resume", "settle", "review", "twice", "expired", "cancel", "stop", "rebind",
    ] {
        let expected_pauses = if case == "twice" { 2 } else { 1 };
        let first_miss = usize::from(case == "review");
        let before_capture = usize::from(case == "settle");
        let root = HiddenWindow::create(HWND::default());
        let binding = Arc::new(WindowBinding::for_hidden_window(root.0, root.0));
        let output = Arc::new(OutputGate::default());
        let size = platform::client_size(binding.snapshot().unwrap().target()).unwrap();
        let mut frame = RgbaImage::from_pixel(size.0, size.1, image::Rgba([60, 60, 60, 255]));
        image::imageops::replace(&mut frame, &target(), 10, 10);
        let task = Task {
            repeat_count: 2,
            interval_ms: 100,
            steps: vec![
                Step::new(Action::KeySequence {
                    keys: vec![65],
                    mode: KeyMode::Hold,
                    interval_ms: 10,
                    hold_ms: 200,
                }),
                Step::new(Action::ImageClick {
                    continue_on_miss: false,
                    click: ClickOptions::background_test(),
                    templates: vec![Picture::from_image("target".into(), &target()).unwrap()],
                    threshold: 800,
                    timeout_ms: if case == "review" { 180 } else { 3000 },
                    poll_ms: if case == "review" { 250 } else { 150 },
                    region: None,
                }),
                tap(66),
            ],
            ..Default::default()
        };
        let id = task.id;
        let (command, reply) =
            crate::navigation::Continuation::enqueue_test(task.clone(), &binding, &output);
        let (tx, rx) = mpsc::channel();
        let mut captures = 0;
        let mut slices = 0;
        platform::accessibility::with_busy_provider(|| {
            assert!(!run_with_executor(
                command,
                &rx,
                &Arc::new(RwLock::new(TaskBook { tasks: vec![task] })),
                &Default::default(),
                &Default::default(),
                &binding,
                &output,
                &Default::default(),
                |workflow, round, commands, binding, snapshot, gate, status, current| {
                    slices += 1;
                    assert!(slices <= 2 + 2 * expected_pauses, "{case}");
                    let watcher = (case == "settle" && slices == 1).then(|| {
                        let binding = binding.clone();
                        std::thread::spawn(move || {
                            let until = Instant::now() + Duration::from_secs(3);
                            while RUNTIME.read()[&id].phase != "等待画面刷新" {
                                assert!(Instant::now() < until, "image step never started");
                                std::thread::sleep(Duration::from_millis(2));
                            }
                            binding.set_test_foreground(false);
                        })
                    });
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
                            captures += 1;
                            if captures <= first_miss {
                                return Ok(blank());
                            }
                            if captures <= first_miss + expected_pauses - before_capture {
                                // Even a matching image must be discarded on focus loss.
                                binding.set_test_foreground(false);
                            }
                            Ok(frame.clone())
                        },
                    );
                    if let Some(watcher) = watcher {
                        watcher.join().unwrap();
                    }
                    if slices <= 2 * expected_pauses {
                        assert!(
                            matches!(outcome.result, Ok(Progress::Waiting(_))),
                            "{case} {:?}",
                            outcome.result
                        );
                        assert!(round.awaiting_focus() && !gate.automatic_paused());
                        assert_eq!(captures, first_miss + slices.div_ceil(2) - before_capture);
                        assert!(reply.try_recv().is_err());
                        assert_keys(&root, if slices == 1 { b"A" } else { b"" });
                        if slices % 2 == 0 {
                            match case {
                                "resume" | "settle" | "review" | "twice" => {
                                    binding.set_test_foreground(true)
                                }
                                "expired" => {
                                    round.expire_focus_wait();
                                    binding.set_test_foreground(true);
                                }
                                "cancel" => gate.cancel_navigation(),
                                "stop" => tx.send(AppCommand::StopTask(id)).unwrap(),
                                "rebind" => binding.bind_hidden_for_test(root.0),
                                _ => unreachable!(),
                            }
                        }
                    }
                    outcome
                },
            ));
        });
        let view = RUNTIME.write().remove(&id).unwrap();
        assert!(!view.active && !output.automatic_paused());
        assert_eq!(
            reply.try_recv().unwrap().is_ok(),
            matches!(case, "resume" | "settle" | "review" | "twice")
        );
        let expected: &[u8] = match case {
            "resume" | "settle" | "review" | "twice" => b"BAB",
            "expired" => b"AB",
            _ => b"",
        };
        assert_keys(&root, expected);
        let completed = expected.iter().filter(|&&key| key == b'B').count();
        assert_eq!(
            captures,
            first_miss + expected_pauses - before_capture + completed
        );
        assert_eq!(
            (view.runs, view.skipped),
            (completed as u64, u64::from(case == "expired"))
        );
        let mut events = Vec::new();
        let mut msg = MSG::default();
        while unsafe {
            PeekMessageW(&mut msg, root.0, WM_MOUSEFIRST, WM_MOUSELAST, PM_REMOVE).as_bool()
        } {
            events.push(msg.message);
        }
        assert_eq!(
            events,
            [WM_MOUSEMOVE, WM_LBUTTONDOWN, WM_LBUTTONUP].repeat(completed),
            "{case}"
        );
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

fn persistent_image(interval_ms: u32, repeat_count: u32, navigation: bool) {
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
    let expected = if repeat_count == 0 {
        2
    } else {
        repeat_count as usize
    };
    let mut ended: Option<Instant> = None;
    let status = RwLock::new(String::new());
    let gate = Arc::new(OutputGate::default());
    let (initial, reply) = if navigation {
        let (cmd, result) =
            crate::navigation::Continuation::enqueue_test(task.clone(), &binding, &gate);
        (cmd, Some(result))
    } else {
        (AppCommand::StartTask(id), None)
    };
    assert!(!run_with_executor(
        initial,
        &rx,
        &Arc::new(RwLock::new(TaskBook { tasks: vec![task] })),
        &Arc::new(RwLock::new(AppPreferences::default())),
        &Arc::new(Mutex::new(())),
        &binding,
        &gate,
        &status,
        |workflow, round, commands, binding, snapshot, output, status, current| {
            if let Some(reply) = &reply {
                assert!(round.follow.is_some());
                if captures == 0 {
                    assert!(matches!(reply.try_recv(), Err(mpsc::TryRecvError::Empty)));
                } else if captures == 1 {
                    reply
                        .try_recv()
                        .expect("first round must have replied")
                        .unwrap();
                    assert_eq!(RUNTIME.read()[&id].finished_rounds(), 1);
                } else {
                    assert!(matches!(
                        reply.try_recv(),
                        Err(mpsc::TryRecvError::Disconnected)
                    ));
                }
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
                    captures += 1;
                    assert!(captures <= expected);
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
    if let Some(reply) = reply {
        assert!(matches!(
            reply.try_recv(),
            Err(mpsc::TryRecvError::Disconnected)
        ));
    }
    assert_eq!(
        (captures, v.runs, v.skipped),
        (expected, expected as u64, 0)
    );
    assert_eq!(v.total_runs, (repeat_count != 0).then_some(repeat_count));
    assert_eq!(matches!(v.source, Source::Navigation(_)), navigation);
    assert!(!v.active && v.next_due.is_none());
    if repeat_count == 0 {
        assert!(status.read().contains("已停止"));
    }
    assert_keys(&root, &b"AB".repeat(expected));
}

#[test]
fn same_image_can_trigger_each_round_after_final_action() {
    persistent_image(100, 2, false);
    persistent_image(100, 0, false);
}
#[test]
fn navigation_replies_once_after_first_round_even_for_continuous_tasks() {
    persistent_image(100, 2, true);
    persistent_image(100, 10, true);
    persistent_image(100, 0, true);
}
#[test]
#[ignore = "replay the logged two-minute navigation follow-up"]
fn navigation_two_minute_schedule() {
    persistent_image(120_000, 2, true);
}
#[test]
#[ignore = "real ten-second round interval"]
fn persistent_image_ten_second_cooldown() {
    persistent_image(10_000, 0, false);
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
    let hit = locate(Arc::new(frame.clone()), &matcher, None, || Ok(()))
        .unwrap()
        .unwrap();
    assert!(!hit.ambiguous);
    let region = Some(Region {
        x: 0,
        y: 20,
        width: 60,
        height: 20,
    });
    assert!(locate(Arc::new(frame.clone()), &matcher, region, || Ok(()))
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

#[test]
fn startup_rechecks_first_wait_and_only_runs_saved_enabled_tasks() {
    let _guard = TEST_LOCK.lock();
    let root = HiddenWindow::create(HWND::default());
    let binding = Arc::new(WindowBinding::for_hidden_window(root.0, root.0));
    let make = || Task {
        start_with_app: true,
        steps: vec![wait_step(250), tap(65)],
        ..Default::default()
    };
    let mut tasks: Vec<_> = (0..6).map(|_| make()).collect();
    let ids = tasks[..5].iter().map(|t| t.id).collect();
    tasks[1].enabled = false;
    tasks[2].steps.swap(0, 1);
    tasks[3].steps[0].enabled = false;
    tasks[4].start_with_app = false;
    let id = tasks[0].id;
    let (_tx, rx) = mpsc::channel();
    let mut captures = 0;
    assert!(!run_with_executor(
        Launch::Startup(ids),
        &rx,
        &Arc::new(RwLock::new(TaskBook { tasks })),
        &Arc::new(RwLock::new(AppPreferences::default())),
        &Arc::new(Mutex::new(())),
        &binding,
        &Arc::new(OutputGate::default()),
        &RwLock::new(String::new()),
        |workflow, round, commands, binding, snapshot, output, status, current| {
            assert_eq!(id, current);
            execute_slice(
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
                    if captures == 1 {
                        Ok(blank())
                    } else {
                        Ok(target())
                    }
                },
            )
        }
    ));
    assert_eq!(captures, 2);
    assert_keys(&root, b"A");
    assert_eq!(RUNTIME.write().remove(&id).unwrap().source, Source::Binding);
}

#[test]
fn handoff_does_not_stack_delays_or_wait_on_missing_evidence() {
    let submitted = Instant::now();
    let at = |ms| submitted + Duration::from_millis(ms);
    for delay in [500, 800, 1499] {
        let handoff = Handoff::new(submitted, at(delay)).unwrap();
        let check = handoff.ready - Handoff::POLL;
        assert_eq!(handoff.next(check, None), None);
        assert_eq!(handoff.next(check, Some(false)), None);
        assert_eq!(handoff.next(check, Some(true)), Some(at(delay)));
        assert_eq!(
            handoff.next(at(delay), Some(true)),
            Some(at((delay + 100).min(1500)))
        );
        assert_eq!(handoff.next(at(1500), Some(true)), None);
    }
    assert!(Handoff::new(submitted, at(1500)).is_none());
    assert!(Handoff::new(submitted, at(2000)).is_none());
}
