use super::*;
use image::RgbaImage;

#[test]
fn equivalent_text_is_deduplicated_and_configuration_survives_reload() {
    let mut s: Settings = serde_json::from_str(r#"{"targets":[],"volume":61}"#).unwrap();
    assert!(!s.has_targets());
    let id = s
        .save_text(None, "  請按下 ＥＮＴＥＲ 鍵\n", false)
        .unwrap();
    assert!(s.save_text(None, "请按下enter键", true).is_err());
    assert!(s.save_text(None, " \n ", true).is_err());
    assert!(s
        .save_text(None, &"中".repeat(MAX_CHARS + 1), false)
        .is_err());
    assert_eq!(
        normalize("將下方圖片中的文字\n輸入顯示的內容後"),
        "将下方图片中的文字输入显示的内容后"
    );
    assert!(s.has_targets());
    s.texts[0].enabled = false;
    assert!(!s.has_targets());
    assert_eq!(s.save_text(Some(id), "網絡連接已斷開", true).unwrap(), id);
    assert!(!s.texts[0].enabled);
    for i in 1..MAX_TARGETS {
        s.save_text(None, &format!("test {i}"), false).unwrap();
    }
    assert!(s.save_text(None, "超过上限", false).is_err());
    let copy: Settings = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
    assert_eq!(copy, s);
}
#[test]
fn tolerance_is_explicit_and_protects_numbers_and_short_queries() {
    let term = "将下方图片中的文字";
    for value in [
        "先将下方片中的文字",
        "将下方图案中的文字",
        "将下方图图片中的文字",
    ] {
        assert!(!contains(value, term, false));
        assert!(contains(value, term, true));
    }
    for (s, t) in [
        ("将下方文字", term),
        ("完成", "未完成"),
        ("尚未到账12345", "尚未到账12346"),
        ("总金额1200.5元", "总金额1200.6元"),
    ] {
        assert!(!contains(s, t, true));
    }
}
fn load(name: &str) -> RgbaImage {
    image::open(std::env::var_os(name).unwrap())
        .unwrap()
        .into_rgba8()
}
#[test]
#[ignore = "two local screenshots, embedded OCR and monitor worker"]
fn originals() {
    let mut s = Settings::default();
    let mut expected = Vec::new();
    for term in [
        "将下方图片中的文字",
        "輸入顯示的內容後",
        "请按下enter键",
        "将下方图片中的文字\n输入显示的内容后\n请按下 ENTER 键",
    ] {
        expected.push(s.save_text(None, term, false).unwrap());
    }
    s.save_text(None, "按下", false).unwrap();
    s.texts.last_mut().unwrap().enabled = false;
    s.save_text(None, "请按下escape键", false).unwrap();
    s.save_text(None, "订单编号123", true).unwrap();
    expected.sort();
    let mut detector = Detector::prepare(&s).unwrap();
    for name in ["TEXT_A", "TEXT_B"] {
        let mut frame = load(name);
        for i in 0..4 {
            if i == 1 {
                frame[(0, 0)].0[0] ^= 1;
            }
            if i == 3 {
                for p in frame.pixels_mut() {
                    p[3] = 0;
                }
            }
            let start = Instant::now();
            let (hits, cached) = detector.scan(frame.clone(), || Ok(())).unwrap();
            println!(
                "{name} {i} elapsed={:?} hits={} cached={cached}",
                start.elapsed(),
                hits.len()
            );
            assert_eq!(cached, i == 2);
            if i == 3 {
                assert!(hits.is_empty());
            } else {
                assert_eq!(hits, expected);
            }
        }
    }
    let picture = super::super::tests::picture(19);
    let mut frame = load("TEXT_B");
    image::imageops::replace(&mut frame, &picture.decode().unwrap(), 2, 2);
    expected.push(s.add(picture).unwrap());
    expected.sort();
    let mut detector = Detector::prepare(&s).unwrap();
    let mut hits = detector.scan(frame, || Ok(())).unwrap().0;
    hits.sort();
    assert_eq!(hits, expected);
    assert_eq!(
        AlertRound::new(&hits, Instant::now(), &s).unwrap().hits,
        expected
    );
}

#[test]
#[ignore = "local labeled font, color, occlusion and resolution corpus"]
fn variations() {
    let root = std::path::PathBuf::from(std::env::var_os("TEXT_LAB").unwrap()).join("cases");
    let mut scanner = Scanner {
        terms: vec![],
        engine: None,
    };
    let (mut total, mut passed) = (0, 0);
    for item in std::fs::read_to_string(root.join("index.tsv"))
        .unwrap()
        .lines()
    {
        let (key, expected) = item.split_once('\t').unwrap();
        let im = image::open(root.join(format!("{key}.png")))
            .unwrap()
            .into_rgba8();
        let now = Instant::now();
        scanner.terms = vec![
            (1, normalize(expected), false),
            (2, normalize("支付失败 319.50 元"), true),
        ];
        let found = scanner
            .scan(&Arc::new(im), &AtomicBool::new(false))
            .unwrap();
        let good = found == [1];
        println!("case {key} {good} {}ms", now.elapsed().as_millis());
        assert!(!found.contains(&2));
        total += 1;
        passed += i32::from(good);
    }
    println!("cases {passed}/{total}");
    assert!(total > 0);
    assert_eq!(passed, total);
}
#[test]
#[ignore = "offline release benchmark, real monitor worker"]
fn timed_full_page() {
    for name in ["TEXT_A", "TEXT_B"] {
        let im = load(name);
        let mut settings = Settings::default();
        let term = settings.save_text(None, "请按下enter键", false).unwrap();
        let whole = settings
            .save_text(
                None,
                "将下方图片中的文字输入显示的内容后请按下enter键",
                false,
            )
            .unwrap();
        for i in 0..30 {
            settings
                .save_text(None, &format!("示例单据编号{i:05}"), false)
                .unwrap();
        }
        let mut detector = Detector::prepare(&settings).unwrap();
        for w in [im.width(), 1280, 1920, 2560] {
            let h = if w == im.width() {
                im.height()
            } else {
                w * 9 / 16
            };

            let mut static_times = vec![];
            let mut dynamic_times = vec![];
            let mut hits = 0;
            let mut whole_hits = 0;
            let mut first = Duration::ZERO;
            for i in 0..7 {
                let mut frame = RgbaImage::from_fn(w, h, |x, y| {
                    image::Rgba([
                        ((x / 4 + y / 6 + i * 8) % 96) as u8,
                        ((x / 21 + y / 7 + i) % 100) as u8,
                        (y / 10 % 120) as u8,
                        255,
                    ])
                });
                let x = (w - im.width()) / 2;
                let y = (h - im.height()) / 2;
                image::imageops::replace(&mut frame, &im, x as i64, y as i64);
                if w == im.width() {
                    frame[(0, 0)].0[0] = i as u8;
                }
                let now = Instant::now();
                let (found, cached) = detector.scan(frame.clone(), || Ok(())).unwrap();
                assert!(!cached);
                let duration = now.elapsed();
                if i == 0 {
                    first = duration;
                } else {
                    dynamic_times.push(duration);
                }
                hits += usize::from(found.contains(&term));
                whole_hits += usize::from(found.contains(&whole));
                assert!(found.iter().all(|&id| id == term || id == whole));
                let now = Instant::now();
                assert_eq!(detector.scan(frame, || Ok(())).unwrap(), (found, true));
                static_times.push(now.elapsed());
            }
            dynamic_times.sort();
            static_times.sort();
            println!("timing {name} {w}x{h} hits {hits}/7 whole {whole_hits}/7 first={first:?} dynamic_median={:?} cached_median={:?}",dynamic_times[3],static_times[3]);
            assert_eq!((hits, whole_hits), (7, 7));
            let empty = RgbaImage::from_pixel(w, h, image::Rgba([32, 32, 32, 255]));
            assert!(detector.scan(empty, || Ok(())).unwrap().0.is_empty());
        }
    }
}

#[test]
#[ignore = "isolated process-wide monitor and workflow gates"]
fn text_only_profile_roundtrip_and_real_hidden_session() {
    use crate::input::tests::HiddenWindow;
    let root = HiddenWindow::create(Default::default());
    let binding = Arc::new(WindowBinding::for_hidden_window(root.0, root.0));
    let profile = format!("ocr-{}", fastrand::u64(..));
    let mut cfg = Config::default();
    let settings = &mut cfg.image_monitor;
    settings.sound = false;
    settings.sound_ms = 100;
    settings.cooldown_ms = 250;
    let id = settings.save_text(None, "網絡連接已斷開", false).unwrap();
    let unrelated = settings.save_text(None, "网络连接已恢复", false).unwrap();
    let path = std::env::temp_dir().join(format!("{profile}.json"));
    crate::config::write_json_atomic(&path, &cfg).unwrap();
    let mut reloaded: Config = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    std::fs::remove_file(path).unwrap();
    reloaded.sanitize();
    assert_eq!(cfg.image_monitor, reloaded.image_monitor);
    let cfg = Arc::new(RwLock::new(reloaded));
    let prefs = Arc::new(RwLock::new(crate::config::AppPreferences {
        selected_config: profile.clone(),
        ..Default::default()
    }));
    let frame = image::load_from_memory(include_bytes!("../../../tests/fixtures/text-notice.png"))
        .unwrap()
        .into_rgba8();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let mut calls = 0;
    let active = Session::start_with_capture(
        profile.clone(),
        cfg.clone(),
        prefs,
        Arc::new(Mutex::new(())),
        binding.clone(),
        binding.snapshot().unwrap(),
        move |_, _, check| {
            check()?;
            calls += 1;
            if calls == 1 {
                return Ok(frame.clone());
            }
            let _ = tx.try_send(());
            loop {
                check()?;
                thread::sleep(Duration::from_millis(5));
            }
        },
    )
    .unwrap();
    rx.recv_timeout(Duration::from_secs(10)).unwrap();
    drop(active);
    assert_eq!(counts::snapshot(&profile).get(&id), Some(&1));
    assert!(!counts::snapshot(&profile).contains_key(&unrelated));
    counts::reset(&profile, id);
    assert!(root.key_message().is_none());
}

#[test]
fn text_with_masked_pixels_never_reuses_an_old_hit() {
    let mut settings = Settings::default();
    let id = settings.save_text(None, "网络连接已断开", false).unwrap();
    let mut detector = Detector::prepare(&settings).unwrap();
    let mut frame =
        image::load_from_memory(include_bytes!("../../../tests/fixtures/text-notice.png"))
            .unwrap()
            .into_rgba8();
    assert_eq!(detector.scan(frame.clone(), || Ok(())).unwrap().0, [id]);
    for x in 16..180 {
        for y in 15..71 {
            frame[(x, y)].0[3] = 0;
        }
    }
    assert!(detector
        .scan(frame.clone(), || Ok(()))
        .unwrap()
        .0
        .is_empty());
    assert!(detector.scan(frame, || bail!("cancelled")).is_err());
}

#[test]
fn mixed_monitor_keeps_picture_hits_and_rescans_identical_frame_after_ocr_failure() {
    let mut settings = Settings::default();
    let text_id = settings.save_text(None, "网络连接已断开", false).unwrap();
    let picture = super::super::tests::picture(19);
    let mut frame =
        image::load_from_memory(include_bytes!("../../../tests/fixtures/text-notice.png"))
            .unwrap()
            .into_rgba8();
    image::imageops::replace(&mut frame, &picture.decode().unwrap(), 2, 2);
    let image_id = settings.add(picture).unwrap();
    let mut detector = Detector::prepare(&settings).unwrap();
    detector.ocr.as_ref().unwrap().pipe.stop();
    assert_eq!(
        detector.scan(frame.clone(), || Ok(())).unwrap(),
        (vec![image_id], false)
    );
    assert!(detector.text_error.is_some());
    assert!(detector.previous.is_none());
    detector.ocr = Worker::prepare(&settings).unwrap();
    assert_eq!(
        detector.scan(frame.clone(), || Ok(())).unwrap(),
        (vec![image_id, text_id], false)
    );
    assert!(detector.text_error.is_none());
    assert_eq!(
        detector.scan(frame, || Ok(())).unwrap(),
        (vec![image_id, text_id], true)
    );
}

#[test]
fn cancelled_mixed_scan_keeps_cached_hits_and_bad_picture_does_not_disable_text() {
    let mut settings = Settings::default();
    let id = settings.save_text(None, "网络连接已断开", false).unwrap();
    let frame = image::load_from_memory(include_bytes!("../../../tests/fixtures/text-notice.png"))
        .unwrap()
        .into_rgba8();
    settings.add(super::super::tests::picture(19)).unwrap();
    let mut detector = Detector::prepare(&settings).unwrap();
    assert_eq!(
        detector.scan(frame.clone(), || Ok(())).unwrap(),
        (vec![id], false)
    );
    let blank = RgbaImage::from_fn(1280, 720, |x, y| image::Rgba([x as u8, y as u8, 100, 255]));
    let mut checks = 0;
    assert!(detector
        .scan(blank, || {
            checks += 1;
            ensure!(checks < 10, "cancelled");
            Ok(())
        })
        .is_err());
    assert_eq!(
        detector.scan(frame.clone(), || Ok(())).unwrap(),
        (vec![id], true)
    );
    assert_eq!(detector.summary(), "命中 1 段文字");
    settings.targets[0].picture.png = Arc::new(vec![0; 4]);
    let mut detector = Detector::prepare(&settings).unwrap();
    assert!(detector.image_error.is_some());
    assert_eq!(detector.scan(frame, || Ok(())).unwrap().0, [id]);
}

#[test]
#[ignore = "native resolution prompts in different corners with a second column"]
fn multiple_regions() {
    let other = image::load_from_memory(include_bytes!("../../../tests/fixtures/text-notice.png"))
        .unwrap()
        .into_rgba8();
    let mut s = Settings::default();
    s.save_text(
        None,
        "将下方图片中的文字输入显示的内容后请按下enter键",
        false,
    )
    .unwrap();
    s.save_text(None, "网络连接已断开", false).unwrap();
    let mut d = Detector::prepare(&s).unwrap();
    let mut success = 0;
    for name in ["TEXT_A", "TEXT_B"] {
        let im = load(name);
        let (w, h) = (2560, 1440);
        for (x, y) in [
            (0, 0),
            (w - im.width(), 0),
            (0, h - im.height()),
            (w - im.width(), h - im.height()),
            (935, 798),
        ] {
            let mut frame = RgbaImage::from_fn(w, h, |x, y| {
                image::Rgba([(x / 9 % 150) as u8, (y / 12 % 130) as u8, 55, 255])
            });
            image::imageops::replace(&mut frame, &im, x.into(), y.into());
            image::imageops::replace(
                &mut frame,
                &other,
                if x == 0 { 1800 } else { 145 },
                y.into(),
            );
            let now = Instant::now();
            let hits = d.scan(frame.clone(), || Ok(())).unwrap().0;
            success += usize::from(hits.len() == 2);
            println!(
                "region {name} x={x} y={y} hits={} elapsed={:?}",
                hits.len(),
                now.elapsed()
            );
            frame[(630, 340)][0] ^= 1;
            let now = Instant::now();
            assert_eq!(d.scan(frame, || Ok(())).unwrap(), (hits, false));
            println!("region recheck {:?}", now.elapsed());
        }
    }
    assert_eq!(success, 10);
}

#[test]
#[ignore = "release latency benchmark for dense pages"]
fn dense_page() {
    let mut s = Settings::default();
    let id = s.save_text(None, "网络连接已断开", false).unwrap();
    s.save_text(None, "网络连接已恢复", false).unwrap();
    let mut d = Detector::prepare(&s).unwrap();
    let notice = image::load_from_memory(include_bytes!("../../../tests/fixtures/text-notice.png"))
        .unwrap()
        .into_rgba8();
    let mut page = RgbaImage::from_pixel(1920, 1080, image::Rgba([252, 252, 252, 255]));
    for y in 0..10 {
        for x in 0..4 {
            image::imageops::replace(&mut page, &notice, 20 + x * 460, 10 + y * 106);
        }
    }
    for i in 0..5 {
        page[(0, 0)][0] = i;
        let now = Instant::now();
        let (hits, _) = d.scan(page.clone(), || Ok(())).unwrap();
        println!(
            "dense iteration {i} {:?} hits={}",
            now.elapsed(),
            hits.len()
        );
        assert_eq!(hits, [id]);
    }
}

#[test]
#[ignore = "local screenshots over realistic UI content"]
fn busy_page() {
    let mut s = Settings::default();
    let phrase = s
        .save_text(
            None,
            "将下方图片中的文字输入显示的内容后请按下enter键",
            false,
        )
        .unwrap();
    let term = s.save_text(None, "请按下enter键", false).unwrap();
    s.save_text(None, "请按下escape键", false).unwrap();
    let mut d = Detector::prepare(&s).unwrap();
    let base = image::open("target/workflow-preview/monitor-text.png")
        .unwrap()
        .into_rgba8();
    for w in [1280, 1920, 2560] {
        let mut back =
            image::imageops::resize(&base, w, w * 9 / 16, image::imageops::FilterType::Triangle);
        // The layout preview itself includes a monitored phrase. Replace
        // that portion with neutral texture before overlaying a notice.
        for y in 0..back.height() {
            for x in w * 62 / 100..w {
                back[(x, y)] = back[(x - w * 60 / 100, y)];
            }
        }
        let baseline = d.scan(back.clone(), || Ok(())).unwrap();
        assert!(baseline.0.is_empty());
        for name in ["TEXT_A", "TEXT_B"] {
            let im = load(name);
            let mut page = back.clone();
            image::imageops::replace(
                &mut page,
                &im,
                (w / 2 - im.width() / 2) as i64,
                (w * 9 / 32 - im.height() / 2) as i64,
            );
            let now = Instant::now();
            let (hits, _) = d.scan(page, || Ok(())).unwrap();
            println!(
                "busy {name} w={w} time={:?} short={} whole={}",
                now.elapsed(),
                hits.contains(&term),
                hits.contains(&phrase)
            );
            assert!(hits.contains(&term) && hits.contains(&phrase) && hits.len() == 2);
            assert!(d.scan(back.clone(), || Ok(())).unwrap().0.is_empty());
        }
    }
}

#[test]
fn incremental_monitor_finds_new_targets_without_reusing_moved_or_hidden_ones() {
    let mut s = Settings::default();
    let id = s.save_text(None, "网络连接已断开", false).unwrap();
    s.save_text(None, "网络连接已恢复", false).unwrap();
    let mut d = Detector::prepare(&s).unwrap();
    let notice = image::load_from_memory(include_bytes!("../../../tests/fixtures/text-notice.png"))
        .unwrap()
        .into_rgba8();
    let mut page = RgbaImage::from_pixel(1067, 691, image::Rgba([33, 45, 64, 255]));
    assert!(d.scan(page.clone(), || Ok(())).unwrap().0.is_empty());
    for x in [360, 486] {
        let mut shown = page.clone();
        image::imageops::replace(&mut shown, &notice, x, 191);
        assert_eq!(d.scan(shown.clone(), || Ok(())).unwrap().0, [id]);
        shown[(33, 26)][1] ^= 1;
        assert_eq!(d.scan(shown.clone(), || Ok(())).unwrap().0, [id]);
        for y in 191..191 + notice.height() {
            for col in x as u32..x as u32 + notice.width() {
                shown[(col, y)][3] = 0;
            }
        }
        assert!(d.scan(shown, || Ok(())).unwrap().0.is_empty());
        page[(1050, 615)][1] ^= 1;
        assert!(d.scan(page.clone(), || Ok(())).unwrap().0.is_empty());
    }
}

#[test]
#[ignore = "offline overlays on the two local multiline samples"]
fn partial_line_updates_restore_the_whole_phrase() {
    let mut s = Settings::default();
    let whole = s
        .save_text(
            None,
            "将下方图片中的文字输入显示的内容后请按下enter键",
            false,
        )
        .unwrap();
    let short = s.save_text(None, "请按下enter键", false).unwrap();
    s.save_text(None, "网络连接已断开", false).unwrap();
    let bg = image::Rgba([40, 43, 71, 255]);
    for (name, top) in [("TEXT_A", 120), ("TEXT_B", 18)] {
        let im = load(name);
        let mut d = Detector::prepare(&s).unwrap();
        let mut page = RgbaImage::from_pixel(1920, 1080, bg);
        image::imageops::replace(&mut page, &im, 401, 420);
        let check = |d: &mut Detector, line| {
            let hits = d.scan(page.clone(), || Ok(())).unwrap().0;
            assert!(
                hits.contains(&whole) && hits.contains(&short) && hits.len() == 2,
                "{name} after line {line}: {hits:?}"
            );
        };
        check(&mut d, -1);
        for j in [2, 1, 0, 2] {
            let mut partial = page.clone();
            let strip = RgbaImage::from_pixel(im.width(), 32, bg);
            image::imageops::replace(&mut partial, &strip, 401, 420 + top + 32 * j);
            let hits = d.scan(partial, || Ok(())).unwrap().0;
            assert_eq!(
                hits,
                if j == 2 { vec![] } else { vec![short] },
                "{name} hidden line {j}"
            );
            check(&mut d, j);
        }
    }
}
