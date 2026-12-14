//! Isolated process only. Simulate Windows observations at the hook boundary,
//! then read actual queued messages from our own hidden child window.
use super::*;
use crate::config::{AppPreferences, Config, KeyConfig, KEY_SLOT_COUNT};
use crate::input::tests::HiddenWindow;
use crate::{engine, output_gate::OutputGate, resident};
use parking_lot::{Mutex, RwLock};
use std::sync::atomic::AtomicIsize;
use std::time::{Duration, Instant};

static FRONT: AtomicIsize = AtomicIsize::new(0);
static DOWN: [AtomicBool; 256] = [const { AtomicBool::new(false) }; 256];
const S: u16 = 83;

pub(super) fn foreground() -> Option<isize> {
    let hwnd = FRONT.load(Ordering::Acquire);
    (hwnd != 0).then_some(hwnd)
}
pub(super) fn key_state(key: u16) -> Option<bool> {
    foreground()?;
    DOWN.get(usize::from(key))
        .map(|k| k.load(Ordering::Acquire))
}

fn wait_until(mut ready: impl FnMut() -> bool) {
    let limit = Instant::now() + Duration::from_secs(3);
    while !ready() {
        assert!(Instant::now() < limit, "manual input replay timed out");
        thread::sleep(Duration::from_millis(2));
    }
}

fn profile() -> Config {
    let mut config = Config::default();
    for (row, vk_code) in [S, 71, 32, 75, 112, 113, 114, 115, 46, 34, 33, 51, 52, 66]
        .into_iter()
        .enumerate()
    {
        config.keys[row] = KeyConfig {
            vk_code,
            enabled: true,
            rapid_fire: matches!(row, 0 | 2 | 3 | 12),
            base_delay: match row {
                0 => 6000,
                1 => 30000,
                3 => 59555,
                _ => 10000,
            },
            random_range: if row == 0 { 10 } else { 100 },
            ..Default::default()
        };
    }
    config.keys[0].combo_prefix = vec![65, 68, 49];
    config.sanitize();
    config
}

#[test]
#[ignore = "isolated hook and resident globals, hidden windows only"]
fn held_keys_through_handler_and_resident() {
    let root = HiddenWindow::create(HWND::default());
    let child = HiddenWindow::create(root.0);
    FRONT.store(root.0 .0 as isize, Ordering::Release);
    KEYBOARD_AVAILABLE.store(true, Ordering::Release);
    let binding = Arc::new(window::WindowBinding::for_hidden_window(root.0, child.0));
    let config = Arc::new(RwLock::new(profile()));
    let status = Arc::new(RwLock::new(String::new()));
    let gate = Arc::new(OutputGate::default());
    let _recovery = crate::release_recovery::Session::start().unwrap();
    let _resident = resident::Resident::start(
        config.clone(),
        binding.clone(),
        gate.clone(),
        status.clone(),
    )
    .unwrap();
    let (actions, incoming) = mpsc::channel();
    let mut hook = HookState {
        bound_window: binding.clone(),
        actions,
        input: KeyboardState::default(),
        registered_chords: 0,
        right_drag: None,
    };
    let (tx, rx) = mpsc::channel();
    let running = Arc::new(AtomicBool::new(false));
    let _engine = engine::AutomationEngine::spawn(
        rx,
        tx.clone(),
        Arc::new(RwLock::new(Default::default())),
        config.clone(),
        running.clone(),
        Arc::new(RwLock::new(vec![false; KEY_SLOT_COUNT])),
        binding,
        status,
        Arc::new(RwLock::new(AppPreferences::default())),
        Arc::new(Mutex::new(())),
        gate,
    )
    .unwrap();
    let mut time = 0;
    let mut fire = |key: u16, down: bool, injected: bool| {
        time += 10;
        let mut event = KBDLLHOOKSTRUCT {
            vkCode: key.into(),
            time,
            ..Default::default()
        };
        if injected {
            event.flags |= LLKHF_INJECTED;
        }
        if !down {
            event.flags |= LLKHF_UP;
        }
        if (37..=40).contains(&key) {
            event.flags |= LLKHF_EXTENDED;
        }
        let swallowed = hook.handle_keyboard(&event, if down { WM_KEYDOWN } else { WM_KEYUP });
        if !swallowed {
            DOWN[usize::from(key)].store(down, Ordering::Release);
            crate::release_recovery::passed_input(key, down);
        }
        swallowed
    };
    let drain = || {
        std::iter::from_fn(|| child.key_message())
            .filter_map(|msg| {
                let key = msg.wParam.0 as u16;
                [65, 68, 49, S].contains(&key).then_some((
                    key,
                    if msg.message == WM_KEYUP {
                        'U'
                    } else if msg.lParam.0 & (1 << 30) != 0 {
                        'R'
                    } else {
                        'D'
                    },
                ))
            })
            .collect::<Vec<_>>()
    };
    for combo in [true, false] {
        config.write().keys[0].combo_enabled = combo;
        resident::settings_changed();
        wait_until(|| crate::rapid_fire::watch_ready(S, combo));
        assert!(!fire(S, true, true));
        assert!(!fire(S, false, true));
        assert!(!resident::active(0));
        for automatic in [false, true] {
            if automatic {
                tx.send(AppCommand::Start).unwrap();
                wait_until(|| running.load(Ordering::Acquire) && drain().contains(&(S, 'R')));
            }
            assert_eq!(fire(S, true, false), combo);
            let mut first = vec![];
            wait_until(|| {
                first.extend(drain());
                resident::active(0) && first.iter().filter(|e| **e == (S, 'R')).count() >= 3
            });
            if combo {
                let downs = first
                    .iter()
                    .filter(|item| item.1 == 'D')
                    .map(|e| e.0)
                    .collect::<Vec<_>>();
                assert_eq!(downs, [65, 68, 49, S]);
            } else {
                assert!(
                    !first.contains(&(S, 'U')),
                    "automatic release interrupted a passed S press: {first:?}"
                );
            }
            for other in [37, 38, 39, 40, 66, 32, 75, 52] {
                if other == 39 {
                    assert_eq!(fire(S, false, true), combo);
                    assert_eq!(fire(S, true, true), combo);
                }
                assert!(!fire(other, true, false));
                let mut events = vec![];
                wait_until(|| {
                    events.extend(drain());
                    events.iter().filter(|e| **e == (S, 'R')).count() >= 2
                });
                assert!(!fire(other, false, false));
                assert!(
                    events.iter().all(|e| e.1 == 'R'),
                    "interrupted by {other}: {events:?}"
                );
                if combo {
                    for key in [65, 68, 49] {
                        assert!(events.contains(&(key, 'R')));
                    }
                }
            }
            // Freeze the resident between revision notification and refreshing the watch.
            let edit = config.write();
            resident::settings_changed();
            assert!(!fire(37, true, false));
            assert_eq!(fire(S, false, false), combo);
            assert!(!fire(37, false, false));
            drop(edit);
            wait_until(|| !resident::active(0));
            let ups = drain()
                .into_iter()
                .filter(|e| e.1 == 'U')
                .map(|e| e.0)
                .collect::<Vec<_>>();
            if combo {
                assert_eq!(ups, [S, 49, 68, 65]);
            } else {
                assert!(ups.is_empty());
            }
            if automatic {
                tx.send(AppCommand::StopAutomatic).unwrap();
                wait_until(|| !running.load(Ordering::Acquire));
            }
            assert!(drain().is_empty());
            println!("combo={combo} automatic={automatic}: 8 overlaps, paired source change, revision and release passed");
        }
        if combo {
            // An independent injected Down that reached Windows needs its own
            // Up. A swallowed Up would leave the Windows key state stuck.
            wait_until(|| crate::rapid_fire::watch_ready(S, true));
            assert!(fire(S, true, false));
            wait_until(|| resident::active(0));
            assert!(!fire(S, true, true));
            assert!(key_is_down(S));
            assert!(!fire(S, false, true), "passed Down lost its matching Up");
            assert!(!key_is_down(S));
            wait_until(|| !resident::active(0));
            assert_eq!(drain().iter().filter(|e| **e == (S, 'U')).count(), 1);
            assert!(!fire(S, false, false));

            // With no matching injected Down, the resident must release even
            // if no further input arrives and the row does not repeat.
            for repeat in [false, true] {
                config.write().keys[0].rapid_fire = repeat;
                resident::settings_changed();
                wait_until(|| crate::rapid_fire::watch_ready(S, true));
                assert!(fire(S, true, false));
                wait_until(|| resident::active(0));
                assert!(fire(S, false, true));
                wait_until(|| !resident::active(0));
                let ups = drain()
                    .into_iter()
                    .filter(|e| e.1 == 'U')
                    .map(|e| e.0)
                    .collect::<Vec<_>>();
                assert_eq!(ups, [S, 49, 68, 65]);
                assert!(!fire(S, true, true));
                assert!(!fire(S, false, true));
                assert!(crate::rapid_fire::held_combo(S).is_none());
            }

            // Windows never saw the captured S Down. It still disqualifies
            // Left Alt as a solo gesture while the user holds S.
            assert!(fire(S, true, false));
            wait_until(|| resident::active(0));
            assert!(!fire(VK_LEFT_ALT, true, false));
            assert!(!fire(VK_LEFT_ALT, false, false));
            assert!(incoming.try_recv().is_err(), "S+Alt triggered solo Alt");

            // Switching to single-key repeat while S is held must not arm
            // it from the keyboard's next typematic repeat.
            config.write().keys[0].combo_enabled = false;
            resident::settings_changed();
            wait_until(|| crate::rapid_fire::watch_ready(S, false) && !resident::active(0));
            let released = drain()
                .into_iter()
                .filter(|e| e.1 == 'U')
                .map(|e| e.0)
                .collect::<Vec<_>>();
            assert_eq!(released, [S, 49, 68, 65]);
            for _ in 0..3 {
                assert!(!fire(S, true, false));
                assert!(
                    crate::rapid_fire::watch_ready(S, false),
                    "old S armed the new single-key watch"
                );
            }
            assert!(!fire(S, false, false));
            assert!(drain().is_empty());
            assert!(!fire(VK_LEFT_ALT, true, false));
            assert!(!fire(VK_LEFT_ALT, false, false));
            assert!(matches!(incoming.try_recv(), Ok(HookAction::Toggle)));
            println!("Unpaired release expired, S+Alt ignored, combo to single-key change requires release, solo Alt accepted");
        }
    }
    assert!(root.key_message().is_none());
}
