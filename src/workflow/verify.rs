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
    pub fn run(
        &self,
        mut check: impl FnMut() -> Result<()>,
        mut capture: impl FnMut(&mut dyn FnMut() -> Result<()>) -> Result<RgbaImage>,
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
        wait(Duration::from_millis(100), &mut check)?;
        let started = Instant::now();
        let deadline = started
            + Duration::from_millis(u64::from(if self.timeout_ms == 0 {
                5000
            } else {
                self.timeout_ms
            }));
        let mut frames = 0u32;
        loop {
            check()?;
            let mut bounded = || {
                check()?;
                ensure!(
                    Instant::now() < deadline,
                    "验证超时，请保持目标可见或增加最多等待时间"
                );
                Ok(())
            };
            let frame = match capture(&mut bounded) {
                Ok(frame) => frame,
                Err(error) => {
                    check()?;
                    if self.timeout_ms == 0 || Instant::now() >= deadline {
                        return Err(error.context("匹配验证的截图阶段失败"));
                    }
                    crate::logging::log_error("workflow_image_verify_capture_retry", &error);
                    wait(self.retry_delay(deadline), &mut check)?;
                    continue;
                }
            };
            frames += 1;
            let hit = locate(&frame, &matcher, self.region, &mut bounded)
                .context("匹配验证的识图阶段失败")?;
            check()?;
            let masked = frame.pixels().any(|p| p.0[3] == 0);
            if hit.is_none() && self.timeout_ms != 0 && Instant::now() < deadline {
                wait(self.retry_delay(deadline), &mut check)?;
                if Instant::now() < deadline {
                    continue;
                }
            }
            crate::logging::log_event("workflow_image_verify", &format!(
                "matched={} score={:?} center={:?} ambiguous={} frame={}x{} frames={frames} masked={masked} templates={} threshold={} region={:?} timeout_ms={} poll_ms={} elapsed_ms={}",
                hit.is_some(), hit.as_ref().map(|h| h.score), hit.as_ref().map(|h| h.center()),
                hit.as_ref().is_some_and(|h| h.ambiguous), frame.width(), frame.height(),
                self.pictures.len(), self.threshold, self.region, self.timeout_ms, self.poll_ms,
                started.elapsed().as_millis()
            ));
            return Ok(match hit {
                Some(h) => format!(
                    "{} {:.2}% · 中心 {:?} · {:.1} ms（仅验证，未点击）",
                    if self.mode == MatchMode::Presence {
                        "图片已出现，可继续下一步"
                    } else if h.ambiguous {
                        "多个目标，禁止点击"
                    } else {
                        "唯一匹配"
                    },
                    h.score * 100.0,
                    h.center(),
                    started.elapsed().as_secs_f64() * 1000.0
                ),
                None => {
                    crate::image_match::record_miss(&frame, true);
                    if masked {
                        "未匹配：目标部分区域被遮挡或超出屏幕，请露出待识别区域后重试（未点击）"
                            .into()
                    } else {
                        "未匹配，请检查模板、相似阈值和限定搜索区域（未点击）".into()
                    }
                }
            });
        }
    }

    fn retry_delay(&self, deadline: Instant) -> Duration {
        Duration::from_millis(u64::from(self.poll_ms.clamp(50, 5000)))
            .min(deadline.saturating_duration_since(Instant::now()))
    }
}

fn wait(duration: Duration, check: &mut impl FnMut() -> Result<()>) -> Result<()> {
    let deadline = Instant::now() + duration;
    loop {
        check()?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(());
        }
        std::thread::sleep(remaining.min(Duration::from_millis(10)));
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
        let result = request.run(|| Ok(()), |_| Ok(covered.clone())).unwrap();
        assert!(result.contains("被遮挡"), "{result}");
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
