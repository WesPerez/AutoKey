use super::*;
use image::imageops::{self, FilterType};
use image::Rgba;
use std::time::Instant;
mod moving;
pub(crate) use moving::staggered;
const EXPECTED: [[u16; 4]; 11] = [
    [RIGHT, UP, UP, RIGHT],
    [LEFT, UP, DOWN, LEFT],
    [UP, RIGHT, UP, RIGHT],
    [LEFT, LEFT, UP, LEFT],
    [LEFT, DOWN, LEFT, LEFT],
    [RIGHT, LEFT, LEFT, DOWN],
    [UP, UP, RIGHT, DOWN],
    [UP, UP, LEFT, LEFT],
    [RIGHT, LEFT, LEFT, DOWN],
    [LEFT, RIGHT, UP, LEFT],
    [RIGHT, LEFT, DOWN, RIGHT],
];

#[test]
#[ignore = "local originals ARROW_1 through ARROW_11"]
fn originals() {
    let mut detector = Detector::default();
    let mut failures = vec![];
    let mut times = vec![];
    for (n, keys) in EXPECTED.into_iter().enumerate() {
        let id = n + 1;
        let im = image::open(std::env::var_os(format!("ARROW_{id}")).unwrap())
            .unwrap()
            .into_rgba8();
        let result = detector.read(&im);
        println!(
            "sample={id} {:?} {:?}",
            result.sequence.map(Sequence::text),
            result.candidates
        );
        if result.sequence.map(Sequence::keys) != Some(keys) {
            failures.push((id, 100, im.width()));
            continue;
        }
        let seq = result.sequence.unwrap();
        let [x, y, w, h] = seq.region(im.dimensions());
        let mut cropped = detector
            .read(&imageops::crop_imm(&im, x, y, w, h).to_image())
            .sequence
            .unwrap();
        cropped.offset(x, y);
        assert!(cropped.agrees(seq));
        for pct in [40u32, 50, 75, 100, 125, 150, 190] {
            let scaled = imageops::resize(
                &im,
                im.width() * pct / 100,
                im.height() * pct / 100,
                FilterType::Triangle,
            );
            let mut page = RgbaImage::from_pixel(2200, 1100, Rgba([34, 49, 104, 255]));
            imageops::replace(&mut page, &scaled, 40 + (id * 13) as i64, 490);
            for input in [&scaled, &page] {
                let begin = Instant::now();
                let found = detector.read(input);
                if input.width() == 2200 {
                    times.push(begin.elapsed());
                }
                if found.sequence.map(Sequence::keys) != Some(keys) {
                    println!(
                        "failure sample={id} pct={pct} size={:?} {found:?}",
                        input.dimensions()
                    );
                    failures.push((id, pct, input.width()));
                }
            }
        }
    }
    times.sort_unstable();
    println!(
        "2200x1100 median={:?} p95={:?}",
        times[times.len() / 2],
        times[times.len() * 95 / 100]
    );
    assert!(failures.is_empty(), "{failures:?}");
}

// Independently drawn polygons with the same broad visual cues as the samples.
// No screenshots or detector masks are used to generate these.
fn draw(im: &mut RgbaImage, row: &[u16], top: u32) {
    for (n, &key) in row.iter().enumerate() {
        let left = 22 + 88 * n as u32;
        for y in 0u32..40 {
            for x in 0u32..40 {
                let (u, v) = match key {
                    UP => (x, y),
                    RIGHT => (y, 39 - x),
                    DOWN => (39 - x, 39 - y),
                    LEFT => (39 - y, x),
                    _ => unreachable!(),
                };
                let inside = if v <= 24 {
                    (2 * u + 1).abs_diff(40) <= 4 + v * 3 / 2
                } else {
                    (10..30).contains(&u)
                };
                if inside {
                    im[(left + x, top + y)] =
                        Rgba([(240 - 6 * v) as u8, (116 + 3 * v) as u8, 25, 255]);
                }
            }
        }
    }
}
pub(crate) fn prompt(keys: &[u16]) -> RgbaImage {
    let mut im = RgbaImage::from_pixel(470, 150, Rgba([23, 44, 74, 255]));
    draw(&mut im, keys, 20);
    im
}

#[test]
fn dim_small_arrows_are_rechecked_without_combining_frames_or_ignoring_masks() {
    let keys = [UP, RIGHT, LEFT, DOWN];
    let mut page = imageops::resize(&prompt(&keys), 282, 90, FilterType::Triangle);
    for (x, _, pixel) in page.enumerate_pixels_mut() {
        if (100..170).contains(&x) {
            for channel in &mut pixel.0[..3] {
                *channel = (u16::from(*channel) * 54 / 100) as u8;
            }
        }
    }
    let mut detector = Detector::default();
    let raw = detector.search(&page, 1, false);
    assert_eq!(raw.candidates.len(), 3, "{raw:?}");
    let row = detector.read(&page);
    assert_eq!(row.sequence.map(Sequence::keys), Some(keys), "{row:?}");
    page[(130, 22)].0[3] = 0;
    assert_eq!(detector.read(&page).conflict, Some("masked_prompt"));
    for x in 100..170 {
        for y in 0..page.height() {
            page[(x, y)] = Rgba([23, 44, 74, 255]);
        }
    }
    assert!(detector.read(&page).sequence.is_none());
}

#[test]
#[ignore = "eleven local arrow originals at small client sizes and varying brightness"]
fn compact_translucent_rows() {
    let mut detector = Detector::default();
    for (i, keys) in EXPECTED.into_iter().enumerate() {
        let id = i + 1;
        let im = image::open(std::env::var_os(format!("ARROW_{id}")).unwrap())
            .unwrap()
            .into_rgba8();
        for percent in [34, 40, 46, 50] {
            for filter in [FilterType::Triangle, FilterType::Nearest] {
                let mut row = imageops::resize(
                    &im,
                    im.width() * percent / 100,
                    im.height() * percent / 100,
                    filter,
                );
                for px in row.pixels_mut() {
                    for ch in &mut px.0[..3] {
                        *ch = (u16::from(*ch) * 3 / 4) as u8;
                    }
                }
                let found = detector.read(&row);
                assert_eq!(
                    found.sequence.map(Sequence::keys),
                    Some(keys),
                    "sample={id} percent={percent} filter={filter:?} {found:?}"
                );
            }
        }
    }
}

#[test]
fn all_sequences_including_four_repeats() {
    let mut d = Detector::default();
    for n in 0..256usize {
        let expected = std::array::from_fn(|i| KEYS[(n >> (i * 2)) & 3]);
        let found = d.read(&prompt(&expected));
        assert_eq!(
            found.sequence.map(Sequence::keys),
            Some(expected),
            "{found:?}"
        );
    }
}
#[test]
fn uneven_gaps_from_run_92_require_clear_shapes_and_agree_across_frames() {
    let frame = |second, last| {
        let mut detection = Detection {
            components: 418,
            candidates: vec![
                Arrow {
                    key: RIGHT,
                    angle: None,
                    bounds: [718, 356, 38, 34],
                    score: 90,
                    margin: 14,
                },
                Arrow {
                    key: UP,
                    angle: None,
                    bounds: second,
                    score: 87,
                    margin: 12,
                },
                Arrow {
                    key: DOWN,
                    angle: None,
                    bounds: [974, 350, 38, 44],
                    score: 92,
                    margin: 17,
                },
                Arrow {
                    key: RIGHT,
                    angle: None,
                    bounds: [last, 330, 36, 38],
                    score: 93,
                    margin: 20,
                },
            ],
            ..Default::default()
        };
        detection.resolve();
        detection
    };
    let a = frame([904, 338, 44, 46], 1174).sequence.unwrap();
    let b = frame([904, 340, 42, 44], 1174).sequence.unwrap();
    assert_eq!(a.keys(), [RIGHT, UP, DOWN, RIGHT]);
    assert!(a.agrees(b));
    let mut weak = a.0;
    weak[1].margin = 7;
    assert!(!compatible(&weak));
    assert_eq!(frame([904, 340, 42, 44], 1210).reason(), "row_geometry");

    // Real 1366x768 prompt where the center pair is 45px apart while the outer left gap is 141px
    // (ratio 3.13x) with strong, well-separated orientations.
    let mut compact_center = Detection {
        candidates: vec![
            Arrow {
                key: UP,
                angle: None,
                bounds: [510, 192, 25, 23],
                score: 88,
                margin: 15,
            },
            Arrow {
                key: LEFT,
                angle: None,
                bounds: [649, 199, 28, 28],
                score: 88,
                margin: 13,
            },
            Arrow {
                key: DOWN,
                angle: None,
                bounds: [695, 190, 27, 27],
                score: 92,
                margin: 16,
            },
            Arrow {
                key: UP,
                angle: None,
                bounds: [822, 191, 23, 28],
                score: 89,
                margin: 14,
            },
        ],
        ..Default::default()
    };
    compact_center.resolve();
    assert_eq!(
        compact_center.sequence.map(Sequence::keys),
        Some([UP, LEFT, DOWN, UP])
    );
}

#[test]
fn incomplete_extra_conflicting_masked_or_monochrome_prompts_are_rejected() {
    let mut d = Detector::default();
    let keys = [RIGHT, UP, DOWN, LEFT];
    for n in 0..4 {
        assert!(d.read(&prompt(&keys[..n])).sequence.is_none());
    }
    let five = prompt(&[RIGHT, LEFT, UP, UP, DOWN]);
    let mut two = prompt(&keys);
    draw(&mut two, &[LEFT, DOWN, UP, UP], 84);
    let mut masked = prompt(&keys);
    masked[(37, 54)].0[3] = 0;
    for (case, reason) in [
        (five, "extra_symbol"),
        (two, "multiple_rows"),
        (masked, "masked_prompt"),
    ] {
        let result = d.read(&case);
        assert!(result.sequence.is_none(), "{result:?}");
        assert_eq!(result.conflict, Some(reason));
        assert_eq!(result.reason(), reason);
    }
    let mut plain = prompt(&keys);
    for p in plain.pixels_mut() {
        if p.0[1] > 50 {
            *p = Rgba([33, 248, 120, 255]);
        }
    }
    assert!(d.read(&plain).sequence.is_none());
    let closed = RgbaImage::from_fn(448, 140, |x, y| {
        let a = (x % 112) as i32 - 56;
        let b = y as i32 - 65;
        if a * a + b * b < 27 * 27 {
            Rgba([220, (y * 2) as u8, 25, 255])
        } else {
            Rgba([52, 39, 52, 255])
        }
    });
    assert!(d.read(&closed).sequence.is_none());
    let mut moved = d.read(&prompt(&keys)).sequence.unwrap();
    let initial = moved;
    moved.offset(4, 5);
    assert!(moved.agrees(initial));
    moved.offset(54, 0);
    assert!(!moved.agrees(initial));
}
#[test]
fn crops_and_dense_backgrounds_do_not_create_arrows() {
    let mut d = Detector::default();
    for (w, h) in [(0, 0), (1, 1), (80, 16), (303, 75), (1919, 1081), (721, 37)] {
        let frame = RgbaImage::from_pixel(w, h, Rgba([250, 230, 31, 255]));
        assert!(d.read(&frame).sequence.is_none());
    }
    let src = prompt(&KEYS);
    let cropped = imageops::crop_imm(&src, 32, 0, 420, 100).to_image();
    assert!(d.read(&cropped).sequence.is_none());
    for salt in 0..5u32 {
        let mut seed = salt;
        let data = RgbaImage::from_fn(683, 341, |_, _| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            Rgba([seed as u8, (seed >> 16) as u8, (seed >> 24) as u8, 255])
        });
        assert!(d.read(&data).sequence.is_none());
    }
}

#[test]
#[ignore = "extra JPEG pass on supplied screenshots with and without page embedding"]
fn jpeg_and_hd_prompts() {
    let mut detector = Detector::default();
    let mut failed = vec![];
    let mut cases = 0;
    for (i, keys) in EXPECTED.into_iter().enumerate() {
        let id = i + 1;
        let im = image::open(std::env::var_os(format!("ARROW_{id}")).unwrap())
            .unwrap()
            .into_rgba8();
        for quality in [90, 75] {
            let encoded = crate::navigation::tests::photos::compressed(&im, quality);
            let mut full = RgbaImage::from_pixel(1920, 1080, Rgba([28, 55, 96, 255]));
            imageops::replace(&mut full, &encoded, 293, 410);
            imageops::replace(&mut full, &crate::navigation::tests::photos::photo(3), 0, 0);
            for frame in [&encoded, &full] {
                let found = detector.read(frame);
                cases += 1;
                if found.sequence.map(Sequence::keys) != Some(keys) {
                    println!(
                        "jpeg_arrow_miss={id} quality={quality} size={:?} found={found:?}",
                        frame.dimensions()
                    );
                    failed.push((id, quality, frame.width()));
                }
            }
        }
    }
    println!("jpeg_arrows={cases} failed={failed:?}");
    assert!(failed.is_empty());
}

#[test]
#[ignore = "native scale and 4K placement checks on eleven originals"]
fn native_scale_odd_offsets_and_4k() {
    let mut detector = Detector::default();
    let mut failures = Vec::new();
    let mut timings = Vec::new();
    let mut count = 0;
    for (i, expected) in EXPECTED.into_iter().enumerate() {
        let id = i + 1;
        let original = image::open(std::env::var_os(format!("ARROW_{id}")).unwrap())
            .unwrap()
            .into_rgba8();
        for (width, height, num, den) in
            [(1920, 1080, 2, 3), (1920, 1080, 1, 1), (3840, 2160, 1, 1)]
        {
            let row = imageops::resize(
                &original,
                original.width() * num / den,
                original.height() * num / den,
                FilterType::CatmullRom,
            );
            let mut page = RgbaImage::from_pixel(width, height, Rgba([63, 44, 91, 255]));
            imageops::replace(
                &mut page,
                &crate::navigation::tests::photos::photo(i % 8),
                0,
                0,
            );
            for (x, y) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                let left = (width - row.width()) / 2 + x;
                let top = (height - row.height()) / 2 + y;
                imageops::replace(&mut page, &row, i64::from(left), i64::from(top));
                let start = Instant::now();
                let found = detector.read(&page);
                if width == 3840 {
                    timings.push(start.elapsed());
                }
                count += 1;
                if found.sequence.map(Sequence::keys) != Some(expected) {
                    eprintln!("native miss id={id} width={width} ratio={num}/{den} left={left} top={top} result={found:?}");
                    failures.push((id, width, num, den, x, y));
                }
            }
        }
    }
    timings.sort_unstable();
    println!(
        "native_cases={count} failed={} 3840x2160 median={:?} p95={:?}",
        failures.len(),
        timings[timings.len() / 2],
        timings[timings.len() * 95 / 100]
    );
    assert!(failures.is_empty(), "{failures:?}");
}

#[test]
#[ignore = "all nineteen originals through a hidden Windows GDI bitmap, no desktop capture"]
fn hidden_gdi_samples_and_masks() {
    use crate::navigation::{tests::photos::photo, vision::Vision};
    use crate::{input::tests::HiddenWindow, workflow::platform::replay_client_pixels};
    use windows::Win32::Foundation::RECT;
    let root = HiddenWindow::create(Default::default());
    let mut detector = Detector::default();
    let mut vision = Vision::default();
    for i in 0..8 {
        let im = photo(i);
        let s = vision.read(&im).unwrap();
        let mut page = RgbaImage::from_pixel(800, 480, Rgba([42, 78, 95, 255]));
        imageops::replace(&mut page, &im, 18, 11);
        let corner = RECT {
            left: 700,
            top: 80,
            right: 730,
            bottom: 230,
        };
        let page = replay_client_pixels(root.0, &page, &[corner]).unwrap();
        let first = vision.read(&page).unwrap();
        assert_eq!(first.player, s.player);
        assert_eq!(first.goal, s.goal);
        assert_eq!(first.preview_path(&[]), s.preview_path(&[]));
        let [x, y, w, h] = first.frame;
        let roi = imageops::crop_imm(&page, x, y, w, h).to_image();
        let result = replay_client_pixels(root.0, &roi, &[]).unwrap();
        assert_eq!(result, roi);
        let read = vision.read(&result).unwrap();
        assert_eq!(read.pair(), s.pair());
        assert_eq!(read.preview_path(&[]), s.preview_path(&[]));
        let covered = RECT {
            left: 36,
            top: 17,
            right: 37,
            bottom: 18,
        };
        let masked = replay_client_pixels(root.0, &roi, &[covered]).unwrap();
        assert!(vision.read(&masked).is_none());
    }
    for (i, keys) in EXPECTED.into_iter().enumerate() {
        let original = image::open(std::env::var_os(format!("ARROW_{}", i + 1)).unwrap())
            .unwrap()
            .into_rgba8();
        let mut page = RgbaImage::from_pixel(1920, 1080, Rgba([28, 50, 92, 255]));
        imageops::replace(&mut page, &original, 293, 411);
        imageops::replace(&mut page, &photo(i % 8), 5, 9);
        let corner = RECT {
            left: 1600,
            top: 40,
            right: 1740,
            bottom: 195,
        };
        let raw = replay_client_pixels(root.0, &page, &[corner]).unwrap();
        let seq = detector.read(&raw).sequence.unwrap();
        assert_eq!(seq.keys(), keys);
        let [x, y, w, h] = seq.0[2].bounds.map(|n| n as i32);
        let (left, top) = (x + w / 2, y + h / 2);
        // This defect may miss the coarse sample grid but it must still veto the row.
        let hole = RECT {
            left,
            top,
            right: left + 1,
            bottom: top + 1,
        };
        let masked = replay_client_pixels(root.0, &page, &[hole]).unwrap();
        let rejected = detector.read(&masked);
        assert!(rejected.sequence.is_none());
        assert_eq!(rejected.reason(), "masked_prompt");
    }
    println!("gdi_offscreen maps=8 prompts=11 masked_rejected=19");
}

#[test]
fn chroma_levels_match_all_cutoffs_at_both_strides() {
    for alpha in [0, 1, 255] {
        let mut row = [255, 1, 90, alpha].repeat(32);
        row.extend([30, 30, 30, alpha].repeat(32));
        row.extend([220, 5, 50, alpha].repeat(32));
        row[94 * 4 + 3] = 255 - alpha;
        for high in 0..=255u8 {
            for chroma in 0..=high {
                row.extend([high, high - chroma, high, alpha]);
                row.extend([high - chroma, high, high, alpha]);
            }
        }
        row.extend([255, 0, 0, alpha]);
        for (step, refine) in [(1, false), (1, true), (2, false)] {
            let mut out = vec![255; row.len() / 4 / step];
            if step == 1 {
                super::levels::<4>(&mut out, &row, refine);
            } else {
                super::levels::<8>(&mut out, &row, refine);
            }
            for (i, &value) in out.iter().enumerate() {
                let p = &row[i * step * 4..];
                let high = p[0].max(p[1]).max(p[2]);
                let chroma = high - p[0].min(p[1]).min(p[2]);
                let mut mask = 0;
                if p[3] != 0 {
                    if refine && high >= 82 && chroma >= 60 {
                        mask = 1;
                        if high >= 125 && chroma >= 92 {
                            mask |= 2;
                        }
                        if high >= 140 && chroma >= 115 {
                            mask |= 4;
                        }
                        if high >= 110 && chroma >= 65 {
                            mask |= 8;
                        }
                    } else if !refine && high >= 133 && chroma >= 81 {
                        mask = 1;
                        if high >= 155 && chroma >= 101 {
                            mask |= 2;
                        }
                        if high >= 177 && chroma >= 139 {
                            mask |= 4;
                        }
                        if step == 1 && high >= 165 && chroma >= 120 {
                            mask |= 8;
                        }
                    }
                }
                assert_eq!(value, mask | (mask << 4));
            }
        }
    }
}
