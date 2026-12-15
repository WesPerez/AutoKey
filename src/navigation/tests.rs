use super::*;
mod lab;
pub(super) mod photos;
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
    assert!(sample.route().unwrap().iter().any(|m| m.drop));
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
    assert_eq!(path.iter().filter(|m| m.drop).count(), 2);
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
            m.key,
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
fn map(player: Point, goal: Option<Point>) -> RgbaImage {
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
    assert_eq!(first.key, keys::UP);
    assert_eq!(first.to, (60, 32));
    let alternative = s.plan(&[first]).unwrap();
    assert_eq!(alternative[0].to, (116, 112));
    assert_eq!(alternative[1].key, keys::UP);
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
    let drop = path.iter().find(|m| m.drop).unwrap();
    assert_eq!(drop.to, (88, 72));
    assert_eq!(
        path.iter().find(|m| m.key == keys::UP).unwrap().to,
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
    lab: Option<lab::Bridge>,
    x: i32,
    frames: u32,
    held: Vec<u16>,
    events: Vec<(u16, bool)>,
    climbing: Option<Instant>,
    climbs: Vec<(i32, Duration)>,
    on_top: bool,
    disappear: bool,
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
}
thread_local! {static SIM: RefCell<Sim> = RefCell::new(Sim::default());}
fn observe(key: u16, up: bool, _: bool) -> Result<()> {
    SIM.with_borrow_mut(|s| {
        if let Some(lab) = s.lab.as_mut() {
            return lab.key(key, up);
        }
        if let Some(stage) = s.workshop.as_mut() {
            return stage.observe(key, up);
        }
        assert!(s.frames >= 5, "issued input before goal confirmation");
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
                assert!(s.on_top && s.x == 88, "collect before arrival");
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
                k if k == jump => (),
                keys::UP => {
                    assert!(s.held.contains(&jump));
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
        if let Some(lab) = s.lab.as_mut() {
            return lab.frame(region);
        }
        if let Some(stage) = s.workshop.as_mut() {
            return stage.frame(region);
        }
        s.frames += 1;
        ensure!(s.frames <= 120, "fixture did not finish");
        if let Some(slow) = &mut s.slow {
            if slow.update_at == s.frames {
                slow.update_at = 0;
                s.x += 14;
            }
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
        .then_some((88, 32));
        let im = map((s.x, y), goal);
        if let Some(r) = region {
            assert_eq!(r, [0, 0, 220, 150]);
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
    for scenario in 0..3 {
        let cancel = Arc::new(AtomicBool::new(false));
        SIM.with_borrow_mut(|s| {
            *s = Sim {
                x: 60,
                disappear: scenario == 1,
                cancel: (scenario == 2).then_some(cancel.clone()),
                ..Default::default()
            }
        });
        let mut worker = Worker {
            tasks: Tasks {
                book: Default::default(),
                commands: std::sync::mpsc::channel().0,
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
            escape: crate::hook::escape_epoch(),
            state: Default::default(),
            vision: Default::default(),
            roi: None,
            last_preview: None,
            step_px: None,
            target: None,
        };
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
            }
        });
    }
    for (ignore, late, expected_ms) in [
        (0, true, &[55, 55][..]),
        (1, false, &[55, 83, 83]),
        (2, true, &[55, 83, 120, 120]),
        (usize::MAX, false, &[55, 83, 120]),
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
        let mut worker = Worker {
            tasks: Tasks {
                book: Default::default(),
                commands: std::sync::mpsc::channel().0,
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
            escape: crate::hook::escape_epoch(),
            state: Default::default(),
            vision: Default::default(),
            roi: None,
            last_preview: None,
            step_px: None,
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
    }
    series::exercise();
    crate::logging::flush_navigation();
    keys::OBSERVER.with_borrow_mut(|v| *v = None);
}

#[test]
fn changing_background_does_not_invent_workshop_connections() {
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
        }
    }
    for y in 100..125 {
        im[(248, y)] = Rgba([8, 11, 12, 255]);
    }
    for (x, y, player) in [(241, 60, true), (269, 111, false)] {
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
            assert!(!landing.ready(true, t));
        }
        // One pixel of reverse noise may occur at the endpoint.
        for (ms, dy, ready) in [
            (440, 5, false),
            (480, 4, false),
            (520, 5, false),
            (560, 5, true),
        ] {
            landing.observe(80 + direction * dy, rising, at(ms));
            assert_eq!(landing.ready(true, at(ms)), ready);
        }
        landing.observe(80 + direction * 6, rising, at(600));
        assert!(!landing.ready(true, at(600)));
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
