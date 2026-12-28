//! Read-only editor verification; shares capture, template preparation and locate
//! with execution, but never prepares foreground input or calls a click method.
use super::*;

pub(super) struct Request {
    pub mode: MatchMode,
    pub pictures: Vec<Picture>,
    pub threshold: u16,
    pub region: Option<Region>,
    pub timeout_ms: u32,
    pub poll_ms: u32,
}

impl Request {
    #[cfg(test)]
    pub fn run(
        &self,
        check: impl FnMut() -> Result<()>,
        mut capture: impl FnMut(&mut dyn FnMut() -> Result<()>) -> Result<RgbaImage>,
    ) -> Result<String> {
        self.run_shared(check, |check| capture(check).map(Arc::new))
    }

    pub fn run_shared(
        &self,
        mut check: impl FnMut() -> Result<()>,
        mut capture: impl FnMut(&mut dyn FnMut() -> Result<()>) -> Result<Arc<RgbaImage>>,
    ) -> Result<String> {
        check()?;
        let spec = recognition::Recognition {
            mode: self.mode,
            pictures: &self.pictures,
            threshold: self.threshold,
            region: self.region,
            timeout_ms: (self.mode == MatchMode::Unique).then_some(self.timeout_ms),
            poll_ms: self.poll_ms,
        };
        spec.validate()?;
        let matcher = spec.prepare(&mut 0, &mut check)?;
        // Match execution's initial repaint settling period. The editor has
        // already been hidden, so its pixels cannot mask the first target frame.
        search::wait(Duration::from_millis(100), &mut check)?;
        let started = Instant::now();
        let mut search = search::Search::new(self.timeout_ms, false);
        let (frame, hit) = search.run(
            &spec,
            &matcher,
            None,
            &mut check,
            &mut capture,
            |frame, hit| (frame, hit),
        )?;
        let frames = search.frames;
        let masked = !crate::image_match::fully_visible(frame.as_raw());
        crate::logging::log_event("workflow_image_verify", &format!(
                "matched={} candidate={:?} score={:?} center={:?} ambiguous={} frame={}x{} frames={frames} masked={masked} templates={} threshold={} region={:?} timeout_ms={} poll_ms={} elapsed_ms={}",
                hit.is_some(), hit.as_ref().map(|h| h.candidate), hit.as_ref().map(|h| h.score), hit.as_ref().map(|h| h.center()),
                hit.as_ref().is_some_and(|h| h.ambiguous), frame.width(), frame.height(),
                self.pictures.len(), self.threshold, self.region, self.timeout_ms, self.poll_ms,
                started.elapsed().as_millis()
            ));
        Ok(match hit {
            Some(h) => format!(
                "{} {:.2}% · 候选图 {} · 中心 {:?} · {:.1} ms（仅验证，未点击）",
                if self.mode == MatchMode::Presence {
                    "图片已出现，可继续下一步"
                } else if self.pictures.len() > 1 {
                    "最高分匹配"
                } else if h.ambiguous {
                    "多个目标，禁止点击"
                } else {
                    "唯一匹配"
                },
                h.score * 100.0,
                h.candidate,
                h.center(),
                started.elapsed().as_secs_f64() * 1000.0
            ),
            None => {
                crate::image_match::record_miss(&frame, true);
                if masked {
                    "未匹配：目标部分区域被遮挡或超出屏幕，请露出待识别区域后重试（未点击）".into()
                } else {
                    "未匹配，请检查模板、相似阈值和限定搜索区域（未点击）".into()
                }
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture(timeout_ms: u32) -> (Request, RgbaImage, RgbaImage) {
        let template = RgbaImage::from_fn(19, 17, |x, y| {
            image::Rgba([
                ((x * 37 + y * 17 + x * y * 7) % 241) as u8,
                ((x * 71 + y * 31) % 251) as u8,
                ((x * 11 + y * 53) % 239) as u8,
                255,
            ])
        });
        let empty = RgbaImage::from_pixel(160, 90, image::Rgba([240, 240, 240, 255]));
        let mut frame = empty.clone();
        image::imageops::replace(&mut frame, &template, 91, 43);
        (
            Request {
                mode: MatchMode::Unique,
                pictures: vec![Picture::from_image("验证模板".into(), &template).unwrap()],
                threshold: 980,
                region: None,
                timeout_ms,
                poll_ms: 50,
            },
            empty,
            frame,
        )
    }

    #[test]
    fn repeated_misses_still_capture_and_recheck_pixels_errors_and_offsets() {
        let (request, empty, target) = fixture(3000);
        let spec = recognition::Recognition {
            pictures: &request.pictures,
            region: Some(Region {
                x: 80,
                y: 35,
                width: 70,
                height: 45,
            }),
            mode: request.mode,
            threshold: request.threshold,
            timeout_ms: Some(request.timeout_ms),
            poll_ms: 1,
        };
        let matcher = spec.prepare(&mut 0, || Ok(())).unwrap();
        let mut changed = empty.clone();
        changed[(82, 37)][3] = 0;
        let mut inputs = [
            Ok(empty.clone()),
            Ok(empty.clone()),
            Ok(changed.clone()),
            Ok(changed.clone()),
            Err(anyhow::anyhow!("capture lost")),
            Ok(changed),
            Ok(target.clone()),
        ]
        .into_iter();
        let mut search = search::Search::new(3000, false);
        let mut notifications = 0;
        let hit = search
            .run(
                &spec,
                &matcher,
                None,
                || Ok(()),
                |_| inputs.next().unwrap().map(Arc::new),
                |_, hit| {
                    notifications += 1;
                    hit
                },
            )
            .unwrap()
            .unwrap();
        assert_eq!(hit.center(), (100, 51));
        assert_eq!(
            (
                search.frames,
                search.completed,
                search.reused,
                notifications
            ),
            (6, 6, 2, 6)
        );
        // Re-entering even this same search must start with a fresh observation.
        let mut inputs = [empty.clone(), empty, target].into_iter();
        search
            .run(
                &spec,
                &matcher,
                None,
                || Ok(()),
                |_| Ok(Arc::new(inputs.next().unwrap())),
                |_, hit| hit,
            )
            .unwrap()
            .unwrap();
        assert_eq!((search.frames, search.completed, search.reused), (9, 9, 3));
    }

    #[test]
    fn verification_retries_after_obscured_and_stale_frames_using_step_region() {
        let (mut request, empty, frame) = fixture(3000);
        request.region = Some(Region {
            x: 80,
            y: 35,
            width: 70,
            height: 45,
        });
        let mut covered = frame.clone();
        for y in 40..65 {
            for x in 90..115 {
                covered.get_pixel_mut(x, y)[3] = 0;
            }
        }
        let mut attempts = 0;
        let result = request
            .run(
                || Ok(()),
                |_| {
                    attempts += 1;
                    Ok(match attempts {
                        1 => covered.clone(),
                        2 => empty.clone(),
                        _ => frame.clone(),
                    })
                },
            )
            .unwrap();
        assert_eq!(attempts, 3);
        assert!(result.starts_with("唯一匹配 100.00%"), "{result}");
        assert!(result.contains("(100, 51)"), "{result}");
        assert!(result.contains("仅验证，未点击"));
    }

    #[test]
    fn single_frame_verification_preserves_region_and_explains_occlusion() {
        let (mut request, _, frame) = fixture(0);
        request.region = Some(Region {
            x: 0,
            y: 0,
            width: 60,
            height: 35,
        });
        let mut attempts = 0;
        let result = request
            .run(
                || Ok(()),
                |_| {
                    attempts += 1;
                    Ok(frame.clone())
                },
            )
            .unwrap();
        assert_eq!(attempts, 1);
        assert!(result.contains("限定搜索区域"));
        request.region = None;
        let mut covered = frame;
        for pixel in covered.pixels_mut() {
            pixel[3] = 0;
        }
        let error = request.run(|| Ok(()), |_| Ok(covered.clone())).unwrap_err();
        assert!(
            format!("{error:#}").contains("放不下任何候选图片"),
            "{error:#}"
        );
    }

    #[test]
    fn verification_uses_the_last_completed_read_at_the_deadline() {
        for case in ["late_hit", "read_failed", "no_frame", "cancel"] {
            let (request, empty, frame) = fixture(300);
            let mut attempts = 0;
            let cancelled = std::cell::Cell::new(false);
            let result = request.run(
                || {
                    ensure!(!cancelled.get(), "fixture cancelled");
                    Ok(())
                },
                |check| {
                    attempts += 1;
                    if attempts == 1 && case != "no_frame" {
                        return Ok(empty.clone());
                    }
                    if attempts == 2 && case == "read_failed" {
                        bail!("fixture read failure");
                    }
                    std::thread::sleep(Duration::from_millis(310));
                    if case == "cancel" {
                        cancelled.set(true);
                    }
                    if case != "late_hit" {
                        check()?;
                        panic!("overdue capture accepted");
                    }
                    Ok(frame.clone())
                },
            );
            match case {
                "late_hit" => assert!(result.unwrap().starts_with("未匹配")),
                "read_failed" => {
                    assert!(format!("{:#}", result.unwrap_err()).contains("fixture read failure"))
                }
                "no_frame" => assert!(result.unwrap_err().to_string().contains("超时")),
                "cancel" => assert!(result
                    .unwrap_err()
                    .to_string()
                    .contains("fixture cancelled")),
                _ => unreachable!(),
            }
        }
    }

    #[test]
    fn unavailable_search_area_is_retried_without_counting_a_miss() {
        let (mut request, empty, frame) = fixture(1500);
        request.region = Some(Region {
            x: 91,
            y: 43,
            width: 19,
            height: 17,
        });
        let mut hidden = empty.clone();
        // Even a visible strip is too small for the template.
        for y in 43..60 {
            hidden[(92, y)][3] = 0;
        }
        let mut frames = [hidden.clone(), frame].into_iter();
        let result = request
            .run(|| Ok(()), |_| Ok(frames.next().unwrap()))
            .unwrap();
        assert!(result.starts_with("唯一匹配"), "{result}");
        request.timeout_ms = 0;
        let result = request.run(|| Ok(()), |_| Ok(hidden.clone())).unwrap_err();
        assert!(format!("{result:#}").contains("遮挡"));
        request.region.as_mut().unwrap().width -= 1;
        let error = request
            .run(|| Ok(()), |_| panic!("invalid region must fail preflight"))
            .unwrap_err();
        assert!(error.to_string().contains("比所有候选图都小"));
    }

    #[test]
    fn verification_retries_capture_errors_but_returns_single_frame_errors() {
        let (mut request, _, frame) = fixture(3000);
        let mut attempts = 0;
        let result = request
            .run(
                || Ok(()),
                |_| {
                    attempts += 1;
                    if attempts == 1 {
                        bail!("截图期间窗口位置或尺寸改变，请重试");
                    }
                    Ok(frame.clone())
                },
            )
            .unwrap();
        assert_eq!(attempts, 2);
        assert!(result.starts_with("唯一匹配"));
        request.timeout_ms = 0;
        let error = request
            .run(|| Ok(()), |_| bail!("fixture capture failed"))
            .unwrap_err();
        assert!(format!("{error:#}").contains("fixture capture failed"));
    }

    #[test]
    fn verification_cancels_during_settling_and_between_frames() {
        let (request, empty, _) = fixture(3000);
        let mut checks = 0;
        let error = request
            .run(
                || {
                    checks += 1;
                    ensure!(checks < 3, "fixture cancelled");
                    Ok(())
                },
                |_| panic!("cancelled preview must not capture"),
            )
            .unwrap_err();
        assert!(error.to_string().contains("fixture cancelled"));

        let captured = std::cell::Cell::new(false);
        let error = request
            .run(
                || {
                    ensure!(!captured.get(), "binding changed");
                    Ok(())
                },
                |_| {
                    captured.set(true);
                    Ok(empty.clone())
                },
            )
            .unwrap_err();
        assert!(format!("{error:#}").contains("binding changed"));
    }

    #[test]
    fn verification_keeps_ambiguity_check_and_respects_timeout() {
        let (request, empty, mut frame) = fixture(0);
        let template = request.pictures[0].decode().unwrap();
        image::imageops::replace(&mut frame, &template, 8, 12);
        let result = request.run(|| Ok(()), |_| Ok(frame.clone())).unwrap();
        assert!(result.starts_with("多个目标，禁止点击"), "{result}");

        let mut timed = request;
        timed.timeout_ms = 1500;
        timed.poll_ms = 5000;
        let mut attempts = 0;
        let result = timed
            .run(
                || Ok(()),
                |_| {
                    attempts += 1;
                    Ok(empty.clone())
                },
            )
            .unwrap();
        assert_eq!(attempts, 1);
        assert!(result.starts_with("未匹配"));
    }
}
