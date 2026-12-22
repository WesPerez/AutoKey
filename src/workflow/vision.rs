//! Both monitoring and workflow recognition use the Screen Watch detector.
//! A multi-image step chooses the strongest alternative across all visible regions.
use super::MatchMode;
use crate::image_match::{rgb_frame, run_detection, MATCH_GATE};
use anyhow::{ensure, Result};
use image::RgbaImage;
use screen_watch_detector::detect::{PreparedDetector, RgbFrame};
use std::sync::Arc;

#[derive(Clone, Copy, Debug)]
pub struct Hit {
    pub candidate: usize,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub score: f64,
    pub ambiguous: bool,
}
impl Hit {
    pub fn center(self) -> (i32, i32) {
        (
            (self.x + self.width / 2) as i32,
            (self.y + self.height / 2) as i32,
        )
    }
}

#[derive(Clone)]
pub struct Template {
    rgb: RgbFrame,
}
impl Template {
    pub fn new(image: &RgbaImage) -> Result<Self> {
        Self::for_mode(image.clone(), MatchMode::Unique)
    }
    pub(super) fn for_mode(image: RgbaImage, mode: MatchMode) -> Result<Self> {
        if mode == MatchMode::Presence {
            return Ok(Self {
                rgb: rgb_frame(image),
            });
        }
        ensure!(
            image.width() >= 3 && image.height() >= 3,
            "模板至少需要 3 × 3 像素"
        );
        ensure!(
            image.width() <= 512 && image.height() <= 512,
            "模板过大，请截取不超过 512 × 512 像素的目标"
        );
        let rgb = rgb_frame(image);
        // A uniformly colored click target cannot identify a unique location.
        // Faint but textured images are valid, just as they are for monitoring.
        ensure!(
            rgb.has_luminance_detail(),
            "模板缺少纹理，请框选包含文字或边缘的区域"
        );
        Ok(Self { rgb })
    }
    #[cfg(test)]
    pub fn find(
        &self,
        image: &RgbaImage,
        threshold: u16,
        check: impl FnMut() -> Result<()>,
    ) -> Result<Option<Hit>> {
        Matcher::prepare(std::slice::from_ref(self), threshold)?.find(image, check)
    }
}

pub struct Matcher {
    prepared: Arc<PreparedDetector>,
    count: usize,
    mode: MatchMode,
}
impl Matcher {
    #[cfg(test)]
    pub fn prepare(templates: &[Template], threshold: u16) -> Result<Self> {
        Self::for_mode(templates, threshold, MatchMode::Unique)
    }
    #[cfg(test)]
    pub(super) fn for_mode(
        templates: &[Template],
        threshold: u16,
        mode: MatchMode,
    ) -> Result<Self> {
        Self::from_templates(templates.to_vec(), threshold, mode)
    }
    pub(super) fn from_templates(
        templates: Vec<Template>,
        threshold: u16,
        mode: MatchMode,
    ) -> Result<Self> {
        let count = templates.len();
        let prepared = crate::image_match::prepare(
            templates
                .into_iter()
                .enumerate()
                .map(|(i, t)| (i as u64 + 1, t.rgb)),
            threshold,
        )?
        .ok_or_else(|| anyhow::anyhow!("请添加识图模板"))?;
        Ok(Self {
            prepared,
            count,
            mode,
        })
    }
    pub fn len(&self) -> usize {
        self.count
    }
    #[cfg(test)]
    pub fn find(
        &self,
        image: &RgbaImage,
        check: impl FnMut() -> Result<()>,
    ) -> Result<Option<Hit>> {
        self.find_shared(Arc::new(image.clone()), check)
    }

    pub(super) fn find_shared(
        &self,
        frame: Arc<RgbaImage>,
        mut check: impl FnMut() -> Result<()>,
    ) -> Result<Option<Hit>> {
        check()?;
        let prepared = self.prepared.clone();
        let unique = self.mode == MatchMode::Unique;
        use crate::image_match::ScanMode;
        let mode = if unique {
            ScanMode::Click
        } else {
            ScanMode::Presence
        };
        let hits = run_detection(
            MATCH_GATE.clone(),
            move || crate::image_match::scan_visible(&prepared, frame.as_ref(), mode, &[]),
            &mut check,
        )??;
        let hits = hits.into_iter().map(|(h, ambiguous)| Hit {
            candidate: h.target_id.parse().expect("numeric workflow template id"),
            x: h.box_xyxy[0],
            y: h.box_xyxy[1],
            width: h.box_xyxy[2] - h.box_xyxy[0],
            height: h.box_xyxy[3] - h.box_xyxy[1],
            score: h.score as f64,
            ambiguous,
        });
        Ok(select_hit(hits, unique && self.count == 1))
    }
}

fn select_hit(hits: impl Iterator<Item = Hit>, single_click: bool) -> Option<Hit> {
    // Use the configured order only for exact ties. Never compare template
    // coordinates or require a score margin between alternative images.
    let mut hits = hits.peekable();
    if !single_click {
        return hits.max_by(|a, b| {
            a.score
                .total_cmp(&b.score)
                .then_with(|| b.candidate.cmp(&a.candidate))
        });
    }
    // A single-image click still checks for copies across visible regions.
    let first = hits.next()?;
    if hits.peek().is_none() {
        return Some(first);
    }
    let hits = std::iter::once(first).chain(hits).collect::<Vec<_>>();
    let mut best = hits
        .iter()
        .copied()
        .max_by(|a, b| a.score.total_cmp(&b.score))?;
    best.ambiguous |= hits.iter().any(|h| {
        best.score - h.score < 0.03
            && (h.ambiguous
                || h.x >= best.x + best.width
                || best.x >= h.x + h.width
                || h.y >= best.y + best.height
                || best.y >= h.y + h.height)
    });
    Some(best)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn pattern() -> RgbaImage {
        RgbaImage::from_fn(13, 19, |x, y| {
            let v = ((x * 37 + y * 13 + x * y * 7) % 241) as u8;
            image::Rgba([v, v, v, 255])
        })
    }
    #[test]
    fn shifted_brightness_and_unaligned_position() {
        let template = pattern();
        let mut frame = RgbaImage::from_pixel(160, 90, image::Rgba([255, 255, 255, 255]));
        let light = RgbaImage::from_fn(13, 19, |x, y| {
            let v = template.get_pixel(x, y)[0] / 2 + 60;
            image::Rgba([v, v, v, 255])
        });
        image::imageops::replace(&mut frame, &light, 73, 31);
        let hit = Template::new(&template)
            .unwrap()
            .find(&frame, 980, || Ok(()))
            .unwrap()
            .unwrap();
        assert_eq!((hit.x, hit.y, hit.center()), (73, 31, (79, 40)));
        assert!(!hit.ambiguous);
    }
    #[test]
    fn duplicate_targets_are_ambiguous_and_blank_is_not_a_match() {
        let template = pattern();
        let matcher = Template::new(&template).unwrap();
        let mut frame = RgbaImage::from_pixel(140, 70, image::Rgba([255, 255, 255, 255]));
        assert!(matcher.find(&frame, 950, || Ok(())).unwrap().is_none());
        image::imageops::replace(&mut frame, &template, 9, 12);
        image::imageops::replace(&mut frame, &template, 90, 21);
        assert!(
            matcher
                .find(&frame, 950, || Ok(()))
                .unwrap()
                .unwrap()
                .ambiguous
        );
        assert!(Template::new(&RgbaImage::from_pixel(20, 20, image::Rgba([255; 4]))).is_err());
    }
    #[test]
    fn alternatives_report_the_candidate_and_use_the_first_for_equal_scores() {
        let a = pattern();
        let b = image::imageops::rotate90(&a);
        let pair = [&a, &b].map(|im| Template::new(im).unwrap());
        let matcher = Matcher::prepare(&pair, 980).unwrap();
        for (im, candidate) in [(&a, 1), (&b, 2)] {
            let mut frame = RgbaImage::from_pixel(97, 57, image::Rgba([255; 4]));
            image::imageops::replace(&mut frame, im, 54, 20);
            let hit = matcher.find(&frame, || Ok(())).unwrap().unwrap();
            assert_eq!((hit.candidate, hit.x, hit.y), (candidate, 54, 20));
            assert!(!hit.ambiguous);
            let repeated = [im, im].map(|i| Template::new(i).unwrap());
            let same = Matcher::prepare(&repeated, 980).unwrap();
            let winner = same.find(&frame, || Ok(())).unwrap().unwrap();
            assert!(!winner.ambiguous);
            assert_eq!(winner.candidate, 1);
        }
    }
    #[test]
    fn three_alternatives_use_the_best_score_even_for_tiny_differences() {
        let hit = |candidate, score: f32| Hit {
            candidate,
            score: score.into(),
            x: candidate as u32 * 12,
            y: 10,
            width: 8,
            height: 9,
            ambiguous: false,
        };
        for (score, expected) in [(0.90, 3), (0.9499, 3), (0.95, 1), (0.9501, 1)] {
            let hits = [hit(3, 0.95), hit(2, 0.71), hit(1, score)];
            let chosen = select_hit(hits.into_iter(), false).unwrap();
            assert_eq!(chosen.candidate, expected);
            assert!(!chosen.ambiguous);
        }
    }
    #[test]
    fn alternatives_do_not_let_weaker_duplicates_veto_the_clear_winner() {
        let a = pattern();
        let b = image::imageops::rotate90(&a);
        let mut weaker = a.clone();
        for (i, pixel) in weaker.pixels_mut().enumerate() {
            if i % 13 == 0 {
                *pixel = image::Rgba([255 - pixel[0], 255 - pixel[1], 255 - pixel[2], 255]);
            }
        }
        let mut frame = RgbaImage::from_pixel(132, 50, image::Rgba([255; 4]));
        for x in [5, 44] {
            image::imageops::replace(&mut frame, &weaker, x, 15);
        }
        let weak = Template::new(&a)
            .unwrap()
            .find(&frame, 750, || Ok(()))
            .unwrap()
            .unwrap();
        assert!(weak.score < 0.97 && weak.ambiguous, "{weak:?}");
        image::imageops::replace(&mut frame, &b, 99, 12);
        for pair in [[&a, &b], [&b, &a]] {
            let templates = pair.map(|im| Template::new(im).unwrap());
            let matcher = Matcher::prepare(&templates, 750).unwrap();
            let best = matcher.find(&frame, || Ok(())).unwrap().unwrap();
            assert_eq!((best.x, best.y), (99, 12));
            assert!(!best.ambiguous, "{best:?}");
        }
    }
    #[test]
    fn perfect_later_image_keeps_a_brightness_shifted_tie_in_config_order() {
        let a = RgbaImage::from_fn(32, 32, |x, y| {
            let v = if (x + y) % 2 == 0 { 32 } else { 96 };
            image::Rgba([v, v, v, 255])
        });
        let b = pattern();
        let mut frame = RgbaImage::from_pixel(200, 100, image::Rgba([255; 4]));
        let shifted = image::imageops::brighten(&a, 32);
        image::imageops::replace(&mut frame, &shifted, 46, 17);
        image::imageops::replace(&mut frame, &b, 119, 32);
        for mode in [MatchMode::Unique, MatchMode::Presence] {
            let pair = [&a, &b].map(|im| Template::new(im).unwrap());
            let matcher = Matcher::for_mode(&pair, 600, mode).unwrap();
            let best = matcher.find(&frame, || Ok(())).unwrap().unwrap();
            assert_eq!((best.candidate, best.score), (1, 1.));
            let mut masked = frame.clone();
            for y in 0..100 {
                masked[(52, y)][3] = 0;
            }
            let best = matcher.find(&masked, || Ok(())).unwrap().unwrap();
            assert_eq!((best.candidate, best.x, best.y), (2, 119, 32));
        }
    }

    #[test]
    fn matching_is_interruptible() {
        assert!(Template::new(&pattern())
            .unwrap()
            .find(&RgbaImage::new(200, 200), 950, || anyhow::bail!("cancel"))
            .is_err());
    }
    #[test]
    #[ignore = "release timing on synthetic client frames"]
    fn benchmark_alternatives() {
        fn texture(w: u32, h: u32, mut seed: u32) -> RgbaImage {
            RgbaImage::from_fn(w, h, |_, _| {
                let mut byte = || {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    seed as u8
                };
                image::Rgba([byte(), byte(), byte(), 255])
            })
        }
        let a = texture(80, 86, 71);
        let b = texture(80, 86, 103);
        let templates = [&a, &b].map(|t| Template::new(t).unwrap());
        let click = Matcher::prepare(&templates, 600).unwrap();
        let presence = Matcher::for_mode(&templates, 600, MatchMode::Presence).unwrap();
        let mut noisy = b.clone();
        for (i, pixel) in noisy.pixels_mut().enumerate() {
            if i % 7 == 0 {
                for c in &mut pixel.0[..3] {
                    *c = 255 - *c;
                }
            }
        }
        for (name, template, expected) in [
            ("A", Some(&a), Some(1)),
            ("B", Some(&b), Some(2)),
            ("noisy", Some(&noisy), Some(2)),
            ("none", None, None),
        ] {
            let mut frame = texture(2049, 1152, 113);
            if let Some(im) = template {
                image::imageops::replace(&mut frame, im, 820, 617);
            }
            for (kind, matcher) in [("click", &click), ("presence", &presence)] {
                let start = std::time::Instant::now();
                let hit = matcher.find(&frame, || Ok(())).unwrap();
                println!(
                    "probe {kind} {name} elapsed={:?} hit={hit:?}",
                    start.elapsed()
                );
                assert_eq!(
                    hit.map(|h| (h.candidate, h.x, h.y)),
                    expected.map(|id| (id, 820, 617))
                );
            }
        }
    }
    #[test]
    #[ignore = "release benchmark; synthetic pixels only"]
    fn benchmark_shared_click_matcher() {
        let template = pattern();
        let matcher = Matcher::prepare(&[Template::new(&template).unwrap()], 950).unwrap();
        let mut frame = RgbaImage::from_fn(1920, 1080, |x, y| {
            let v = ((x * 177 + y * 127 + (x * y) % 251) % 256) as u8;
            image::Rgba([v, v, v, 255])
        });
        image::imageops::replace(&mut frame, &template, 1387, 727);
        let start = std::time::Instant::now();
        let hit = matcher.find(&frame, || Ok(())).unwrap().unwrap();
        assert_eq!((hit.x, hit.y), (1387, 727));
        assert!(!hit.ambiguous);
        println!(
            "shared_click_1920x1080_ms={:.3}",
            start.elapsed().as_secs_f64() * 1000.0
        );
    }
}
