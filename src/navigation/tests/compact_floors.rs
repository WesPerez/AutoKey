use super::*;

fn verify_route(scene: &Scene) {
    let (p, q) = scene.pair().unwrap();
    let map = &scene.terrain;
    assert!(map.on(p).is_some() && map.on(q).is_some(), "{scene:?}");
    assert_ne!(map.on(p), map.on(q));
    assert!(map.anchored && map.dark && map.ropes.is_empty());
    let path = scene.plan_with_jump(&[], true, Some(97)).unwrap();
    println!("from={p:?} goal={q:?} route={path:?}");
    assert_eq!(path[0].action, Action::Walk(keys::RIGHT));
    assert!(path.iter().any(|m| m.action == Action::Lift(97)));
    assert_eq!(map.on(path.last().unwrap().to), map.on(q));
    assert!(scene.plan_with_jump(&[], true, None).is_none());
}

#[test]
#[ignore = "local NAV_BLUE_FLOOR screenshot"]
fn original_and_logged_markers() {
    let image = image::open(std::env::var_os("NAV_BLUE_FLOOR").unwrap())
        .unwrap()
        .into_rgba8();
    let mut v = Vision::default();
    let s = v.read(&image).unwrap();
    println!("original={s:?}");
    assert!(s.goal.is_none() && !s.ambiguous);
    let [x, y, w, h] = s.frame;
    let (px, py) = s.player.unwrap();
    assert!((px + x as i32 - 45).abs() <= 1 && (py + y as i32 - 75).abs() <= 1);
    let mut crop = image::imageops::crop_imm(&image, x, y, w, h).to_image();
    assert_eq!(v.read(&crop).unwrap().player, s.player);
    // The supplied image was captured after collection. Clear only the old
    // marker and reconstruct the two positions from the earlier log.
    for u in px - 5..=px + 5 {
        for j in py - 5..=py + 5 {
            crop[(u as u32, j as u32)] = BG;
        }
    }
    let background = crop.clone();
    recovery::compact_markers(&mut crop, (10, 81), (68, 68));
    let both = v.read(&crop).unwrap();
    println!("logged={both:?}");
    assert_eq!(both.pair(), Some(((10, 81), (68, 68))));
    verify_route(&both);
    assert!(s.terrain.on((px, py)).is_some());
    assert!(s.terrain.consistent_with(&both.terrain));
    for scale in [100, 125, 150, 200] {
        let size = |d| (d * scale + 50u32) / 100u32;
        let mut page = RgbaImage::from_pixel(800, 480, BG);
        let enlarged = image::imageops::resize(
            &crop,
            size(w),
            size(h),
            image::imageops::FilterType::Triangle,
        );
        image::imageops::replace(&mut page, &enlarged, 8, 68);
        let mut vision = Vision::default();
        let seen = vision.read(&page).unwrap();
        println!("{scale}% frame={:?} markers={:?}", seen.frame, seen.pair());
        verify_route(&seen);
        let [x, y, w, h] = seen.frame;
        let local = image::imageops::crop_imm(&page, x, y, w, h).to_image();
        let again = vision.read(&local).unwrap();
        assert_eq!(again.pair(), seen.pair());
        assert_eq!(again.terrain, seen.terrain);
    }
    let mut missing = vec![];
    for p in (10..=29)
        .map(|x| (x, 81))
        .chain((52..=81).rev().map(|y| (24, y)))
        .chain((24..=30).map(|x| (x, 52)))
        .chain((52..=69).map(|y| (30, y)))
        .chain((30..=68).map(|x| (x, 69)))
    {
        let mut im = background.clone();
        recovery::compact_markers(&mut im, p, (68, 68));
        let scene = v.read(&im).unwrap();
        if scene.player != Some(p) || !scene.terrain.consistent_with(&s.terrain) {
            missing.push(p);
        }
    }
    assert!(missing.is_empty(), "lost registration at {missing:?}");
    for p in [
        (173, 39),
        (59, 53),
        (144, 52),
        (85, 63),
        (166, 69),
        (10, 81),
        (118, 45),
        (156, 57),
    ] {
        let mut im = background.clone();
        recovery::compact_markers(&mut im, p, (68, 68));
        let seen = v.read(&im).unwrap();
        if seen.player != Some(p) || !seen.terrain.consistent_with(&s.terrain) {
            missing.push(p);
        }
    }
    assert!(missing.is_empty(), "crossing short ledges {missing:?}");
}

pub(super) fn scene_image(p: Point, q: Point) -> RgbaImage {
    let mut im = frame(189, 95);
    for u in 3..=185 {
        im[(u, 87)] = Rgba([68, 119, 136, 255]);
        im[(u, 88)] = Rgba([51, 34, 17, 255]);
    }
    paint_portals(&mut im, &[(6, 81), (181, 81), (173, 33)]);
    for (left, right, y) in [
        (166, 180, 39),
        (89, 125, 51),
        (137, 161, 52),
        (51, 74, 53),
        (17, 44, 58),
        (76, 97, 63),
        (110, 156, 63),
        (158, 174, 69),
        (89, 150, 74),
        (20, 82, 75),
    ] {
        for x in left..=right {
            im[(x, y)] = Rgba([136, 102, 85, 255]);
        }
    }
    recovery::compact_markers(&mut im, p, q);
    im
}

#[test]
fn collection_requires_the_landing_band_even_when_the_route_is_empty() {
    let mut scene = Vision::default()
        .read(&scene_image((132, 58), (134, 67)))
        .unwrap();
    let goal = scene.goal.unwrap();
    for y in 63..=71 {
        let at = (132, y);
        scene.player = Some(at);
        assert!(scene.plan(&[]).unwrap().is_empty());
        assert_eq!(scene.terrain.at_target(at, goal), y >= 65);
        assert!(!scene.terrain.at_target((130, y), goal));
    }
}

#[test]
fn blue_floor_detects_support_without_joining_gaps_or_inventing_ropes() {
    let mut v = Vision::default();
    let image = scene_image((10, 81), (68, 68));
    let s = v.read(&image).unwrap();
    verify_route(&s);
    for p in [
        (180, 34),
        (105, 45),
        (153, 46),
        (35, 52),
        (87, 57),
        (157, 57),
        (166, 63),
        (58, 69),
        (97, 68),
        (159, 81),
    ] {
        assert!(s.terrain.on(p).is_some(), "unsupported {p:?}");
    }
    assert!(s.terrain.on((85, 69)).is_none());
    for (l, r, top, bottom) in [(2, 186, 86, 89), (166, 180, 27, 39), (19, 83, 74, 77)] {
        let mut missing = image.clone();
        for x in l..=r {
            for y in top..=bottom {
                missing[(x, y)] = BG;
            }
        }
        assert!(!v.read(&missing).unwrap().terrain.anchored);
    }
    let mut masked = image;
    masked[(26, 87)].0[3] = 0;
    assert!(v.read(&masked).is_none());
}

#[test]
fn compact_drop_keeps_a_marker_overlapping_split_floor_in_the_route() {
    let image = scene_image((117, 45), (87, 80));
    for (w, h) in [(189, 95), (236, 119), (378, 190)] {
        let scaled = image::imageops::resize(&image, w, h, image::imageops::FilterType::Triangle);
        let mut scene = Vision::default().read(&scaled).unwrap();
        let x = |v| (v * w as i32 + 94) / 189;
        let shelves = &scene.terrain.shelves;
        let upper = shelves[scene.terrain.on(scene.player.unwrap()).unwrap()].y;
        let middle = shelves[scene.terrain.on((x(90), x(57))).unwrap()].y;
        for start in [102, 103, 104, 105, 117] {
            scene.player = Some((x(start), upper));
            for rope in [None, Some(97)] {
                let path = scene.plan_with_jump(&[], true, rope).unwrap();
                let mut at = scene.player.unwrap();
                for step in &path {
                    if matches!(step.action, Action::JumpDown | Action::Edge(_)) {
                        assert!(
                            !(at.1 < middle && step.to.1 > middle),
                            "{w} {start} {path:?}"
                        );
                        let landing = shelves[scene.terrain.on(step.to).unwrap()];
                        assert!(landing.safe(step.to.0), "{path:?}");
                    }
                    at = step.to;
                }
                assert!(scene.terrain.at_target(at, scene.goal.unwrap()), "{path:?}");
            }
        }
        let split = (x(103), middle);
        scene.player = Some((split.0, upper + 6));
        assert!(scene.preview_path(&[]).is_none());
        assert!(scene.terrain.footing(split).is_none());
        assert!(!scene.terrain.at_target(split, split));
    }
}

fn paint_portals(im: &mut RgbaImage, centres: &[(u32, u32)]) {
    for &(cx, cy) in centres {
        for u in cx - 3..=cx + 3 {
            for v in cy - 3..=cy + 3 {
                im[(u, v)] = Rgba([109, 222, 8, 255]);
            }
        }
    }
}

pub(super) fn short_image(p: Point) -> RgbaImage {
    let mut im = frame(189, 77);
    paint_portals(&mut im, &[(7, 62), (183, 62)]);
    for x in 3..=185 {
        im[(x, 69)] = Rgba([68, 51, 51, 255]);
        im[(x, 70)] = Rgba([0, 0, 0, 255]);
    }
    for (left, right, y) in [
        (53, 68, 33),
        (97, 129, 33),
        (18, 45, 39),
        (80, 142, 43),
        (157, 174, 44),
        (52, 68, 45),
        (26, 61, 56),
        (71, 133, 56),
        (144, 172, 56),
    ] {
        for x in left..=right {
            im[(x, y)] = Rgba([136, 102, 85, 255]);
        }
    }
    recovery::compact_markers(&mut im, p, (168, 37));
    im
}

#[test]
fn short_map_uses_the_floor_and_requires_independent_landmarks() {
    let mut v = Vision::default();
    let mut im = short_image((47, 50));
    let scene = v.read(&im).unwrap();
    verify_short(&scene);
    assert_eq!(
        scene.plan_with_jump(&[], true, Some(97)).unwrap()[0].action,
        Action::JumpDown
    );
    assert!(scene.terrain.on((103, 50)).is_some());
    assert!(scene.terrain.on((66, 50)).is_none());
    assert!(scene.terrain.on((164, 63)).is_some());
    assert!(v.read(&short_image((7, 63))).unwrap().terrain.anchored);
    for x in 179..=186 {
        for y in 58..=66 {
            im[(x, y)] = BG;
        }
    }
    assert!(!v.read(&im).unwrap().terrain.anchored);
}

#[test]
fn gray_floor_routes_directly_and_rejects_missing_endpoints() {
    let mut im = frame(192, 95);
    paint_portals(&mut im, &[(6, 79), (184, 59), (110, 37)]);
    for x in 3..=188 {
        im[(x, 86)] = Rgba([85, 85, 85, 255]);
    }
    for (l, r, y) in [
        (101, 121, 43),
        (41, 68, 56),
        (82, 110, 58),
        (120, 163, 61),
        (33, 68, 66),
        (170, 187, 66),
        (92, 112, 68),
        (20, 63, 76),
        (120, 163, 76),
        (68, 96, 77),
    ] {
        for x in [l, r] {
            im[(x, y)] = Rgba([85, 68, 119, 255]);
        }
    }
    recovery::compact_markers(&mut im, (88, 80), (113, 79));
    let mut v = Vision::default();
    let scene = v.read(&im).unwrap();
    assert!(scene.terrain.anchored);
    let path = scene.plan(&[]).unwrap();
    assert_eq!(path.len(), 1);
    assert_eq!(path[0].action, Action::Walk(keys::RIGHT));
    im[(41, 56)] = BG;
    assert!(!v.read(&im).unwrap().terrain.anchored);
}

#[test]
fn small_diamond_requires_both_an_outline_and_confirmed_landmarks() {
    let mut im = scene_image((35, 69), (68, 68));
    for x in 63..=73 {
        for y in 63..=73 {
            im[(x, y)] = BG;
        }
    }
    let mut vision = Vision::default();
    let diamond = |image: &mut RgbaImage| {
        for (y, width) in [2, 4, 6, 4, 2, 2].into_iter().enumerate() {
            for x in 68 - width / 2..68 + width / 2 {
                image[(x, y as u32 + 65)] = Rgba([227, 103, 255, 255]);
            }
        }
    };
    diamond(&mut im);
    assert!(vision.read(&im).unwrap().goal.is_none());
    for a in -6i32..=6 {
        for b in -6i32..=6 {
            if (5..=6).contains(&(a.abs() + b.abs())) {
                im[((68 + a) as u32, (68 + b) as u32)] = Rgba([176, 170, 177, 255]);
            }
        }
    }
    diamond(&mut im);
    let visible = vision.read(&im).unwrap();
    assert_eq!(visible.goal, Some((68, 68)));
    for x in 3..=185 {
        im[(x, 87)] = BG;
    }
    let unregistered = vision.read(&im).unwrap();
    assert!(!unregistered.terrain.anchored && unregistered.goal.is_none());
}

#[test]
fn resized_overlap_is_only_for_a_recent_approach_on_the_same_platform() {
    let im = scene_image((35, 69), (68, 68));
    let scaled = image::imageops::resize(&im, 236, 119, image::imageops::FilterType::Triangle);
    let s = Vision::default().read(&scaled).unwrap();
    let (_, q) = s.pair().unwrap();
    assert_eq!(s.terrain.marker_overlap, 10);
    let now = Instant::now();
    for (dx, dy, allowed) in [(9, 1, true), (11, 1, false), (9, 9, false)] {
        let mut test = s.clone();
        let at = (q.0 - dx, q.1 + dy);
        let mut tracker = tracking::Target::begin(&s, q, (at.0 - 2, at.1)).unwrap();
        test.player = Some(at);
        test.goal = None;
        let mut absent = 0;
        assert!(!tracking::next_target(q, Some(&test), &mut absent));
        assert_eq!(
            tracking::next_target(q, Some(&test), &mut absent),
            dx > 10 || dy > 10
        );
        tracker.observe(&mut test, now);
        assert_eq!(test.tracked, allowed);
        if allowed {
            assert!(!test.plan(&[]).unwrap().is_empty());
        }
    }
}

#[test]
#[ignore = "original NAV_BLUE_GOAL and NAV_GRAY_GOAL marker pixels"]
fn actual_markers_remain_trackable_through_scaled_approaches() {
    for name in ["NAV_BLUE_GOAL", "NAV_GRAY_GOAL"] {
        let original = image::open(std::env::var_os(name).unwrap())
            .unwrap()
            .into_rgba8();
        let first = Vision::default().read(&original).unwrap();
        let ((px, py), q) = first.pair().unwrap();
        let [x, y, w, h] = first.frame;
        let crop = image::imageops::crop_imm(&original, x, y, w, h).to_image();
        let mut background = crop.clone();
        let mut pixels = Vec::new();
        for a in -5..=5 {
            for b in -5..=5 {
                if a * a + b * b <= 30 {
                    let i = ((px + a) as u32, (py + b) as u32);
                    pixels.push((a, b, crop[i]));
                    background[i] = BG;
                }
            }
        }
        for scale in [100, 110, 120, 125, 130, 133, 140, 150, 160, 175, 190, 200] {
            let size = |d: u32| (d * scale + 50) / 100;
            let resize = |im: &RgbaImage| {
                image::imageops::resize(im, size(w), size(h), image::imageops::FilterType::Triangle)
            };
            let mut v = Vision::default();
            let initial = v.read(&resize(&crop)).unwrap();
            let (p, goal) = initial.pair().unwrap();
            let mut tracker = tracking::Target::begin(&initial, goal, p).unwrap();
            let start = Instant::now();
            for dx in (0..=23).rev() {
                let mut img = background.clone();
                for &(a, b, c) in &pixels {
                    img[((q.0 - dx + a) as u32, (q.1 + 1 + b) as u32)] = c;
                }
                let mut scene = v.read(&resize(&img)).unwrap();
                tracker.observe(
                    &mut scene,
                    start + Duration::from_millis((23 - dx) as u64 * 60),
                );
                assert!(
                    scene.terrain.anchored && scene.pair().is_some_and(|(_, b)| near(goal, b)),
                    "{name} {scale}% dx={dx} {scene:?}"
                );
                if dx == 0 {
                    assert!(scene.tracked && scene.plan(&[]).unwrap().is_empty());
                }
            }
        }
    }
}

fn verify_short(scene: &Scene) {
    let (p, q) = scene.pair().unwrap();
    assert!(
        scene.terrain.anchored && scene.terrain.ropes.is_empty(),
        "{scene:?}"
    );
    assert!(scene.terrain.on(p).is_some() && scene.terrain.on(q).is_some());
    let route = scene.plan_with_jump(&[], true, Some(97)).unwrap();
    println!("short {p:?} -> {q:?} route={route:?}");
    assert!(route.iter().any(|m| m.action == Action::Lift(97)));
    assert_eq!(
        scene.terrain.on(route.last().unwrap().to),
        scene.terrain.on(q)
    );
}

#[test]
#[ignore = "local NAV_SHORT_IDLE screenshot"]
fn short_map_with_logged_markers() {
    let image = image::open(std::env::var_os("NAV_SHORT_IDLE").unwrap())
        .unwrap()
        .into_rgba8();
    let mut v = Vision::default();
    let s = v.read(&image).unwrap();
    let [x, y, w, h] = s.frame;
    let (px, py) = s.player.unwrap();
    let mut crop = image::imageops::crop_imm(&image, x, y, w, h).to_image();
    for u in px - 5..=px + 5 {
        for j in py - 5..=py + 5 {
            crop[(u as u32, j as u32)] = BG;
        }
    }
    let mut lost = Vec::new();
    for p in (50..=63)
        .map(|y| (47, y))
        .chain((47..=166).map(|x| (x, 63)))
        .chain((38..=63).rev().map(|y| (166, y)))
    {
        let mut im = crop.clone();
        recovery::compact_markers(&mut im, p, (168, 37));
        let scene = v.read(&im).unwrap();
        if scene.player != Some(p) || !scene.terrain.consistent_with(&s.terrain) {
            lost.push(p);
        }
    }
    assert!(lost.is_empty(), "lost short map at {lost:?}");
    recovery::compact_markers(&mut crop, (47, 50), (168, 37));
    for scale in [100, 125, 150, 200] {
        let size = |d| (d * scale + 50u32) / 100u32;
        let resized = image::imageops::resize(
            &crop,
            size(w),
            size(h),
            image::imageops::FilterType::Triangle,
        );
        let scene = Vision::default().read(&resized).unwrap();
        if scale == 100 {
            assert_eq!(scene.pair(), Some(((47, 50), (168, 37))));
            assert!(scene.terrain.consistent_with(&s.terrain));
        }
        verify_short(&scene);
    }
}

#[test]
#[ignore = "four additional original compact maps"]
fn alternate_backgrounds_and_visible_targets() {
    for (name, expected) in [
        ("NAV_BLUE_GOAL", Some(((21, 52), (146, 67)))),
        ("NAV_BLUE_IDLE", None),
        ("NAV_SHORT_IDLE", None),
        ("NAV_GRAY_GOAL", Some(((88, 80), (113, 79)))),
    ] {
        let original = image::open(std::env::var_os(name).unwrap())
            .unwrap()
            .into_rgba8();
        for scale in [100, 125, 150, 200] {
            let size = |v: u32| (v * scale + 50) / 100;
            let image = image::imageops::resize(
                &original,
                size(original.width()),
                size(original.height()),
                image::imageops::FilterType::Triangle,
            );
            let mut vision = Vision::default();
            let scene = vision.read(&image).unwrap();
            let route = scene.plan_with_jump(&[], true, Some(97));
            println!(
                "Other {name} {scale}% {:?} {:?} anchored={} route={route:?}",
                scene.frame,
                scene.pair(),
                scene.terrain.anchored
            );
            assert!(scene.terrain.anchored && !scene.ambiguous, "{scene:?}");
            assert!(scene.terrain.on(scene.player.unwrap()).is_some());
            let [x, y, w, h] = scene.frame;
            let local = image::imageops::crop_imm(&image, x, y, w, h).to_image();
            let again = vision.read(&local).unwrap();
            assert_eq!(again.terrain, scene.terrain);
            assert_eq!(again.pair(), scene.pair());
            if scale == 100 {
                assert_eq!(scene.pair(), expected);
            }
            match name {
                "NAV_BLUE_IDLE" | "NAV_SHORT_IDLE" => {
                    assert!(scene.goal.is_none() && route.is_none())
                }
                "NAV_GRAY_GOAL" => {
                    let path = route.unwrap();
                    assert_eq!(path.len(), 1);
                    assert_eq!(path[0].action, Action::Walk(keys::RIGHT));
                }
                _ => {
                    let path = route.unwrap();
                    assert!(path.iter().any(|m| m.action == Action::Lift(97)));
                    assert_eq!(
                        scene.terrain.on(path.last().unwrap().to),
                        scene.terrain.on(scene.goal.unwrap())
                    );
                }
            }
        }
    }
}
