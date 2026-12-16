use super::*;

const EXAMPLES: [(Point, Option<Point>); 8] = [
    ((241, 69), Some((269, 120))),
    ((209, 215), Some((273, 291))),
    ((88, 126), None),
    ((160, 179), None),
    ((250, 266), None),
    ((200, 294), None),
    ((196, 268), Some((224, 296))),
    ((245, 238), Some((226, 293))),
];
pub(in crate::navigation) fn photo(n: usize) -> RgbaImage {
    image::open(std::env::var_os(format!("MAP_{}", n + 1)).unwrap())
        .unwrap()
        .into_rgba8()
}
fn local(s: &Scene, (x, y): Point) -> Point {
    (x - s.frame[0] as i32, y - s.frame[1] as i32)
}
#[test]
#[ignore = "eight user-supplied MAP_1 through MAP_8 PNGs"]
fn originals() {
    let mut failed = vec![];
    for (i, (p, q)) in EXAMPLES.into_iter().enumerate() {
        let im = photo(i);
        let mut vision = Vision::default();
        let Some(s) = vision.read(&im) else {
            println!("map={} NO BORDER or masked", i + 1);
            failed.push(i + 1);
            continue;
        };
        let point = local(&s, p);
        let goal = q.map(|v| local(&s, v));
        let path = s.preview_path(&[]);
        println!("map={} size={:?} frame={:?} player={:?} goal={:?} anchored={} shelves={} ropes={} path={path:?}", i+1,im.dimensions(),s.frame,s.player,s.goal,s.terrain.anchored,s.terrain.shelves.len(),s.terrain.ropes.len());
        let correct = !s.ambiguous
            && s.terrain.anchored
            && s.terrain.shelves.len() == 10
            && s.terrain.ropes.len() == 7
            && s.player
                .is_some_and(|v| (v.0 - point.0).abs() <= 1 && (v.1 - point.1).abs() <= 1)
            && s.goal == goal
            && path.is_some() == q.is_some();
        if !correct {
            failed.push(i + 1);
        }
        let [x, y, w, h] = s.frame;
        let roi = image::imageops::crop_imm(&im, x, y, w, h).to_image();
        let reread = vision.read(&roi).unwrap();
        assert_eq!(reread.frame, [0, 0, w, h]);
        assert_eq!(reread.pair(), s.pair());
        assert_eq!(reread.preview_path(&[]), path);
        assert!(arrows::Detector::default().read(&im).sequence.is_none());
    }
    assert!(failed.is_empty(), "mismatches {failed:?}");
}

#[test]
#[ignore = "use original marker pixels from MAP_1, MAP_2, MAP_7, MAP_8"]
fn last_approach() {
    for n in [0, 1, 6, 7] {
        let mut v = Vision::default();
        let original = photo(n);
        let first = v.read(&original).unwrap();
        let [x, y, w, h] = first.frame;
        let mut clean = image::imageops::crop_imm(&original, x, y, w, h).to_image();
        let (player, goal) = first.pair().unwrap();
        let before = clean.clone();
        for dx in -10i32..=10 {
            for dy in -10i32..=10 {
                if dx * dx + dy * dy <= 110 {
                    clean[((player.0 + dx) as u32, (player.1 + dy) as u32)] = BG;
                }
            }
        }
        let mut scene = v.read(&before).unwrap();
        scene.player = Some((goal.0 - 24, goal.1));
        let mut target = tracking::Target::begin(&scene, goal, scene.player.unwrap()).unwrap();
        let now = Instant::now();
        for (index, offset) in [21, 18, 15, 12, 9, 6, 4, 2, 0, 0].into_iter().enumerate() {
            let mut image = clean.clone();
            let p = (goal.0 - offset, goal.1);
            for dx in -10i32..=10 {
                for dy in -10i32..=10 {
                    if dx * dx + dy * dy <= 110 {
                        image[((p.0 + dx) as u32, (p.1 + dy) as u32)] =
                            before[((player.0 + dx) as u32, (player.1 + dy) as u32)];
                    }
                }
            }
            let mut scene = v.read(&image).unwrap();
            assert!(scene.terrain.anchored, "map {} at {offset}", n + 1);
            let raw = scene.goal;
            target.observe(&mut scene, now + Duration::from_millis(index as u64 * 120));
            let (observed, q) = scene.pair().unwrap_or_else(|| {
                panic!("map={} offset={offset} raw={raw:?} scene={scene:?}", n + 1)
            });
            assert!(near(observed, p) && near(q, goal));
            if offset <= 2 {
                assert!(scene.tracked && raw.is_none());
                assert!(scene.route().unwrap().is_empty());
            }
            if offset > 4 && scene.terrain.on(observed).is_some() {
                assert!(scene.route().is_none_or(|path| !path.is_empty()));
            }
        }
        println!("map={} approach=10 masked_arrival_ok=true", n + 1);
    }
}

#[test]
#[ignore = "read the nineteen originals as one sample batch without using the clipboard"]
fn mixed_sample_batch() {
    let paths = (1..=8)
        .map(|i| format!("MAP_{i}"))
        .chain((1..=11).map(|i| format!("ARROW_{i}")))
        .map(|name| std::env::var_os(name).unwrap().into())
        .collect();
    let state = Mutex::new(State::default());
    let result = samples::analyze(
        paths,
        &state,
        &AtomicBool::new(false),
        crate::hook::escape_epoch(),
    )
    .unwrap();
    println!("mixed_batch={result}");
    let mut state = state.lock();
    assert_eq!(state.prompts.len(), 19);
    assert_eq!(state.samples.len(), 8);
    assert!(state.prompts[..8].iter().all(|r| r.sequence.is_none()));
    assert!(state.prompts[8..].iter().all(|r| r.sequence.is_some()));
    assert_eq!(state.selected, Some(0));
    for (i, (p, q)) in EXAMPLES.into_iter().enumerate() {
        state.select_map(i);
        let scene = state.scene.as_ref().unwrap();
        assert!(near(scene.player.unwrap(), local(scene, p)));
        assert_eq!(scene.goal, q.map(|pt| local(scene, pt)));
        assert_eq!(
            state.preview.as_ref().unwrap().size,
            [scene.frame[2] as usize, scene.frame[3] as usize]
        );
        assert_eq!(state.selected, Some(i));
    }
    assert_eq!((state.steps, state.sent), (0, 0));
}

#[test]
#[ignore = "original workshop maps translated and scaled to the two observed sizes"]
fn resampled_maps() {
    let mut failed = vec![];
    let mut cases = 0;
    for (n, (p, q)) in EXAMPLES.into_iter().enumerate() {
        let original = photo(n);
        let [x, y, w, h] = Vision::default().read(&original).unwrap().frame;
        for width in [277, 330, 414, 518] {
            let height = (width * 175 + 207) / 414;
            let factor = width as f32 / w as f32;
            let new = image::imageops::resize(
                &original,
                (original.width() as f32 * factor).round() as u32,
                (original.height() as f32 * factor).round() as u32,
                image::imageops::FilterType::Triangle,
            );
            let mut page = RgbaImage::from_pixel(800, 480, BG);
            image::imageops::replace(&mut page, &new, 26, 12);
            mark(&mut page, (740, 233), false);
            mark(&mut page, (590, 34), true);
            let result = Vision::default().read(&page);
            let scaled = |(a, b): Point| {
                (
                    ((a - x as i32) as f32 * factor).round() as i32,
                    ((b - y as i32) as f32 * height as f32 / h as f32).round() as i32,
                )
            };
            cases += 1;
            if !result.as_ref().is_some_and(|s| {
                s.terrain.anchored
                    && !s.ambiguous
                    && s.player.is_some_and(|v| near(v, scaled(p)))
                    && match (s.goal, q) {
                        (Some(found), Some(goal)) => {
                            near(found, scaled(goal)) && s.preview_path(&[]).is_some()
                        }
                        (None, None) => true,
                        _ => false,
                    }
            }) {
                println!(
                    "resample=miss map={} width={width} result={result:?}",
                    n + 1
                );
                failed.push((n + 1, width));
            }
        }
    }
    println!("resample_cases={cases} failed={failed:?}");
    assert!(failed.is_empty());
}

pub(in crate::navigation) fn compressed(im: &RgbaImage, quality: u8) -> RgbaImage {
    let mut bytes = Vec::new();
    let rgb = image::DynamicImage::ImageRgba8(im.clone()).into_rgb8();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, quality)
        .encode_image(&rgb)
        .unwrap();
    image::load_from_memory(&bytes).unwrap().into_rgba8()
}

#[test]
#[ignore = "extra JPEG pass on originals, not the normal live capture format"]
fn jpeg_maps() {
    let mut failed = vec![];
    for (n, (p, q)) in EXAMPLES.into_iter().enumerate() {
        let original = photo(n);
        for quality in [90, 75] {
            let im = compressed(&original, quality);
            let result = Vision::default().read(&im);
            if !result.as_ref().is_some_and(|s| {
                s.terrain.anchored
                    && !s.ambiguous
                    && s.player.is_some_and(|v| near(v, local(s, p)))
                    && match (s.goal, q) {
                        (Some(found), Some(goal)) => {
                            near(found, local(s, goal)) && s.preview_path(&[]).is_some()
                        }
                        (None, None) => true,
                        _ => false,
                    }
            }) {
                println!(
                    "jpeg_map_miss={} quality={quality} result={:?}",
                    n + 1,
                    result.map(|s| (s.frame, s.player, s.goal, s.ambiguous, s.terrain.anchored))
                );
                failed.push((n + 1, quality));
            }
        }
    }
    println!("jpeg_maps=16 failed={failed:?}");
    assert!(failed.is_empty());
}

#[test]
#[ignore = "marker obscuring individual workshop landmarks"]
fn covered_portal_and_decoy_panel() {
    let mut cases = 0;
    for n in [0, 2, 3, 6, 7] {
        let original = photo(n);
        let s = Vision::default().read(&original).unwrap();
        let [x, y, w, h] = s.frame;
        let (u, v) = s.player.unwrap();
        let scale = w as f32 / 414.;
        let radius = (11. * scale).round() as i32;
        let pos = |a: i32, b: i32| ((a + x as i32) as u32, (b + y as i32) as u32);
        let mut clean = original.clone();
        for i in -radius..=radius {
            for j in -radius..=radius {
                if i * i + j * j <= radius * radius {
                    clean[pos(u + i, v + j)] = BG;
                }
            }
        }
        for (a, b) in [(20, 139), (180, 38), (392, 139)] {
            let p = (
                (a as f32 * scale).round() as i32,
                (b as f32 * h as f32 / 175.).round() as i32,
            );
            let mut overlay = clean.clone();
            for i in -radius..=radius {
                for j in -radius..=radius {
                    if i * i + j * j <= radius * radius {
                        overlay[pos(p.0 + i, p.1 + j)] = original[pos(u + i, v + j)];
                    }
                }
            }
            let mut page = RgbaImage::from_pixel(800, 480, BG);
            let mut other = frame(240, 96);
            mark(&mut other, (54, 49), true);
            mark(&mut other, (88, 49), false);
            image::imageops::replace(&mut page, &other, 19, 3);
            image::imageops::replace(&mut page, &overlay, 16, 111);
            let found = Vision::default().read(&page).unwrap();
            let point = found.player.unwrap();
            assert!(
                found.terrain.anchored && !found.ambiguous && near(point, p),
                "map={} point={p:?} found={found:?}",
                n + 1
            );
            assert_eq!(found.goal, s.goal);
            cases += 1;
        }
    }
    println!("covered_portals={cases}");
}

#[test]
#[ignore = "synthetic decoys on top of real local and compressed backgrounds"]
fn unoutlined_dots_inside_map() {
    for (n, (p, q)) in EXAMPLES.into_iter().enumerate() {
        let mut im = photo(n);
        let [x, y, w, h] = Vision::default().read(&im).unwrap().frame;
        let scale = w as f32 / 414.;
        for (a, b, yellow) in [(104, 110, false), (320, 78, true)] {
            let cx = x as i32 + (a as f32 * scale).round() as i32;
            let cy = y as i32 + (b as f32 * h as f32 / 175.).round() as i32;
            for i in -13i32..=13 {
                for j in -13i32..=13 {
                    let d = if yellow {
                        ((i * i + j * j) as f32).sqrt()
                    } else {
                        (i.abs() + j.abs()) as f32
                    };
                    if d <= 6.5 * scale {
                        im[((cx + i) as u32, (cy + j) as u32)] = if yellow {
                            Rgba([255, 236, 0, 255])
                        } else {
                            Rgba([221, 102, 255, 255])
                        };
                    }
                }
            }
        }
        let s = Vision::default().read(&im).unwrap();
        assert!(
            s.terrain.anchored && !s.ambiguous && near(s.player.unwrap(), local(&s, p)),
            "map={} result={s:?}",
            n + 1
        );
        assert_eq!(s.goal, q.map(|goal| local(&s, goal)));
    }
}

// The same fixed terrain can be drawn over a changing scene. Alternate
// backgrounds on every frame, while moving the real circular marker up
// the three left ropes. Use the original small and large pixel grids.
#[test]
#[ignore = "local and remote workshop backgrounds, using supplied MAP_* pixels"]
fn changing_backdrop_during_climb() {
    use image::imageops::{crop_imm, resize, FilterType};
    let donor = photo(6);
    let diamond = crop_imm(&donor, 224 - 14, 296 - 14, 29, 29).to_image();
    for pair in [[2, 3], [4, 5]] {
        let mut clean = Vec::new();
        let mut icons = Vec::new();
        for n in pair {
            let raw = photo(n);
            let original = Vision::default().read(&raw).unwrap();
            let [x, y, w, h] = original.frame;
            let (cx, cy) = original.player.unwrap();
            assert!(original.goal.is_none());
            let mut background = crop_imm(&raw, x, y, w, h).to_image();
            let r = if w == 277 { 7 } else { 10 };
            let mut pixels = Vec::new();
            for i in -r..=r {
                for j in -r..=r {
                    if i * i + j * j <= r * (r + 1) {
                        let px = &mut background[((cx + i) as u32, (cy + j) as u32)];
                        pixels.push((i, j, *px));
                        *px = BG;
                    }
                }
            }
            clean.push(background);
            icons.push(pixels);
        }
        let (w, h) = clean[0].dimensions();
        assert_eq!(clean[1].dimensions(), (w, h));
        let scaled = |(x, y): Point| ((x * w as i32 + 207) / 414, (y * h as i32 + 87) / 175);
        let q = scaled((123, 55));
        let side = if w == 277 { 19 } else { 29 };
        let patch = resize(&diamond, side, side, FilterType::Triangle);
        let mut vision = Vision::default();
        let mut track = None;
        let mut steps = vec![];
        for p in [
            (179, 140),
            (78, 140),
            (78, 108),
            (124, 108),
            (124, 80),
            (91, 80),
            (91, 55),
            (123, 55),
        ] {
            let next = scaled(p);
            if let Some(&last) = steps.last() {
                let (mut a, mut b): Point = last;
                while (a, b) != next {
                    a += (next.0 - a).signum();
                    b += (next.1 - b).signum();
                    steps.push((a, b));
                }
            } else {
                steps.extend([next; 4]);
            }
        }
        steps.extend([q; 2]);
        let start = Instant::now();
        for (index, &(a, b)) in steps.iter().enumerate() {
            let mut im = clean[index % 2].clone();
            if index >= 2 {
                for (x, y, v) in patch.enumerate_pixels() {
                    if x.abs_diff(side / 2) + y.abs_diff(side / 2) <= side / 2 {
                        im[(q.0 as u32 + x - side / 2, q.1 as u32 + y - side / 2)] = *v;
                    }
                }
            }
            for &(i, j, value) in &icons[index % 2] {
                im[((a + i) as u32, (b + j) as u32)] = value;
            }
            let mut scene = vision.read(&im).unwrap();
            assert_eq!(scene.frame, [0, 0, w, h]);
            assert!(
                scene.terrain.anchored && !scene.ambiguous,
                "w={w} frame={index} expected=({a},{b}) scene={scene:?}"
            );
            assert_eq!(
                (scene.terrain.shelves.len(), scene.terrain.ropes.len()),
                (10, 7)
            );
            assert!(
                scene
                    .player
                    .is_some_and(|p| p.0.abs_diff(a) <= 1 && p.1.abs_diff(b) <= 1),
                "w={w} player expected=({a},{b}) scene={scene:?}"
            );
            if index < 2 {
                assert!(scene.goal.is_none());
                continue;
            }
            let seen = scene.goal;
            if index == 2 {
                assert!(near(seen.unwrap(), q));
                let plan = scene.route().unwrap();
                assert_eq!(
                    plan.iter().filter(|m| m.action.key() == keys::UP).count(),
                    3
                );
                track = tracking::Target::begin(&scene, seen.unwrap(), (a, b));
            }
            track
                .as_mut()
                .unwrap()
                .observe(&mut scene, start + Duration::from_millis(index as u64 * 40));
            assert!(
                scene.goal.is_some_and(|p| near(p, q)),
                "w={w} frame={index} goal={q:?} raw={seen:?} scene={scene:?}"
            );
            if (a, b) == q {
                assert_eq!(scene.route(), Some(vec![]));
            }
        }
        println!("backdrop={w}x{h} frames={} climbs=3", steps.len());
    }
}
