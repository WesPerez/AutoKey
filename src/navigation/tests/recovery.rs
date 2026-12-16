use super::*;
use plan::{Rope, Shelf};

// Run 56: the left approach to 48 stalled at 49. Replanning from
// 53 must not open the same blocked segment on the way to the lift.
#[test]
fn logged_workshop_retries_direct_rope_then_commits_to_reachable_lift() {
    let mut s = sample();
    s.frame = [11, 102, 277, 117];
    s.player = Some((53, 94));
    s.goal = Some((55, 71));
    s.terrain = plan::Terrain {
        dark: true,
        anchored: true,
        shelves: [
            (105, 134, 27),
            (51, 99, 37),
            (146, 173, 40),
            (36, 96, 54),
            (124, 173, 56),
            (184, 248, 53),
            (36, 95, 72),
            (106, 184, 74),
            (201, 247, 74),
            (4, 271, 95),
        ]
        .into_iter()
        .map(|(l, r, y)| Shelf { l, r, y })
        .collect(),
        ropes: [
            (61, 1, 3, 80),
            (83, 3, 6, 63),
            (52, 6, 9, 71),
            (124, 7, 9, 55),
            (166, 4, 7, 74),
            (192, 5, 9, 65),
            (228, 8, 9, 45),
        ]
        .into_iter()
        .map(|(x, upper, lower, score)| Rope {
            x,
            upper,
            lower,
            score,
        })
        .collect(),
    };
    let options = Options {
        rope: Some(97),
        ..Default::default()
    };
    let grab = Move {
        action: Action::Climb,
        to: (52, 72),
    };
    let blocked = Move {
        action: Action::Walk(keys::LEFT),
        to: (49, 94),
    };
    for score in [71, 55] {
        s.terrain.ropes[2].score = score;
        assert_eq!(
            s.plan_with_jump(&[grab], true, options.rope).unwrap()[0],
            grab
        );
    }
    let mut corridor = Corridor::default();
    for x in [49, 50, 52, 53, 54, 55] {
        s.player = Some((x, 94));
        let path = corridor.route(&s, &[grab, grab, blocked], options).unwrap();
        let expected = if x < 54 {
            Action::Walk(keys::RIGHT)
        } else {
            Action::Lift(97)
        };
        assert_eq!(path[0].action, expected, "x={x} {path:?}");
        assert_eq!(path[0].to.0, if x < 54 { 55 } else { x });
    }
    s.player = Some((55, 37));
    assert_eq!(
        s.plan_with_jump(&[grab, grab, blocked], true, options.rope)
            .unwrap()[0]
            .action,
        Action::JumpDown
    );
}

#[test]
fn local_turns_survive_multiple_pulses_and_different_entrances() {
    let mut m = Motion::default();
    let start = Instant::now();
    for (i, (from, to, dest)) in [
        (49, 50, 55),
        (50, 52, 55),
        (52, 53, 55),
        (53, 52, 48),
        (52, 55, 55),
        (55, 53, 48),
    ]
    .into_iter()
    .enumerate()
    {
        let action = Action::Walk(if dest == 48 { keys::LEFT } else { keys::RIGHT });
        m.released(
            Move {
                action,
                to: (dest, 95),
            },
            (from, 94),
            95,
            start,
        );
        assert_eq!(m.observe((to, 94), true, start), Feedback::Wait);
        assert_eq!(
            m.observe((to, 94), true, start + Duration::from_millis(170)),
            if i == 5 {
                Feedback::Oscillating
            } else {
                Feedback::Ready
            }
        );
    }
}

fn layers() -> Scene {
    let mut s = sample();
    s.terrain.dark = true;
    s.terrain.shelves = (0..4)
        .map(|i| Shelf {
            l: 16,
            r: 180,
            y: 30 + 17 * i,
        })
        .collect();
    s.terrain.ropes = (0..3)
        .map(|i| Rope {
            x: 48,
            upper: i,
            lower: i + 1,
            score: 90,
        })
        .collect();
    s.player = Some((48, 30));
    s.goal = Some((48, 81));
    s
}

#[test]
fn next_target_requires_a_change_or_two_clear_absences() {
    let mut scene = sample();
    let old = scene.goal.unwrap();
    let mut absent = 0;
    for _ in 0..5 {
        assert!(!tracking::next_target(old, Some(&scene), &mut absent));
    }
    scene.goal = None;
    scene.player = Some(old);
    for _ in 0..5 {
        assert!(!tracking::next_target(old, Some(&scene), &mut absent));
    }
    scene.player = Some((60, 112));
    assert!(!tracking::next_target(old, Some(&scene), &mut absent));
    assert!(!tracking::next_target(old, None, &mut absent));
    assert!(!tracking::next_target(old, Some(&scene), &mut absent));
    assert!(tracking::next_target(old, Some(&scene), &mut absent));
    scene.goal = Some((140, 32));
    assert!(tracking::next_target(old, Some(&scene), &mut absent));
}

#[test]
fn logged_ledge_prefers_safe_drop_instead_of_walking_off() {
    let mut s = layers();
    s.terrain.shelves = vec![
        Shelf {
            l: 184,
            r: 248,
            y: 53,
        },
        Shelf {
            l: 106,
            r: 184,
            y: 74,
        },
        Shelf {
            l: 201,
            r: 247,
            y: 74,
        },
        Shelf {
            l: 4,
            r: 271,
            y: 95,
        },
    ];
    s.terrain.ropes.clear();
    s.goal = Some((228, 51));
    for x in [166, 181, 182] {
        s.player = Some((x, 75));
        let path = s.plan_with_jump(&[], true, Some(97)).unwrap();
        let down = path.iter().find(|m| !m.walking()).unwrap();
        assert_eq!(down.action, Action::JumpDown, "{path:?}");
        assert!(down.to.0 <= 181);
        if x == 182 {
            assert_eq!(path[0].action, Action::Walk(keys::LEFT));
            let mut motion = Motion::default();
            for ms in [20, 30, 55] {
                let now = Instant::now();
                let tap = motion.tap(path[0], (x, 75), Options::default(), true);
                assert_eq!(tap, ms);
                motion.released(path[0], (x, 75), tap, now);
                assert_eq!(motion.observe((x, 75), true, now), Feedback::Wait);
                motion.observe((x, 75), true, now + Duration::from_millis(180));
            }
        }
    }
}

#[test]
fn jump_down_stops_at_nearest_support_and_keeps_rope_alternatives() {
    let mut s = layers();
    let path = s.route().unwrap();
    assert_eq!(path.len(), 3);
    assert!(path.iter().all(|m| m.action == Action::JumpDown));
    assert_eq!(path[0].to, (48, 47));
    let fallback = s.plan(&path[..1]).unwrap();
    assert_eq!(fallback[0].action, Action::Descend);
    assert_eq!(fallback[1].action, Action::JumpDown);
    assert!(s
        .plan_with_jump(&[], false, None)
        .unwrap()
        .iter()
        .all(|m| m.action == Action::Descend));
    s.terrain.ropes.clear();
    assert!(s.plan_with_jump(&[], false, None).is_none());
    s.terrain.shelves[1].l = 47;
    let action = s.route().unwrap()[0];
    assert!(action.walking(), "unsafe entrance {action:?}");
    s.terrain.shelves[1].l = 16;
    s.player = Some((17, 30));
    assert!(s.route().unwrap()[0].walking());
}

#[test]
fn failed_lift_then_failed_rope_selects_a_third_entrance() {
    let mut s = layers();
    s.player = Some((46, 81));
    s.goal = Some((48, 30));
    s.terrain.ropes.push(Rope {
        x: 102,
        upper: 2,
        lower: 3,
        score: 94,
    });
    let a = s.plan_with_jump(&[], true, Some(82)).unwrap();
    assert_eq!(a[0].action, Action::Lift(82));
    let b = s.plan_with_jump(&[a[0]], true, Some(82)).unwrap();
    assert_eq!(b[0].action, Action::Climb);
    let c = s.plan_with_jump(&[a[0], b[0]], true, Some(82)).unwrap();
    assert_eq!(c[0].to, (102, 81));
    s.terrain.ropes.pop();
    assert_eq!(
        s.plan(&[b[0]]).unwrap()[0],
        b[0],
        "retain two pixel tolerance"
    );
}

#[test]
fn reject_blocked_direction_and_replan_from_actual_floor() {
    let mut s = layers();
    s.player = Some((119, 81));
    s.goal = Some((48, 30));
    s.terrain.ropes.push(Rope {
        x: 145,
        upper: 2,
        lower: 3,
        score: 96,
    });
    let failed = Move {
        action: Action::Walk(keys::LEFT),
        to: (119, 81),
    };
    assert_eq!(
        s.plan(&[failed]).unwrap()[0].action,
        Action::Walk(keys::RIGHT)
    );
    s.goal = Some((35, 81));
    assert!(s.plan(&[failed]).is_none());
    s.goal = Some((119, 64));
    s.player = Some((119, 30));
    let mut cache = Corridor::default();
    let planned = cache.route(&s, &[], Options::default()).unwrap();
    assert_eq!(planned[0].action, Action::JumpDown);
    s.player = Some((119, 81));
    let alternative = cache.route(&s, &planned[..1], Options::default()).unwrap();
    assert!(alternative.iter().any(|m| m.action == Action::Climb));
}

#[test]
fn coast_delay_braking_and_oscillation() {
    let start = Instant::now();
    let mut motion = Motion::default();
    let approach = Move {
        action: Action::Walk(keys::LEFT),
        to: (48, 81),
    };
    let at = |ms| start + Duration::from_millis(ms);
    motion.released(approach, (55, 81), 55, start);
    for (ms, x) in [
        (40, 55),
        (95, 55),
        (140, 50),
        (190, 49),
        (235, 46),
        (280, 46),
    ] {
        assert_eq!(motion.observe((x, 81), true, at(ms)), Feedback::Wait);
    }
    assert_eq!(motion.observe((46, 81), true, at(330)), Feedback::Ready);
    let near = motion.tap(approach, (53, 81), Options::default(), true);
    let far = motion.tap(approach, (95, 81), Options::default(), true);
    assert!(near < far && near >= 20);
    for (i, (x, end, key)) in [
        (44, 52, keys::RIGHT),
        (52, 44, keys::LEFT),
        (44, 52, keys::RIGHT),
    ]
    .into_iter()
    .enumerate()
    {
        motion.released(
            Move {
                action: Action::Walk(key),
                ..approach
            },
            (x, 81),
            20,
            start,
        );
        assert_eq!(motion.observe((end, 81), true, at(50)), Feedback::Wait);
        assert_eq!(
            motion.observe((end, 81), true, at(145)),
            if i == 2 {
                Feedback::Oscillating
            } else {
                Feedback::Ready
            }
        );
    }
}

#[test]
fn route_reuse_expires_at_an_entrance_or_when_terrain_changes() {
    let mut s = layers();
    s.player = Some((120, 81));
    s.goal = Some((48, 30));
    let mut cache = Corridor::default();
    let first = cache.route(&s, &[], Options::default()).unwrap();
    s.player = Some((100, 81));
    assert_eq!(cache.route(&s, &[], Options::default()).unwrap(), first);
    s.player = Some((50, 81));
    assert_eq!(
        cache.route(&s, &[], Options::default()).unwrap()[0].action,
        Action::Climb
    );
    s.terrain.ropes.clear();
    assert!(cache.route(&s, &[], Options::default()).is_none());
}

#[test]
#[ignore = "measure the horizontal planning path separately from capture"]
fn measure_route_reuse() {
    let mut s = layers();
    s.player = Some((120, 81));
    s.goal = Some((48, 30));
    let mut cache = Corridor::default();
    let start = Instant::now();
    for i in 0..2000 {
        s.player = Some((120 - i % 60, 81));
        std::hint::black_box(s.route().unwrap());
    }
    let fresh = start.elapsed();
    let start = Instant::now();
    for i in 0..2000 {
        s.player = Some((120 - i % 60, 81));
        std::hint::black_box(cache.route(&s, &[], Options::default()).unwrap());
    }
    println!("2000 plans fresh={fresh:?} reuse={:?}", start.elapsed());
}
