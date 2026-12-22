//! A single read-only polling policy for execution and editor verification.
//! The caller decides what to do with a completed observation. A deadline is
//! never itself evidence of a miss, and no retry can replay an input action.
use super::*;

#[derive(Debug)]
struct ImageTimeout;
impl std::fmt::Display for ImageTimeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("识图等待超时，未完成有效匹配")
    }
}
impl std::error::Error for ImageTimeout {}

enum Evidence<T> {
    Pending,
    Miss(T),
    ReadFailed(anyhow::Error),
}

impl<T> Evidence<T> {
    fn finish(self) -> Result<T> {
        match self {
            Self::Pending => Err(ImageTimeout.into()),
            Self::Miss(observation) => Ok(observation),
            Self::ReadFailed(error) => Err(error),
        }
    }
}

pub(super) struct Search {
    pub deadline: Instant,
    extra: Option<Duration>,
    pub frames: u32,
    pub completed: u32,
    pub reused: u32,
}

impl Search {
    pub fn new(timeout_ms: u32, follow: bool) -> Self {
        let budget = Duration::from_millis(if timeout_ms == 0 {
            5000
        } else {
            timeout_ms.into()
        });
        Self {
            deadline: Instant::now() + budget,
            frames: 0,
            completed: 0,
            reused: 0,
            extra: (follow && timeout_ms > 0).then_some(budget.min(Duration::from_secs(3))),
        }
    }

    // Evidence is local to this call. In particular, a focus pause/resume
    // retains only timing and counters, never an old success or miss.
    pub fn run<T>(
        &mut self,
        spec: &recognition::Recognition<'_>,
        matcher: &vision::Matcher,
        task_id: Option<u64>,
        mut check: impl FnMut() -> Result<()>,
        mut capture: impl FnMut(&mut dyn FnMut() -> Result<()>) -> Result<RgbaImage>,
        mut observe: impl FnMut(Arc<RgbaImage>, Option<vision::Hit>) -> T,
    ) -> Result<T> {
        let single = spec.timeout_ms.unwrap_or(0) == 0;
        let mut last = Evidence::Pending;
        // Repeated polling still captures and checks the foreground each cycle.
        // Only exact byte-for-byte misses are reusable within this call.
        let mut last_miss: Option<Arc<RgbaImage>> = None;
        let mut stage = "poll";
        loop {
            check()?;
            if Instant::now() >= self.deadline {
                if let Some(extra) = self.extra.take() {
                    self.deadline = Instant::now() + extra;
                    if let Some(id) = task_id {
                        scheduler::phase(id, "识图超时 · 原地复查一次", Some(self.deadline));
                        crate::logging::log_event(
                            "workflow_image",
                            &format!(
                                "event=follow_review frames={} extra_ms={} stage={stage}",
                                self.frames,
                                extra.as_millis()
                            ),
                        );
                    }
                } else {
                    if task_id.is_some() {
                        crate::logging::log_event(
                            "workflow_image",
                            &format!(
                                "event=deadline stage={stage} frames={} completed={} reused={} verified_miss={}",
                                self.frames, self.completed, self.reused, matches!(last, Evidence::Miss(_))
                            ),
                        );
                    }
                    return last.finish();
                }
            }
            // Keep cancellation, a stale binding and loss of focus distinct
            // from a retryable read failure, even inside the capture callback.
            let mut interrupted = false;
            let mut bounded = || {
                if let Err(error) = check() {
                    interrupted = true;
                    return Err(error);
                }
                ensure!(Instant::now() < self.deadline, ImageTimeout);
                Ok(())
            };
            stage = "capture";
            let observed = match capture(&mut bounded) {
                Err(error) => {
                    if interrupted || error.is::<crate::direction::FocusLost>() {
                        return Err(error);
                    }
                    Err(error.context("识图截图阶段失败"))
                }
                Ok(frame) => {
                    self.frames += 1;
                    let frame = Arc::new(frame);
                    stage = "match";
                    let matched = if last_miss.take().as_deref() == Some(frame.as_ref()) {
                        bounded().map(|_| {
                            self.reused += 1;
                            None
                        })
                    } else {
                        locate(frame.clone(), matcher, spec.region, &mut bounded)
                    };
                    match matched {
                        Ok(hit) => Ok((frame, hit)),
                        Err(error)
                            if error.is::<ImageTimeout>()
                                || error.is::<crate::image_match::NoVisibleSearchArea>() =>
                        {
                            Err(error)
                        }
                        Err(error) => return Err(error.context("图像匹配阶段失败")),
                    }
                }
            };
            // A control error from inside the read must propagate before
            // checking again: the stop flag alone loses the focus-loss reason.
            if observed.is_err() {
                last_miss = None;
            }
            match observed {
                Err(error) if error.is::<ImageTimeout>() => continue,
                Err(error) => {
                    check()?;
                    if single {
                        return Err(error);
                    }
                    // Log the start of each uninterrupted read failure.
                    // The final result still carries the most recent cause.
                    if !matches!(last, Evidence::ReadFailed(_)) {
                        crate::logging::log_error(
                            if task_id.is_some() {
                                "workflow_image_read_retry"
                            } else {
                                "workflow_image_verify_read_retry"
                            },
                            &error,
                        );
                    }
                    last = Evidence::ReadFailed(error);
                }
                Ok((frame, hit)) => {
                    check()?;
                    self.completed += 1;
                    let observed = observe(frame.clone(), hit);
                    if hit.is_some() || single {
                        return Ok(observed);
                    }
                    last_miss = (frame.len() <= 32 * 1024 * 1024).then_some(frame);
                    last = Evidence::Miss(observed);
                }
            }
            stage = "poll";
            let remaining = self.deadline.saturating_duration_since(Instant::now());
            wait(
                remaining.min(Duration::from_millis(spec.poll_ms.into())),
                &mut check,
            )?;
        }
    }
}

pub(super) fn wait(duration: Duration, check: &mut impl FnMut() -> Result<()>) -> Result<()> {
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
