use super::*;
use std::time::Duration;

const SIZE: (u32, u32) = (352, 80);
const CARDINALS: [u16; 4] = [RIGHT, DOWN, LEFT, UP];

// Draw independent polygons in screen coordinates. No matching templates,
// screenshots or pre-classified directions are passed to the detector.
pub(crate) fn animated(keys: [u16; 4], angles: [Option<f32>; 4]) -> RgbaImage {
    let mut image = RgbaImage::from_pixel(SIZE.0, SIZE.1, Rgba([23, 44, 74, 255]));
    draw(&mut image, &keys, 20);
    for (slot, angle) in angles.into_iter().enumerate() {
        let Some(angle) = angle else { continue };
        let (sin, cos) = angle.to_radians().sin_cos();
        let cx = 42 + 88 * slot as u32;
        for y in 12..68 {
            for x in cx - 28..cx + 28 {
                let (dx, dy) = (x as f32 + 0.5 - cx as f32, y as f32 - 39.5);
                let u = cos * dx + sin * dy;
                let v = (cos * dy - sin * dx).abs();
                let head = (9.0..=21.0).contains(&u) && v <= (22.0 - u) * 0.84;
                let stem = (-21.0..9.0).contains(&u) && v < 4.5;
                image[(x, y)] = if head || stem {
                    Rgba([
                        (250. + 10. * u.min(0.)) as u8,
                        (250. - 10. * u.max(0.)) as u8,
                        8,
                        255,
                    ])
                } else {
                    Rgba([23, 44, 74, 255])
                };
            }
        }
    }
    image
}

fn pose(key: u16, frame: i32, sign: f32) -> f32 {
    let target = CARDINALS.iter().position(|k| *k == key).unwrap() as f32 * 90.;
    let offset = match frame {
        0 => 14.,
        1 => 0.,
        2 => -14.,
        i => (i - 1) as f32 * 14.,
    };
    target + offset * sign
}

pub(crate) fn staggered(keys: [u16; 4], mask: u8, frame: i32, sign: f32) -> RgbaImage {
    animated(
        keys,
        std::array::from_fn(|i| {
            let direction = if i % 2 == 0 { sign } else { -sign };
            (mask & (1 << i) != 0).then(|| pose(keys[i], frame - 4 - i as i32 * 2, direction))
        }),
    )
}

#[test]
fn fixed_arrows_need_125_ms_and_reset_after_a_gap_over_75_ms() {
    let mut detector = Detector::default();
    let row = detector.read(&prompt(&CARDINALS)).sequence.unwrap();
    let began = Instant::now();

    let mut confirmation = Confirmation::default();
    assert!(confirmation.observe(row, (470, 150), began).is_none());
    assert!(confirmation
        .observe(row, (470, 150), began + Duration::from_millis(75))
        .is_none());
    assert!(confirmation
        .observe(row, (470, 150), began + Duration::from_millis(124))
        .is_none());
    assert_eq!(
        confirmation
            .observe(row, (470, 150), began + Duration::from_millis(125))
            .map(Sequence::keys),
        Some(CARDINALS),
        "the 125 ms minimum is inclusive"
    );

    let mut confirmation = Confirmation::default();
    assert!(confirmation.observe(row, (470, 150), began).is_none());
    assert!(confirmation
        .observe(row, (470, 150), began + Duration::from_millis(76))
        .is_none());
    assert!(confirmation
        .observe(row, (470, 150), began + Duration::from_millis(126))
        .is_none());
    assert_eq!(
        confirmation
            .observe(row, (470, 150), began + Duration::from_millis(176))
            .map(Sequence::keys),
        None,
        "a 76 ms gap restarts the stable period"
    );
    assert_eq!(
        confirmation
            .observe(row, (470, 150), began + Duration::from_millis(201))
            .map(Sequence::keys),
        Some(CARDINALS),
        "125 ms after the reset, the row confirms"
    );
}

#[test]
fn staggered_reversals_in_every_pair_of_slots_and_both_rotation_senses() {
    let mut detector = Detector::default();
    let began = Instant::now();
    let mut count = 0;
    for mask in 1u8..16 {
        let variants = if mask.count_ones() == 2 { 16 } else { 4 };
        for variant in 0..variants {
            let mut keys = std::array::from_fn(|i| CARDINALS[(i + variant) % 4]);
            let mut pair = variant;
            for (slot, key) in keys.iter_mut().enumerate() {
                if mask.count_ones() == 2 && mask & (1 << slot) != 0 {
                    *key = CARDINALS[pair % 4];
                    pair /= 4;
                }
            }
            for sign in [-1., 1.] {
                let mut tracker = Confirmation::default();
                let mut answer = None;
                let last = 7 + 2 * (7 - mask.leading_zeros()) as i32;
                for frame in 0..=last {
                    let im = staggered(keys, mask, frame, sign);
                    let found = detector.read(&im);
                    let seq = found.sequence.unwrap_or_else(|| {
                        panic!(
                            "mask={mask:04b} sign={sign} variant={variant} frame={frame} {found:?}"
                        )
                    });
                    assert!(seq.rotating());
                    answer = tracker.observe(
                        seq,
                        SIZE,
                        began + Duration::from_millis(frame as u64 * 25),
                    );
                    if answer.is_some() {
                        assert_eq!(frame, last, "early answer mask={mask:04b}");
                    }
                }
                assert_eq!(
                    answer.map(Sequence::keys),
                    Some(keys),
                    "mask={mask:04b} sign={sign} variant={variant}"
                );
                count += 1;
            }
        }
    }
    assert_eq!(count, 264);
}

#[test]
fn regular_rotation_then_pause_does_not_authorize_an_answer() {
    let mut detector = Detector::default();
    let mut tracker = Confirmation::default();
    let began = Instant::now();
    for frame in 0..72 {
        let angle = (frame.min(48) as f32 * 15.) % 360.;
        let image = animated(CARDINALS, [Some(angle), Some(-angle), None, None]);
        let found = detector.read(&image);
        let seq = found
            .sequence
            .unwrap_or_else(|| panic!("frame={frame} {found:?}"));
        assert!(tracker
            .observe(seq, SIZE, began + Duration::from_millis(frame * 25))
            .is_none());
    }
}

#[test]
fn moving_row_rejects_occlusion_extra_symbols_and_two_rows() {
    let mut detector = Detector::default();
    let mut image = staggered(CARDINALS, 0b0110, 3, 1.);
    let seq = detector.read(&image).sequence.unwrap();
    let mut page = RgbaImage::from_pixel(470, 160, Rgba([23, 44, 74, 255]));
    imageops::replace(&mut page, &image, 0, 0);
    imageops::replace(&mut page, &image, 0, 80);
    assert_eq!(detector.read(&page).conflict, Some("multiple_rows"));
    let mut five = prompt(&[UP; 5]);
    imageops::replace(&mut five, &image, 0, 0);
    assert_eq!(detector.read(&five).conflict, Some("extra_symbol"));
    image[(seq.0[1].x(), seq.0[1].y())].0[3] = 0;
    assert_eq!(detector.read(&image).conflict, Some("masked_prompt"));
}
