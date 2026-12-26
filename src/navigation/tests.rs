use super::*;
mod compact_floors;
mod lab;
pub(super) mod photos;
mod recovery;
mod series;
mod workshop;
impl Scene {
    fn route(&self) -> Option<Vec<Move>> {
        self.plan(&[])
    }
}
#[test]
#[ignore = "local screenshot set"]
fn replay() {
    let mut v = Vision::default();
    let dir = std::path::PathBuf::from(std::env::var_os("NAV_FRAMES").unwrap());
    let load = |name: &str| {
        image::open(dir.join(format!("{name}.png")))
            .unwrap()
            .into_rgba8()
    };
    let original = image::open(std::env::var_os("NAV_SAMPLE").unwrap())
        .unwrap()
        .into_rgba8();
    let sample = v.read(&original).unwrap();
    println!("original {sample:?} {:?}", sample.route());
    assert_eq!(sample.pair(), Some(((241, 60), (269, 111))));
    assert!(sample
        .route()
        .unwrap()
        .iter()
        .any(|m| matches!(m.action, Action::Edge(_) | Action::JumpDown)));
    let second = image::open(std::env::var_os("NAV_SECOND").unwrap())
        .unwrap()
        .into_rgba8();
    let s = v.read(&second).unwrap();
    println!("second {s:?} {:?}", s.route());
    assert_eq!(s.pair(), Some(((197, 64), (261, 140))));
    assert!(sample.terrain.anchored && s.terrain.anchored);
    let (landing, path) = s.preview_path(&[]).unwrap();
    println!("projected {landing:?} {path:?}");
    assert_eq!(landing, Some((197, 84)));
    assert_eq!(
        path.iter()
            .filter(|m| matches!(m.action, Action::Edge(_) | Action::JumpDown))
            .count(),
        2
    );
    assert!(s.plan(&[]).is_none(), "airborne marker cannot start input");
    for orig in [&original, &second] {
        let before = v.read(orig).unwrap();
        let [x, y, w, h] = before.frame;
        let crop = image::imageops::crop_imm(orig, x, y, w, h).to_image();
        let next = v.read(&crop).unwrap();
        assert_eq!(next.frame, [0, 0, w, h]);
        assert_eq!(before.preview_path(&[]), next.preview_path(&[]));
        let mut zoom = image::imageops::resize(
            &crop,
            w * 5 / 4,
            h * 5 / 4,
            image::imageops::FilterType::Triangle,
        );
        let big = v.read(&zoom).unwrap();
        assert!(big.pair().is_some() && big.terrain.anchored, "{big:?}");
        for x in 6..zoom.width() - 6 {
            for y in 6..zoom.height() - 6 {
                let p = zoom[(x, y)].0;
                if p[1] > 110 && p[1] > p[0] {
                    zoom[(x, y)] = BG;
                }
            }
        }
        assert!(!v.read(&zoom).unwrap().terrain.anchored);
    }

    assert!(v.read(&load("absent")).unwrap().goal.is_none());
    for n in 0..7 {
        let im = load(&format!("start{n}"));
        let s = v.read(&im).unwrap();
        println!("{n} {s:?} {:?}", s.route());
        assert!(s.route().is_some_and(|path| !path.is_empty()));
        let [x, y, w, h] = s.frame;
        let cropped = image::imageops::crop_imm(&im, x, y, w, h).to_image();
        let again = v.read(&cropped).unwrap();
        assert_eq!(again.route(), s.route());
        assert_eq!(
            v.read(&load(&format!("end{n}"))).unwrap().route(),
            Some(vec![])
        );
    }
    for n in 0..25 {
        let s = v.read(&load(&format!("route{n:02}"))).unwrap();
        let next = v.read(&load(&format!("route{:02}", n + 1))).unwrap();
        let m = s.route().unwrap()[0];
        let (x, y) = s.player.unwrap();
        let (nx, ny) = next.player.unwrap();
        assert_eq!(
            m.action.key(),
            if x > nx {
                37
            } else if x < nx {
                39
            } else if y > ny {
                38
            } else {
                40
            },
            "step {n}"
        );
    }
    for im in [&original, &second] {
        let mut elapsed = Vec::new();
        for _ in 0..300 {
            let now = Instant::now();
            let s = v.read(im).unwrap();
            std::hint::black_box(s.preview_path(&[]));
            elapsed.push(now.elapsed());
        }
        elapsed.sort_unstable();
        println!(
            "vision+plan {:?} mean {:?} p95 {:?}",
            im.dimensions(),
            elapsed.iter().sum::<Duration>() / 300,
            elapsed[284]
        );
    }
}

// A pixel-only fixture. The driver has no access to the simulator's position,
// drawing primitives or which of the two visible ropes actually works.
use image::{Rgba, RgbaImage};
use std::cell::RefCell;
const BG: Rgba<u8> = Rgba([12, 39, 65, 255]);
#[test]
#[ignore = "two original compact client map crops"]
fn compact_map_replay() {
    for (name, goal) in [("SMALL_MAP", false), ("SMALL_GOAL", true)] {
        let im = image::open(std::env::var_os(name).unwrap())
            .unwrap()
            .into_rgba8();
        let mut screen = RgbaImage::from_pixel(800, 480, Rgba([37, 24, 31, 255]));
        image::imageops::replace(&mut screen, &im, 0, 72);
        let mut v = Vision::default();
        let s = v
            .read(&screen)
            .unwrap_or_else(|| panic!("{name} {}", v.miss(&screen)));
        println!(
            "{name} frame={:?} player={:?} goal={:?} shelves={} route={:?}",
            s.frame,
            s.player,
            s.goal,
            s.terrain.shelves.len(),
            s.route()
        );
        assert!(s.terrain.anchored && !s.ambiguous);
        let player = s.player.unwrap();
        assert!(s.terrain.on(player).is_some());
        if goal {
            assert!(near(player, (177, 54)) && near(s.goal.unwrap(), (121, 53)));
            assert_eq!(s.route().unwrap()[0].action, Action::Walk(keys::LEFT));
        } else {
            assert!(near(player, (22, 91)) && s.goal.is_none() && s.route().is_none());
        }
        let [x, y, w, h] = s.frame;
        let crop = image::imageops::crop_imm(&screen, x, y, w, h).to_image();
        let again = v.read(&crop).expect("locked crop");
        assert_eq!(again.frame, [0, 0, w, h]);
        assert_eq!((again.player, again.goal), (s.player, s.goal));
        assert!(again.terrain.consistent_with(&s.terrain));
    }
}

fn mark(im: &mut RgbaImage, (x, y): Point, player: bool) {
    for i in -13i32..=13 {
        for j in -13i32..=13 {
            if player && i * i + j * j <= 36 {
                im[((x + i) as u32, (y + j) as u32)] = Rgba([255, 239, 5, 255]);
            } else if !player && (9..=13).contains(&(i.abs() + j.abs())) {
                im[((x + i) as u32, (y + j) as u32)] = Rgba([222, 103, 255, 255]);
            }
        }
    }
}
fn frame(w: u32, h: u32) -> RgbaImage {
    RgbaImage::from_fn(w, h, |x, y| {
        if x == 0 || x == w - 1 || y == 0 || y == h - 1 {
            Rgba([217, 229, 231, 255])
        } else {
            BG
        }
    })
}
pub(super) fn map(player: Point, goal: Option<Point>) -> RgbaImage {
    let mut im = frame(220, 150);
    for y in [44, 124] {
        for x in 19..201 {
            im[(x, y)] = Rgba([145, 201, 156, 255]);
        }
    }
    for cx in [60, 116] {
        for y in 50..101 {
            for x in cx - 1..=cx + 1 {
                im[(x, y)] = Rgba([216, 156, 86, 255]);
            }
        }
    }
    if let Some(q) = goal {
        mark(&mut im, q, false);
    }
    mark(&mut im, player, true);
    im
}
fn sample() -> Scene {
    Vision::default()
        .read(&map((60, 112), Some((88, 32))))
        .unwrap()
}

#[test]
fn rank_by_total_cost_and_failures() {
    let mut s = sample();
    assert_eq!(s.terrain.ropes.len(), 2);
    let first = s.route().unwrap()[0];
    assert_eq!(first.action.key(), keys::UP);
    assert_eq!(first.to, (60, 32));
    let alternative = s.plan(&[first]).unwrap();
    assert_eq!(alternative[0].to, (116, 112));
    assert_eq!(alternative[1].action.key(), keys::UP);
    s.terrain.ropes[0].score = 38;
    assert_eq!(s.route().unwrap(), alternative);
    s.terrain.ropes.truncate(1);
    assert_eq!(s.plan(&[first]).unwrap()[0], first);
    assert!(s.plan(&[first, first]).is_none());
    s.terrain.ropes.clear();
    assert!(s.route().is_none());
}
#[test]
fn split_platform_must_drop_to_first_support_then_climb() {
    use plan::{Rope, Shelf};
    let mut s = sample();
    s.terrain.shelves = vec![
        Shelf {
            l: 18,
            r: 82,
            y: 32,
        },
        Shelf {
            l: 126,
            r: 202,
            y: 32,
        },
        Shelf {
            l: 12,
            r: 210,
            y: 112,
        },
        Shelf {
            l: 12,
            r: 210,
            y: 72,
        },
    ];
    s.player = Some((60, 32));
    s.goal = Some((158, 32));
    s.terrain.ropes = vec![Rope {
        x: 144,
        upper: 1,
        lower: 3,
        score: 90,
    }];
    let path = s.route().unwrap();
    let drop = path
        .iter()
        .find(|m| matches!(m.action, Action::Edge(_) | Action::JumpDown))
        .unwrap();
    assert_eq!(drop.to, (88, 72));
    assert_eq!(
        path.iter().find(|m| m.action.key() == keys::UP).unwrap().to,
        (144, 32)
    );
    assert!(s.plan(&[*drop]).is_none());
    s.player = Some((88, 47));
    assert_eq!(s.preview_path(&[]).unwrap().0, Some((88, 72)));
    assert!(s.route().is_none());
}
#[test]
fn failed_frames_report_missing_edges_empty_panels_dark_and_masked_pixels() {
    let mut v = Vision::default();
    let black = RgbaImage::from_pixel(96, 78, Rgba([1, 3, 5, 255]));
    assert!(v.read(&black).is_none());
    let details = v.miss(&black);
    assert!(details.contains("reason=no_border") && details.contains("dark_samples=7488"));
    let empty = frame(220, 150);
    assert!(v.read(&empty).is_none());
    assert!(v.miss(&empty).contains("reason=no_map_features"));
    let mut blocked = map((60, 112), Some((88, 32)));
    blocked[(35, 22)].0[3] = 0;
    assert!(v.read(&blocked).is_none());
    let details = v.miss(&blocked);
    assert!(details.contains("reason=masked_map") && details.contains("covered=1"));
    assert!(v.read(&black).is_none());
    assert!(v.miss(&black).contains("borders=0 covered=0"));
}

#[test]
fn ignore_outside_decoys_and_reject_holes_or_ambiguous_markers() {
    let mut v = Vision::default();
    let mut im = RgbaImage::from_pixel(490, 280, BG);
    mark(&mut im, (43, 22), true);
    mark(&mut im, (98, 24), false);
    image::imageops::replace(&mut im, &map((60, 112), None), 38, 80);
    let s = v.read(&im).unwrap();
    assert_eq!(s.frame, [38, 80, 220, 150]);
    assert_eq!(s.goal, None);
    assert!(s.route().is_none());
    mark(&mut im, (126, 112), false);
    assert_eq!(v.read(&im).unwrap().pair(), Some(((60, 112), (88, 32))));
    mark(&mut im, (191, 112), false);
    let s = v.read(&im).unwrap();
    assert!(s.ambiguous && s.pair().is_none());
    im[(112, 160)].0[3] = 0;
    assert!(v.read(&im).is_none());
    assert!(v.read(&RgbaImage::new(16, 8)).is_none());
}

#[derive(Default)]
struct Sim {
    logged: Option<recovery::Replay>,
    handoff: Option<recovery::Handoff>,
    cycle: Option<recovery::Cycle>,
    lab: Option<lab::Bridge>,
    x: i32,
    frames: u32,
    held: Vec<u16>,
    events: Vec<(u16, bool)>,
    climbing: Option<Instant>,
    climbs: Vec<(i32, Duration)>,
    on_top: bool,
    disappear: bool,
    lose_crop: bool,
    busy_once: bool,
    interrupt_once: Option<u16>,
    missing_after_press: u32,
    missed_regions: Vec<Option<Rect>>,
    hide_goal_on_frame: Option<u32>,
    cancel: Option<Arc<AtomicBool>>,
    collection: Option<series::Prompt>,
    jump: Option<u16>,
    workshop: Option<workshop::Stage>,
    slow: Option<SlowMovement>,
}
#[derive(Default)]
struct SlowMovement {
    ignore: usize,
    late: bool,
    update_at: u32,
    started: Option<Instant>,
    durations: Vec<Duration>,
    reposition: Option<Arc<OutputGate>>,
    idle_frames: usize,
}
thread_local! {static SIM: RefCell<Sim> = RefCell::new(Sim::default());}
fn observe(key: u16, up: bool, _: bool) -> Result<()> {
    SIM.with_borrow_mut(|s| {
        if let Some(replay) = &mut s.logged {
            return replay.key(key, up);
        }
        if let Some(lab) = s.lab.as_mut() {
            return lab.key(key, up);
        }
        if let Some(stage) = s.workshop.as_mut() {
            return stage.observe(key, up);
        }
        if std::mem::take(&mut s.busy_once) {
            assert!(!up && s.held.is_empty());
            return Err(keys::InputBusy(key).into());
        }
        assert!(s.frames >= 5, "issued input before goal confirmation");
        if !up && s.interrupt_once == Some(key) {
            // Independent input began and ended between a down and its up.
            // Exercise the actual stamp check, not just an injected error.
            s.interrupt_once = None;
            crate::release_recovery::passed_input(key, true);
            crate::release_recovery::passed_input(key, false);
        }
        s.events.push((key, up));
        if let Some(slow) = &mut s.slow {
            assert_eq!(key, keys::RIGHT);
            if up {
                let duration = slow.started.take().unwrap().elapsed();
                slow.durations.push(duration);
                if slow.durations.len() > slow.ignore {
                    slow.update_at = s.frames + if slow.late { 2 } else { 1 };
                }
            } else {
                assert_eq!(slow.update_at, 0, "reissued before delayed feedback");
                assert!(slow.started.replace(Instant::now()).is_none());
            }
            return Ok(());
        }
        if let Some(prompt) = s.collection.as_mut() {
            if prompt.started || key == prompt.collect {
                assert!(
                    s.on_top && s.x == if prompt.second_round() { 130 } else { 88 },
                    "collect before arrival"
                );
                assert!(
                    prompt.gate.automatic_paused(),
                    "sent without output ownership"
                );
                if up {
                    assert_eq!(s.held.pop(), Some(key));
                } else {
                    assert!(s.held.is_empty());
                    s.held.push(key);
                }
                return prompt.observe(key, up);
            }
        }
        let jump = s.jump.unwrap_or(keys::JUMP);
        if up {
            assert!(s.held.contains(&key));
            s.held.retain(|k| *k != key);
            if key == keys::UP {
                s.climbs.push((s.x, s.climbing.take().unwrap().elapsed()));
            }
        } else {
            assert!(!s.held.contains(&key));
            match key {
                82 => {
                    s.on_top = true;
                }
                keys::DOWN => (),
                k if k == jump => {
                    if s.held.contains(&keys::DOWN) {
                        s.on_top = false;
                        if let Some(cancel) = s.cancel.as_ref().filter(|_| s.handoff.is_none()) {
                            cancel.store(true, Ordering::Release);
                        }
                    }
                }
                keys::UP => {
                    if s.handoff.is_some() {
                        assert!(s.held.is_empty(), "rope recovery must not jump");
                    } else {
                        assert!(s.held.contains(&jump));
                    }
                    s.climbing = Some(Instant::now());
                }
                keys::LEFT => s.x -= 14,
                keys::RIGHT => s.x += 14,
                _ => panic!("unexpected key"),
            }
            s.held.push(key);
        }
        Ok(())
    })
}
pub(super) fn capture_prompt() -> Result<RgbaImage> {
    SIM.with_borrow_mut(|s| {
        if let Some(replay) = &mut s.logged {
            return replay.prompt();
        }
        if let Some(lab) = s.lab.as_mut() {
            return lab.prompt();
        }
        if let Some(stage) = s.workshop.as_mut() {
            return stage.prompt();
        }
        s.collection
            .as_mut()
            .expect("unexpected full-client scan")
            .capture()
    })
}
pub(super) fn capture(region: Option<Rect>) -> Result<RgbaImage> {
    SIM.with_borrow_mut(|s| {
        if let Some(replay) = &mut s.logged {
            if replay.finished() {
                s.cancel.as_ref().unwrap().store(true, Ordering::Release);
            }
            return replay.frame();
        }
        if let Some(lab) = s.lab.as_mut() {
            return lab.frame(region);
        }
        if let Some(stage) = s.workshop.as_mut() {
            return stage.frame(region);
        }
        s.frames += 1;
        if let Some(cycle) = &mut s.cycle {
            assert!(s.frames < 160, "recovery did not finish");
            return Ok(cycle.frame(&s.events, s.cancel.as_ref().unwrap()));
        }
        if let Some(handoff) = &mut s.handoff {
            return Ok(handoff.frame(
                s.frames,
                region.is_none(),
                &s.events,
                s.cancel.as_ref().unwrap(),
            ));
        }
        // A test budget is not a transient capture error. The real listener
        // recovers from capture errors indefinitely. Handoff has its own cap.
        assert!(s.frames <= 120, "fixture did not finish");
        if !s.events.is_empty() && s.missing_after_press > 0 {
            s.missing_after_press -= 1;
            s.missed_regions.push(region);
            return Ok(RgbaImage::from_pixel(800, 480, Rgba([41, 74, 97, 255])));
        }
        if let Some(slow) = &mut s.slow {
            if slow.update_at == s.frames {
                slow.update_at = 0;
                s.x += 14;
            }
            if let Some(gate) = &slow.reposition {
                // Move externally only after the controller has released output.
                // The next round also begins with two unpaused search frames.
                // Leave the player at 74 until that round has sent its input.
                let presses = slow.durations.len();
                if (presses > 6 || (presses == 6 && slow.idle_frames < 2)) && !gate.navigating() {
                    slow.idle_frames += 1;
                    match slow.idle_frames {
                        1 => s.x = 74,
                        3 => s.x = 60,
                        6 => s.cancel.as_ref().unwrap().store(true, Ordering::Release),
                        _ => (),
                    }
                }
                if s.frames >= 115 {
                    s.cancel.as_ref().unwrap().store(true, Ordering::Release);
                }
            }
        }
        if let Some(prompt) = &mut s.collection {
            prompt.advance_round(s.events.len(), &mut s.x);
        }
        let mut y = 112;
        if let Some(start) = s.climbing {
            assert!(s.held.contains(&keys::UP));
            if let Some(cancel) = &s.cancel {
                cancel.store(true, Ordering::Release);
            }
            let elapsed = start.elapsed().as_millis();
            if s.x == 116 {
                y -= ((elapsed.min(260) * 80) / 260) as i32;
                if elapsed >= 260 {
                    s.on_top = true;
                }
            } else if elapsed < 240 {
                y -= 14;
            }
        }
        if s.on_top {
            y = 32;
        }
        let goal = (s.frames > 1
            && s.hide_goal_on_frame != Some(s.frames)
            && !(s.disappear && s.climbing.is_some()))
        .then_some((
            if s.collection
                .as_ref()
                .is_some_and(series::Prompt::second_round)
            {
                130
            } else {
                88
            },
            32,
        ));
        let im = map((s.x, y), goal);
        if let Some(r) = region {
            assert_eq!(r, [0, 0, 220, 150]);
            if s.lose_crop {
                return Ok(RgbaImage::from_pixel(
                    220,
                    150,
                    image::Rgba([20, 30, 40, 255]),
                ));
            }
        }
        Ok(im)
    })
}
#[test]
#[ignore = "uses the same process-wide output lease as monitor tests; run in isolation"]
fn controller_recovers_from_false_rope_and_releases_on_loss() {
    use crate::input::tests::HiddenWindow;
    let window = HiddenWindow::create(Default::default());
    let binding = Arc::new(WindowBinding::for_hidden_window(window.0, window.0));
    keys::OBSERVER.with_borrow_mut(|v| *v = Some(observe));
    for scenario in 0..4 {
        let cancel = Arc::new(AtomicBool::new(false));
        SIM.with_borrow_mut(|s| {
            *s = Sim {
                x: 60,
                disappear: scenario == 1,
                missing_after_press: u32::from(scenario == 3),
                lose_crop: scenario == 0,
                cancel: (scenario == 2).then_some(cancel.clone()),
                ..Default::default()
            }
        });
        let (commands, _rx) = std::sync::mpsc::channel();
        let mut worker = Worker {
            tasks: Tasks {
                book: Default::default(),
                commands,
            },
            run_id: keys::owner(),
            frames: 0,
            options: Options {
                idle: 100,
                moving: 25,
                tap: 20,
                timeout: 850,
                ..Default::default()
            },
            gate: Default::default(),
            snap: binding.snapshot().unwrap(),
            binding: binding.clone(),
            cancel,
            epoch: 0,
            escape: None,
            state: Default::default(),
            vision: Default::default(),
            roi: None,
            wide_capture: false,
            last_preview: None,
            target: None,
        };
        // A stale Esc event cannot end idle monitoring. Once armed, it must stop immediately.
        assert!(worker.check(false).is_ok());
        worker.escape = Some(crate::hook::escape_epoch().wrapping_sub(1));
        assert!(worker.check(false).unwrap_err().to_string().contains("Esc"));
        worker.escape = None;
        let result = worker.run(false);
        println!(
            "scenario={scenario} result={result:?} frames={}",
            worker.frames
        );
        assert!(!worker.gate.automatic_paused());
        assert!(!keys::unreleased());
        SIM.with_borrow(|s| {
            assert!(s.held.is_empty());
            assert_eq!(
                &s.events[..4],
                &[(67, false), (38, false), (67, true), (38, true)]
            );
            if scenario == 0 {
                assert!(worker.wide_capture);
                assert!(result.unwrap().contains("已到达"));
                assert_eq!(s.x, 88);
                assert!(s.on_top);
                assert_eq!(s.climbs.len(), 2);
                assert_eq!(s.climbs[0].0, 60);
                assert_eq!(s.climbs[1].0, 116);
                assert!(s.climbs[1].1 >= Duration::from_millis(320));
                assert_eq!(worker.state.lock().failures.len(), 1);
                println!("climbs={:?}", s.climbs);
            } else {
                assert!(result.is_err());
                assert_eq!(s.events.len(), 4);
                if scenario == 3 {
                    assert_eq!(s.missed_regions.len(), 1, "never retry with Up held");
                    assert!(result.unwrap_err().is::<SceneLost>());
                }
            }
        });
    }
    {
        let cancel = Arc::new(AtomicBool::new(false));
        let (commands, _rx) = std::sync::mpsc::channel();
        let mut worker = Worker {
            tasks: Tasks {
                book: Default::default(),
                commands,
            },
            run_id: keys::owner(),
            frames: 0,
            options: Options {
                idle: 100,
                moving: 25,
                tap: 20,
                timeout: 850,
                ..Default::default()
            },
            gate: Default::default(),
            snap: binding.snapshot().unwrap(),
            binding: binding.clone(),
            cancel,
            epoch: 0,
            escape: None,
            state: Default::default(),
            vision: Default::default(),
            roi: None,
            wide_capture: false,
            last_preview: None,
            target: None,
        };

        // A missing full-search frame after releasing a key must not
        // discard the round. Continuous loss still ends it, without moving.
        for (crop, misses) in [(false, 1), (true, 2), (false, 4)] {
            worker.reset_round();
            worker.wide_capture = !crop;
            SIM.with_borrow_mut(|s| {
                *s = Sim {
                    x: 74,
                    on_top: true,
                    missing_after_press: misses,
                    ..Default::default()
                }
            });
            let result = worker.run(false);
            if misses <= 2 {
                assert!(result.unwrap().contains("已到达"));
            } else {
                assert!(result.unwrap_err().is::<SceneLost>());
                assert!(worker.state.lock().scene.is_none());
            }
            SIM.with_borrow(|s| {
                assert_eq!(s.missed_regions.len(), misses.min(3) as usize);
                assert_eq!(s.missed_regions[0].is_some(), crop);
                assert!(s.missed_regions.iter().skip(1).all(Option::is_none));
                assert_eq!(s.events, [(keys::RIGHT, false), (keys::RIGHT, true)]);
                assert!(s.held.is_empty());
            });
            assert!(!worker.gate.automatic_paused() && !keys::unreleased());
        }
        worker.reset_round();
        SIM.with_borrow_mut(|s| {
            *s = Sim {
                x: 88,
                ..Default::default()
            }
        });
        worker.options.rope = Some(82);
        worker.options.jump = None;
        assert!(worker.run(false).unwrap().contains("已到达"));
        SIM.with_borrow(|s| {
            assert_eq!(s.events, vec![(82, false), (82, true)]);
            assert!(s.held.is_empty());
        });
        assert!(!keys::unreleased());
        recovery::exercise_logged_landings(&mut worker);
        recovery::exercise_caught_rope(&mut worker);
    }
    for (ignore, late, expected_ms) in [
        (0, true, &[55, 55][..]),
        (1, false, &[55, 83, 83]),
        (2, true, &[55, 83, 120, 120]),
        (3, false, &[55, 83, 120, 55, 55]),
        (usize::MAX, false, &[55, 83, 120, 55, 83, 120]),
    ] {
        SIM.with_borrow_mut(|s| {
            *s = Sim {
                x: 60,
                on_top: true,
                slow: Some(SlowMovement {
                    ignore,
                    late,
                    ..Default::default()
                }),
                ..Default::default()
            };
        });
        let (commands, _rx) = std::sync::mpsc::channel();
        let mut worker = Worker {
            tasks: Tasks {
                book: Default::default(),
                commands,
            },
            run_id: keys::owner(),
            frames: 0,
            options: Options {
                idle: 100,
                moving: 25,
                ..Default::default()
            },
            gate: Default::default(),
            snap: binding.snapshot().unwrap(),
            binding: binding.clone(),
            cancel: Default::default(),
            epoch: 0,
            escape: None,
            state: Default::default(),
            vision: Default::default(),
            roi: None,
            wide_capture: false,
            last_preview: None,
            target: None,
        };
        let result = worker.run(false);
        assert!(!worker.gate.automatic_paused() && !keys::unreleased());
        SIM.with_borrow(|s| {
            let slow = s.slow.as_ref().unwrap();
            println!(
                "slow ignore={ignore} late={late} durations={:?} result={result:?}",
                slow.durations
            );
            assert!(slow.started.is_none());
            assert_eq!(slow.durations.len(), expected_ms.len());
            for (ms, d) in expected_ms.iter().zip(&slow.durations) {
                assert!(*d >= Duration::from_millis(*ms));
            }
            if ignore == usize::MAX {
                assert!(result.unwrap_err().to_string().contains("连续三次无位移"));
                assert_eq!(s.x, 60);
            } else {
                assert!(result.unwrap().contains("已到达"));
                assert_eq!(s.x, 88);
            }
        });
        if ignore == usize::MAX {
            recovery::exercise_reposition(&mut worker);
        }
    }
    // Verify the actual output sequence and the cancellation path during
    // overlap with a remapped jump key. No desktop events are emitted.
    for (interrupt, unexpected) in [(false, false), (true, false), (false, true)] {
        let cancel = Arc::new(AtomicBool::new(false));
        SIM.with_borrow_mut(|s| {
            *s = Sim {
                x: 60,
                on_top: true,
                frames: 5,
                jump: Some(88),
                cancel: interrupt.then_some(cancel.clone()),
                ..Default::default()
            }
        });
        let (commands, _rx) = std::sync::mpsc::channel();
        let mut worker = Worker {
            tasks: Tasks {
                book: Default::default(),
                commands,
            },
            run_id: keys::owner(),
            frames: 0,
            options: Options {
                jump: Some(88),
                ..Default::default()
            },
            gate: Default::default(),
            snap: binding.snapshot().unwrap(),
            binding: binding.clone(),
            cancel,
            epoch: 0,
            escape: None,
            state: Default::default(),
            vision: Default::default(),
            roi: None,
            wide_capture: false,
            last_preview: None,
            target: None,
        };
        let mut scene = sample();
        scene.player = Some((60, 32));
        let result = worker.act(
            Move {
                action: Action::JumpDown,
                to: if unexpected { (60, 72) } else { (60, 112) },
            },
            &scene,
            0,
            &mut RoundInput::default(),
            None,
        );
        if interrupt {
            assert!(result.is_err());
        } else {
            assert_eq!(result.unwrap() == MoveOutcome::Complete, !unexpected);
        }
        SIM.with_borrow(|s| {
            assert_eq!(s.events, [(40, false), (88, false), (88, true), (40, true)]);
            assert!(s.held.is_empty());
        });
        assert!(!keys::unreleased());
    }
    series::exercise();
    crate::logging::flush_navigation();
    keys::OBSERVER.with_borrow_mut(|v| *v = None);
}

fn workshop_background() -> RgbaImage {
    // Synthetic fixture independent of local screenshots or external programs.
    let mut im = frame(414, 175);
    for (x, y) in [(20, 139), (180, 38), (392, 139)] {
        for i in -10i32..=10 {
            for j in -10i32..=10 {
                if i * i + j * j <= 100 {
                    im[((x + i) as u32, (y + j) as u32)] = Rgba([83, 164, 14, 255]);
                }
            }
        }
    }
    for (l, r, y) in [
        (157, 201, 56),
        (77, 148, 71),
        (218, 258, 76),
        (54, 143, 96),
        (185, 258, 100),
        (275, 371, 95),
        (54, 142, 124),
        (158, 275, 127),
        (300, 369, 126),
        (6, 405, 157),
    ] {
        for x in l..=r {
            im[(x, y)] = Rgba([81, 64, 21, 255]);
            // Keep ledges visible after downsampling to 277 pixels.
            im[(x, y + 1)] = Rgba([81, 64, 21, 255]);
        }
    }
    for y in 100..125 {
        im[(248, y)] = Rgba([8, 11, 12, 255]);
    }
    im
}

fn workshop_marker(im: &mut RgbaImage, (x, y): Point, player: bool) {
    for i in -13i32..=13 {
        for j in -13i32..=13 {
            let d = if player {
                ((i * i + j * j) as f32).sqrt().round() as i32
            } else {
                i.abs() + j.abs()
            };
            let color = if (10..=12).contains(&d) {
                Rgba([155, 155, 155, 255])
            } else if d <= 6 && player {
                Rgba([255, 240, 1, 255])
            } else if d <= 6 {
                Rgba([227, 103, 255, 255])
            } else {
                continue;
            };
            im[((x + i) as u32, (y + j) as u32)] = color;
        }
    }
}

#[test]
#[ignore = "release benchmark, synthetic pixels and hidden GDI only"]
fn benchmark_navigation_stages() {
    use crate::{input::tests::HiddenWindow, workflow::platform::replay_client_pixels};
    fn measure(name: &str, n: usize, mut work: impl FnMut()) {
        work();
        let mut times = Vec::with_capacity(n);
        for _ in 0..n {
            let start = Instant::now();
            work();
            times.push(start.elapsed());
        }
        times.sort_unstable();
        println!(
            "{name} n={n} median={:?} p95={:?}",
            times[n / 2],
            times[n * 95 / 100]
        );
    }
    let root = HiddenWindow::create(Default::default());
    let mut original = workshop_background();
    workshop_marker(&mut original, (241, 60), true);
    workshop_marker(&mut original, (269, 111), false);
    let mut vision = Vision::default();
    let mut page = RgbaImage::from_pixel(2049, 1152, BG);
    let sequence = [37, 38, 38, 40];
    image::imageops::replace(&mut page, &arrows::tests::prompt(&sequence), 805, 499);
    image::imageops::replace(&mut page, &original, 11, 103);
    let mut arrows = arrows::Detector::default();
    measure("map_locked_414x175", 301, || {
        let s = vision.read(&original).unwrap();
        assert!(s.pair().is_some() && s.terrain.anchored);
        std::hint::black_box(s);
    });
    measure("arrows_2049x1152", 51, || {
        assert_eq!(arrows.read(&page).sequence.unwrap().keys(), sequence);
    });
    for (name, image) in [("map_gdi", &original), ("page_gdi", &page)] {
        measure(name, 31, || {
            let result = replay_client_pixels(root.0, image, &[]).unwrap();
            assert_eq!(result.dimensions(), image.dimensions());
            std::hint::black_box(result);
        });
    }
}

#[test]
fn mask_search_preserves_offsets_flags_and_short_tails() {
    let mask: Vec<_> = (0..95u8)
        .map(|i| if i % 11 == 0 { 1 << (i % 4) } else { 0 })
        .collect();
    for len in 0..=mask.len() {
        for start in 0..=len {
            for bit in [1, 2, 3, 4, 8] {
                assert_eq!(
                    vision::next_component(&mask[..len], start, bit),
                    (start..len).find(|&i| mask[i] & bit != 0)
                );
            }
        }
    }
}

#[test]
fn changing_background_does_not_invent_workshop_connections() {
    let mut im = workshop_background();
    workshop_marker(&mut im, (241, 60), true);
    workshop_marker(&mut im, (269, 111), false);
    let mut v = Vision::default();
    let a = v.read(&im).unwrap();
    assert!(a.terrain.anchored);
    assert_eq!(a.pair(), Some(((241, 60), (269, 111))));
    assert_eq!(a.terrain.ropes.len(), 7);
    let score = |s: &Scene| s.terrain.ropes.iter().find(|r| r.x == 248).unwrap().score;
    assert!(score(&a) > 80);
    for y in 101..125 {
        im[(248, y)] = BG;
        im[(212, y)] = Rgba([2, 3, 10, 255]);
    }
    let b = v.read(&im).unwrap();
    let fresh = Vision::default().read(&im).unwrap();
    assert!(score(&a) > score(&b) && score(&b) > score(&fresh));
    assert_eq!(a.route(), b.route());
    assert!(b.terrain.ropes.iter().all(|r| r.x != 212));
    for x in 164..197 {
        for y in 23..53 {
            im[(x, y)] = BG;
        }
    }
    let changed = v.read(&im).unwrap();
    assert!(!changed.terrain.anchored);
    assert!(!changed.terrain.consistent_with(&b.terrain));
}

#[test]
fn diamond_center_stays_fixed_when_the_player_covers_one_tip() {
    let mut vision = Vision::default();
    let goal = (116, 112);
    for (dx, dy) in [(0, -1), (0, 1), (1, 0), (-1, 0)] {
        for d in 0..=27 {
            let p = (goal.0 + dx * d, goal.1 + dy * d);
            let mut im = frame(220, 160);
            for i in -15i32..=15 {
                for j in -15i32..=15 {
                    let r = i.abs() + j.abs();
                    if (13..=15).contains(&r) || r <= 8 {
                        im[((goal.0 + i) as u32, (goal.1 + j) as u32)] = Rgba([222, 103, 255, 255]);
                    }
                }
            }
            for i in -10i32..=10 {
                for j in -10i32..=10 {
                    if i * i + j * j <= 100 {
                        im[((p.0 + i) as u32, (p.1 + j) as u32)] = BG;
                    }
                }
            }
            mark(&mut im, p, true);
            let s = vision.read(&im).unwrap();
            assert_eq!(
                s.pair(),
                Some((p, goal)),
                "d={d} p={p:?} goal={:?} ambiguous={}",
                s.goal,
                s.ambiguous
            );
        }
    }
}

#[test]
fn blocked_or_overlapping_goal_cannot_trigger_false_arrival() {
    let mut v = Vision::default();
    let visible = v.read(&map((88, 32), Some((88, 32)))).unwrap();
    assert_eq!(visible.route(), Some(vec![]));
    let hidden = v.read(&map((88, 32), None)).unwrap();
    assert!(hidden.route().is_none());
    let mut changed = sample();
    let old = changed.terrain.clone();
    changed.terrain.shelves[0].l += 20;
    assert!(!old.consistent_with(&changed.terrain));
}

#[test]
fn slow_final_approach_survives_logged_occlusion_but_still_expires() {
    let mut scene = sample();
    scene.frame = [11, 102, 277, 117];
    scene.terrain.anchored = true;
    scene.goal = Some((213, 72));
    let mut tracker = tracking::Target::begin(&scene, (213, 72), (205, 52)).unwrap();
    let now = Instant::now();
    for (ms, x) in [
        (0, 205),
        (780, 208),
        (1090, 209),
        (1340, 211),
        (1500, 211),
        (2401, 211),
    ] {
        scene.player = Some((x, 73));
        scene.goal = None;
        scene.tracked = false;
        tracker.observe(&mut scene, now + Duration::from_millis(ms));
        assert_eq!(scene.tracked, ms <= 1500);
    }
}

#[test]
fn local_tracking_requires_an_approach_and_expires() {
    let mut scene = sample();
    let q = (88, 32);
    let p = (68, 32);
    scene.player = Some(p);
    assert!(tracking::Target::begin(&scene, q, p).is_none());
    scene.terrain.anchored = true;
    scene.frame = [0, 0, 414, 175];
    let now = Instant::now();
    let mut tracker = tracking::Target::begin(&scene, q, p).unwrap();
    scene.goal = None;
    tracker.observe(&mut scene, now);
    assert!(scene.goal.is_none());
    scene.player = Some((80, 32));
    tracker.observe(&mut scene, now);
    assert!(scene.tracked && !scene.route().unwrap().is_empty());
    let mut base = scene.clone();
    base.goal = None;
    base.tracked = false;
    base.player = Some(q);
    let mut moved = base.clone();
    moved.frame[0] += 1;
    tracker.observe(&mut moved, now);
    assert!(moved.pair().is_none());
    let mut ambiguous = base.clone();
    ambiguous.ambiguous = true;
    tracker.observe(&mut ambiguous, now);
    assert!(ambiguous.pair().is_none());
    let mut missing = base.clone();
    missing.player = None;
    tracker.observe(&mut missing, now);
    assert!(missing.pair().is_none());
    let mut arrived = base.clone();
    tracker.observe(&mut arrived, now + Duration::from_millis(250));
    assert_eq!(arrived.route(), Some(vec![]));
    let mut reversing = base.clone();
    reversing.player = Some((83, 32));
    tracker.observe(&mut reversing, now + Duration::from_millis(450));
    assert!(reversing.pair().is_none());
    tracker.observe(&mut base, now + Duration::from_millis(1550));
    assert!(base.goal.is_none());
}

#[test]
fn multiple_panels_are_ranked_by_terrain_not_marker_presence() {
    let mut page = RgbaImage::from_pixel(720, 460, BG);
    let mut panel = frame(371, 93);
    mark(&mut panel, (165, 42), true);
    mark(&mut panel, (264, 42), false);
    image::imageops::replace(&mut page, &panel, 16, 8);
    let map_without_goal = map((65, 112), None);
    image::imageops::replace(&mut page, &map_without_goal, 13, 144);
    let mut v = Vision::default();
    let read = v.read(&page).unwrap();
    assert_eq!(read.frame, [13, 144, 220, 150]);
    assert_eq!(read.player, Some((65, 112)));
    assert!(!read.ambiguous && read.goal.is_none());
    image::imageops::replace(&mut page, &map((116, 112), Some((88, 32))), 305, 122);
    let read = v.read(&page).unwrap();
    assert!(read.ambiguous && read.route().is_none());
    let white = RgbaImage::from_pixel(800, 480, Rgba([255; 4]));
    assert!(v.read(&white).is_none());
}

#[test]
fn player_crossing_an_observed_ledge_does_not_create_or_erase_a_gap() {
    let mut v = Vision::default();
    let floor = map((95, 32), Some((160, 112)));
    let original = v.read(&floor).unwrap();
    assert_eq!(original.terrain.shelves.len(), 2);
    let with_gap = |p: Point, left: u32, right: u32| {
        let mut im = map(p, Some((160, 112)));
        for x in left..=right {
            im[(x, 44)] = BG;
        }
        mark(&mut im, p, true);
        im
    };
    let crossing = with_gap((95, 44), 86, 104);
    let protected = v.read(&crossing).unwrap();
    assert!(protected.terrain.consistent_with(&original.terrain));
    assert_eq!(protected.terrain.shelves.len(), 2);
    let wider = with_gap((95, 44), 78, 112);
    assert_eq!(v.read(&wider).unwrap().terrain.shelves.len(), 3);
    // A fresh detection or a previously known gap cannot create a connection.
    v.forget_terrain();
    let gap = with_gap((63, 32), 86, 104);
    for image in [&gap, &crossing, &gap] {
        assert_eq!(v.read(image).unwrap().terrain.shelves.len(), 3);
    }
    v.read(&floor).unwrap();
    assert_eq!(v.read(&gap).unwrap().terrain.shelves.len(), 3);
}

#[test]
fn one_pixel_per_two_frames_is_still_progress_in_both_directions() {
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    for direction in [-1, 1] {
        let rising = direction < 0;
        let mut landing = Landing::at(80, start);
        for frame in 1..=10 {
            let y = 80 + direction * (frame / 2);
            let t = at(frame as u64 * 40);
            landing.observe(y, rising, t);
            assert!(!landing.ready(t));
        }
        // One pixel of reverse noise may occur at the endpoint.
        for (ms, dy, ready) in [
            (440, 5, false),
            (480, 4, false),
            (520, 5, false),
            (560, 5, true),
        ] {
            landing.observe(80 + direction * dy, rising, at(ms));
            assert_eq!(landing.ready(at(ms)), ready);
        }
        landing.observe(80 + direction * 6, rising, at(600));
        assert!(!landing.ready(at(600)));
    }
}

#[test]
fn player_and_adjacent_diamond_may_jointly_cover_an_old_ledge_only() {
    for offset in [-14, 14] {
        let mut v = Vision::default();
        let goal = (95 + offset, 32);
        let before = map((95, 112), Some(goal));
        let covered = |player: Point, extra: i32| {
            let mut im = map(player, Some(goal));
            let l = (95 - 9).min(goal.0 - 5) - extra;
            let r = (95 + 9).max(goal.0 + 5) + extra;
            for x in l..=r {
                im[(x as u32, 44)] = BG;
            }
            mark(&mut im, goal, false);
            mark(&mut im, player, true);
            im
        };
        let crossing = covered((95, 46), 0);
        assert_eq!(v.read(&before).unwrap().terrain.shelves.len(), 2);
        let s = v.read(&crossing).unwrap();
        assert_eq!(s.pair(), Some(((95, 46), goal)));
        assert_eq!(s.terrain.shelves.len(), 2);
        // The same missing pixels cannot be bridged without a player crossing,
        // without the previous uninterrupted shelf, or beyond the footprints.
        assert_eq!(
            v.read(&covered((95, 112), 0))
                .unwrap()
                .terrain
                .shelves
                .len(),
            3
        );
        assert_eq!(v.read(&crossing).unwrap().terrain.shelves.len(), 3);
        v.read(&before).unwrap();
        assert_eq!(
            v.read(&covered((95, 46), 4)).unwrap().terrain.shelves.len(),
            3
        );
        v.forget_terrain();
        assert_eq!(v.read(&crossing).unwrap().terrain.shelves.len(), 3);
    }
}

#[test]
#[ignore = "local NAV_COMPACT_RUINS screenshot"]
fn compact_ruins_windows_search_and_lock() {
    let im = image::open(std::env::var_os("NAV_COMPACT_RUINS").unwrap())
        .unwrap()
        .into_rgba8();
    for percent in [100, 125, 150, 200] {
        let scale = |v: u32| (v * percent + 50) / 100;
        let map = image::imageops::resize(
            &im,
            scale(im.width()),
            scale(im.height()),
            image::imageops::FilterType::Triangle,
        );
        let mut screen = RgbaImage::from_pixel(800, 480, Rgba([37, 24, 31, 255]));
        image::imageops::replace(&mut screen, &map, 0, 72);
        let mut v = Vision::default();
        let s = v.read(&screen).unwrap();
        let [x, y, w, h] = s.frame;
        let (p, g) = s.pair().unwrap();
        let route = s.route().expect("reachable upper platform");
        assert!(
            matches!(
                route.as_slice(),
                [
                    Move {
                        action: Action::Walk(keys::RIGHT),
                        ..
                    },
                    Move {
                        action: Action::Climb,
                        ..
                    },
                    Move {
                        action: Action::Walk(keys::RIGHT),
                        ..
                    },
                ]
            ),
            "{percent}% {route:?}"
        );
        for ((px, py), cx, cy) in [(p, 91, 120), (g, 148, 102)] {
            assert!((x + px as u32).abs_diff(scale(cx)) <= 2);
            assert!((y + py as u32).abs_diff(72 + scale(cy)) <= 2);
        }
        let crop = image::imageops::crop_imm(&screen, x, y, w, h).to_image();
        assert_eq!(v.read(&crop).unwrap().pair(), s.pair());
    }
}

#[test]
#[ignore = "local NAV_IMAGE screenshot"]
fn map_crop_replay() {
    let original = image::open(std::env::var_os("NAV_IMAGE").unwrap())
        .unwrap()
        .into_rgba8();
    for im in [
        original.clone(),
        image::imageops::resize(&original, 298, 145, image::imageops::FilterType::Triangle),
    ] {
        let mut v = Vision::default();
        let s = v.read(&im).unwrap();
        let [x, y, w, h] = s.frame;
        println!(
            "frame={:?} dots={:?} route={:?}",
            s.frame,
            s.pair(),
            s.route()
        );
        assert!(s.pair().is_some());
        let crop = image::imageops::crop_imm(&im, x, y, w, h).to_image();
        for _ in 0..5 {
            let next = v.read(&crop).unwrap();
            assert_eq!(next.pair(), s.pair());
        }
    }
}

#[test]
#[ignore = "local ruins NAV_IMAGE"]
fn ruins_route() {
    let original = image::open(std::env::var_os("NAV_IMAGE").unwrap())
        .unwrap()
        .into_rgba8();
    for im in [
        original.clone(),
        image::imageops::resize(&original, 294, 215, image::imageops::FilterType::Triangle),
    ] {
        let mut v = Vision::default();
        let scene = v.read(&im).unwrap();
        println!("{:?} {:?}", scene, scene.route());
        assert!(scene
            .route()
            .is_some_and(|r| r.first().is_some_and(|m| m.action.key() == keys::RIGHT)
                && r.iter().any(|m| m.action.key() == keys::UP)));
        let [x, y, w, h] = scene.frame;
        let crop = image::imageops::crop_imm(&im, x, y, w, h).to_image();
        assert!(v.read(&crop).unwrap().route().is_some());
    }
}

#[test]
#[ignore = "local NAV_SET screenshots"]
fn ruins_batch() {
    for (i, file) in std::env::var("NAV_SET").unwrap().split(';').enumerate() {
        let im = image::open(file).unwrap().into_rgba8();
        let mut images = vec![im.clone()];
        if im.width() >= 400 {
            images.push(image::imageops::resize(
                &im,
                im.width() * 2 / 3,
                im.height() * 2 / 3,
                image::imageops::FilterType::Triangle,
            ));
        }
        for image in images {
            let mut v = Vision::default();
            let s = v
                .read(&image)
                .or_else(|| v.clipped_sample(&image))
                .unwrap_or_else(|| panic!("sample {i} {}", v.miss(&image)));
            assert!(s.terrain.anchored, "sample {i}");
            assert_eq!(s.terrain.shelves.len(), 10);
            assert!(s.terrain.ropes.len() >= 6);
            assert!(
                s.player.and_then(|p| s.terrain.on(p)).is_some(),
                "sample {i}"
            );
            if matches!(i, 0 | 1 | 6) {
                assert!(s.route().is_some(), "sample {i}");
                assert!(s.plan_with_jump(&[], true, Some(82)).is_some());
            } else {
                assert!(
                    s.goal.is_none() && s.route().is_none(),
                    "red marker counted as goal"
                );
            }
            println!(
                "sample {i} frame={:?} player={:?} goal={:?} ropes={}",
                s.frame,
                s.player,
                s.goal,
                s.terrain.ropes.len()
            );
        }
    }
}

#[test]
fn rope_skill_goes_only_to_top_and_never_retries_failed_lift() {
    let mut scene = sample();
    scene.terrain.shelves = (0..4)
        .map(|n| plan::Shelf {
            l: 20,
            r: 190,
            y: 30 + n * 26,
        })
        .collect();
    scene.terrain.ropes.clear();
    scene.goal = Some((97, 30));
    for level in 1..=3 {
        scene.player = Some((97, 30 + 26 * level));
        assert!(scene.plan_with_jump(&[], true, None).is_none());
        let moves = scene.plan_with_jump(&[], false, Some(82)).unwrap();
        assert_eq!(
            moves,
            vec![Move {
                action: Action::Lift(82),
                to: (97, 30),
            }]
        );
        assert!(scene.plan_with_jump(&moves, false, Some(82)).is_none());
    }
    scene.goal = Some((97, 56));
    assert!(scene.plan_with_jump(&[], false, Some(82)).is_none());
    scene.player = Some((90, 30));
    scene.goal = Some((150, 30));
    let moves = scene.plan_with_jump(&[], true, Some(82)).unwrap();
    assert!(moves.iter().all(|m| m.action.key() == keys::RIGHT));
    scene.player = Some((165, 108));
    scene.terrain.shelves[0].r = 120;
    scene.goal = Some((100, 30));
    let moves = scene.plan_with_jump(&[], false, Some(82)).unwrap();
    assert_eq!(moves[0].action.key(), keys::LEFT);
    assert_eq!(moves[1].action.key(), 82);
    assert_eq!(moves[0].to.0, moves[1].to.0);
}

#[test]
fn probe_needs_stable_position_space_and_has_a_fixed_budget() {
    let mut s = sample();
    s.terrain.anchored = true;
    s.terrain.ropes.clear();
    let (p, q) = s.pair().unwrap();
    assert!(s.route().is_none());
    let mut probe = Probe::default();
    for _ in 0..3 {
        assert_eq!(probe.observe(&s, p, q), ProbeAction::Review);
        let ProbeAction::Move(m) = probe.observe(&s, p, q) else {
            panic!()
        };
        assert_eq!(m.action.key(), keys::RIGHT);
        probe.start(p, m);
    }
    assert_eq!(probe.observe(&s, p, q), ProbeAction::Wait);
    s.terrain.anchored = false;
    assert_eq!(Probe::default().observe(&s, p, q), ProbeAction::Wait);
    s.terrain.anchored = true;
    let i = s.terrain.on(p).unwrap();
    s.terrain.shelves[i].l = p.0 - 4;
    s.terrain.shelves[i].r = p.0 + 4;
    assert_eq!(Probe::default().observe(&s, p, q), ProbeAction::Wait);
}
