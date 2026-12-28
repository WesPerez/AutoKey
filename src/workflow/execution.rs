//! Serial input execution with explicit yield points at read-only image waits.
use super::*;
use search::Search;

// Keep the original recipient for every held key, even after a later mouse step.
// The guard releases in reverse order on cancellation, errors and unwinding.
struct HeldKeys {
    target: crate::window::BoundWindow,
    keys: Vec<(u16, crate::input::AutomaticReceiver)>,
}
impl HeldKeys {
    fn down(&mut self, receiver: crate::input::AutomaticReceiver, vk: u16) -> Result<()> {
        ensure!(
            !self.keys.iter().any(|(key, _)| *key == vk),
            "该按键已按住，请先添加松开事件"
        );
        receiver.down(&self.target, vk, false)?;
        self.keys.push((vk, receiver));
        Ok(())
    }
    fn up(&mut self, vk: u16) -> Result<()> {
        let index = self
            .keys
            .iter()
            .rposition(|(key, _)| *key == vk)
            .context("该按键尚未由当前任务按下")?;
        self.keys[index].1.up(&self.target, vk)?;
        self.keys.remove(index);
        Ok(())
    }
    fn release_all(&mut self) -> Result<()> {
        let mut first_error = None;
        for index in (0..self.keys.len()).rev() {
            let (vk, receiver) = self.keys[index];
            match receiver.up(&self.target, vk) {
                Ok(()) => {
                    self.keys.remove(index);
                }
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        first_error.map_or(Ok(()), Err)
    }
}
impl Drop for HeldKeys {
    fn drop(&mut self) {
        if let Err(error) = self.release_all() {
            crate::logging::log_error("workflow_release", &error);
        }
    }
}

struct Control<'a> {
    commands: &'a Receiver<AppCommand>,
    follow: Option<(&'a crate::navigation::Continuation, &'a OutputGate)>,
    binding: &'a Arc<WindowBinding>,
    snapshot: BindingSnapshot,
    pub exit: bool,
    stopped: bool,
    stop_all: bool,
    task_id: u64,
    pending: Vec<AppCommand>,
    last_identity: Instant,
}
impl Control<'_> {
    fn check(&mut self) -> Result<()> {
        loop {
            match self.commands.try_recv() {
                Ok(AppCommand::Exit) | Err(TryRecvError::Disconnected) => {
                    self.exit = true;
                    self.stopped = true;
                }
                Ok(AppCommand::Stop | AppCommand::StopWorkflow | AppCommand::ToggleWorkflow) => {
                    self.stopped = true;
                    self.stop_all = true;
                }
                Ok(AppCommand::StopTask(id) | AppCommand::ToggleTask(id)) if id == self.task_id => {
                    self.stopped = true
                }
                Ok(
                    command @ (AppCommand::StartTask(_)
                    | AppCommand::StartTaskShortcut(..)
                    | AppCommand::ToggleTask(_)
                    | AppCommand::StopTask(_)
                    | AppCommand::RunTaskOnce(_)
                    | AppCommand::RunNavigationTask(..)
                    | AppCommand::StartWorkflow
                    | AppCommand::RunWorkflowStep(..)),
                ) => self.pending.push(command),
                Ok(AppCommand::BindingChanged) => ensure!(
                    self.binding.is_current(&self.snapshot),
                    "绑定目标已更改，任务已停止"
                ),
                Ok(
                    AppCommand::Start
                    | AppCommand::ResumeAutomatic { .. }
                    | AppCommand::StartAutomaticShortcut(_)
                    | AppCommand::StopAutomatic
                    | AppCommand::ToggleRunning,
                ) => {}
                Err(TryRecvError::Empty) => break,
            }
            if self.stopped {
                break;
            }
        }
        ensure!(!self.stopped, "任务已停止");
        if let Some((follow, output)) = self.follow {
            if let Err(reason) = follow.check(output, self.binding, &self.snapshot) {
                self.stopped = true;
                return Err(reason);
            }
        }
        if self.last_identity.elapsed() >= Duration::from_millis(50) {
            self.last_identity = Instant::now();
            ensure!(
                self.binding.is_current(&self.snapshot),
                "绑定窗口已失效或更改"
            );
        }
        Ok(())
    }
    fn wait(&mut self, ms: u32) -> Result<()> {
        search::wait(Duration::from_millis(ms.into()), &mut || self.check())
    }

    // Sample exactly once per press. The key interval and the step delay
    // start after release, independently of how this task was launched.
    fn finish_tap(&mut self, held: &mut HeldKeys, vk: u16) -> Result<()> {
        let planned_ms = crate::direction::tap_ms(vk);
        let pressed = Instant::now();
        let wait = self.wait(planned_ms);
        held.up(vk)?;
        wait?;
        if let Some((request, _)) = self.follow {
            crate::logging::log_event(
                "workflow_keyboard",
                &format!(
                    "event=tap_released nav_run={} planned_ms={planned_ms} actual_ms={} since_submit_ms={}",
                    request.run, pressed.elapsed().as_millis(), request.submitted.elapsed().as_millis()
                ),
            );
        }
        Ok(())
    }
}

// Focus handling belongs to execution. The editor never acquires a
// foreground lease or schedules a second review.
struct SearchWindow {
    search: Search,
    focus_left: Duration,
}
impl SearchWindow {
    fn new(timeout_ms: u32, follow: bool) -> Self {
        Self {
            search: Search::new(timeout_ms, follow),
            focus_left: FOCUS_GRACE,
        }
    }

    fn probe(
        &mut self,
        action: &Action,
        matcher: &vision::Matcher,
        control: &mut Control<'_>,
        capture: &mut impl FnMut(
            &BindingSnapshot,
            &mut dyn FnMut() -> Result<()>,
        ) -> Result<Arc<RgbaImage>>,
    ) -> Result<Option<((u32, u32), vision::Hit)>> {
        let spec = action.recognition().context("缺少识图配置")?;
        let timeout_ms = spec.timeout_ms.context("缺少识图超时")?;
        let proceed = action.continue_on_miss();
        let started = Instant::now();
        scheduler::phase(
            control.task_id,
            "等待画面刷新",
            Some(started + Duration::from_millis(100)),
        );
        let settled = control.wait(100);
        self.search.deadline += started.elapsed();
        settled?;
        scheduler::phase(control.task_id, "寻找图像", Some(self.search.deadline));
        crate::logging::log_event("workflow_image", &format!(
            "event=search_started templates={} threshold={} timeout_ms={timeout_ms} poll_ms={} region={:?} continue_on_miss={proceed}",
            matcher.len(), spec.threshold, spec.poll_ms, spec.region
        ));
        let snap = control.snapshot.clone();
        self.search.run(
            &spec,
            matcher,
            Some(control.task_id),
            || {
                control.check()?;
                if let Action::ImageClick { click, .. } = action {
                    platform::ensure_image_foreground(&snap, click)?;
                }
                Ok(())
            },
            |check| capture(&snap, check),
            |frame, hit| {
                if hit.is_none() {
                    crate::image_match::record_miss(&frame, true);
                }
                hit.map(|hit| (frame.dimensions(), hit))
            },
        )
    }
}

#[cfg(test)]
pub fn execute(
    workflow: &Workflow,
    commands: &Receiver<AppCommand>,
    binding: &Arc<WindowBinding>,
    snapshot: BindingSnapshot,
    output: &Arc<OutputGate>,
    status: &RwLock<String>,
) -> bool {
    execute_task(workflow, commands, binding, snapshot, output, status, 0).exit
}

#[derive(Debug)]
pub(super) enum Progress {
    Complete,
    Waiting(Instant),
}

/// Owned by one schedule. No input leases or current recipients survive a yield.
#[derive(Default)]
pub(super) struct Round {
    pub(super) follow: Option<crate::navigation::Continuation>,
    prepared: Vec<Option<vision::Matcher>>,
    waiting: Option<Waiting>,
    paused: Option<PausedSearch>,
}

// Only a timed, read-only probe can yield here. Never retain pixels, a hit,
// an input recipient or a lease across a foreground change.
struct PausedSearch {
    index: usize,
    since: Instant,
    paused_at: Instant,
    window: SearchWindow,
}
impl PausedSearch {
    fn resume(mut self) -> Result<SearchWindow> {
        let elapsed = self.paused_at.elapsed();
        let expired = elapsed > self.window.focus_left;
        crate::logging::log_event(
            "workflow_image",
            &format!(
                "event=focus_returned waited_ms={} frames={} expired={expired}",
                elapsed.as_millis(),
                self.window.search.frames
            ),
        );
        ensure!(!expired, "累计失焦超过 5 秒，跳过本轮");
        self.window.search.deadline += elapsed;
        self.window.focus_left -= elapsed;
        Ok(self.window)
    }
}
const FOCUS_GRACE: Duration = Duration::from_secs(5);
const FOCUS_POLL: Duration = Duration::from_millis(100);

struct Waiting {
    index: usize,
    since: Instant,
    miss: Option<Arc<RgbaImage>>,
}
impl Round {
    #[cfg(test)]
    pub fn detector_count(&self) -> usize {
        self.prepared.iter().flatten().count()
    }
    pub fn is_waiting(&self) -> bool {
        self.waiting.is_some() || self.awaiting_focus()
    }
    pub fn awaiting_focus(&self) -> bool {
        self.paused.is_some()
    }
    #[cfg(test)]
    pub fn expire_focus_wait(&mut self) {
        self.paused.as_mut().unwrap().paused_at -= FOCUS_GRACE;
    }
    pub fn cached_bytes(&self) -> usize {
        self.waiting
            .as_ref()
            .and_then(|w| w.miss.as_ref())
            .map_or(0, |f| f.len())
    }
    pub fn discard_frame(&mut self) {
        if let Some(w) = &mut self.waiting {
            w.miss = None;
        }
    }
}

pub(super) struct Outcome {
    pub exit: bool,
    pub stopped: bool,
    pub stop_all: bool,
    pub pending: Vec<AppCommand>,
    // A skipped search can end the navigation handoff without authorizing
    // any further workflow step. Input errors and cancellation cannot.
    pub image_miss: bool,
    pub result: std::result::Result<Progress, String>,
}
#[cfg(test)]
pub(super) fn execute_task(
    workflow: &Workflow,
    commands: &Receiver<AppCommand>,
    binding: &Arc<WindowBinding>,
    snapshot: BindingSnapshot,
    output: &Arc<OutputGate>,
    status: &RwLock<String>,
    task_id: u64,
) -> Outcome {
    execute_with_capture(
        workflow,
        commands,
        binding,
        snapshot,
        output,
        status,
        task_id,
        |snapshot, check| platform::capture(binding, snapshot, check),
    )
}

#[allow(clippy::too_many_arguments)]
#[cfg(test)]
pub(super) fn execute_with_capture(
    workflow: &Workflow,
    commands: &Receiver<AppCommand>,
    binding: &Arc<WindowBinding>,
    snapshot: BindingSnapshot,
    output: &Arc<OutputGate>,
    status: &RwLock<String>,
    task_id: u64,
    mut capture: impl FnMut(&BindingSnapshot, &mut dyn FnMut() -> Result<()>) -> Result<RgbaImage>,
) -> Outcome {
    execute_slice_with_wait_capture(
        workflow,
        &mut Round::default(),
        commands,
        binding,
        snapshot,
        output,
        status,
        task_id,
        &mut |snap, check| capture(snap, check).map(Arc::new),
        None,
    )
}

#[allow(clippy::too_many_arguments)]
#[cfg(test)]
pub(super) fn execute_slice(
    workflow: &Workflow,
    round: &mut Round,
    commands: &Receiver<AppCommand>,
    binding: &Arc<WindowBinding>,
    snapshot: BindingSnapshot,
    output: &Arc<OutputGate>,
    status: &RwLock<String>,
    task_id: u64,
    mut capture: impl FnMut(&BindingSnapshot, &mut dyn FnMut() -> Result<()>) -> Result<RgbaImage>,
) -> Outcome {
    execute_slice_with_wait_capture(
        workflow,
        round,
        commands,
        binding,
        snapshot,
        output,
        status,
        task_id,
        &mut |snap, check| capture(snap, check).map(Arc::new),
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn execute_slice_with_wait_capture<'a>(
    workflow: &Workflow,
    round: &mut Round,
    commands: &Receiver<AppCommand>,
    binding: &Arc<WindowBinding>,
    snapshot: BindingSnapshot,
    output: &Arc<OutputGate>,
    status: &RwLock<String>,
    task_id: u64,
    mut capture: &mut dyn FnMut(
        &BindingSnapshot,
        &mut dyn FnMut() -> Result<()>,
    ) -> Result<Arc<RgbaImage>>,
    mut wait_capture: Option<
        &'a mut dyn FnMut(
            &BindingSnapshot,
            u32,
            &mut dyn FnMut() -> Result<()>,
        ) -> Result<Arc<RgbaImage>>,
    >,
) -> Outcome {
    let start = Instant::now();
    let mut current_step = 0usize;
    let mut image_miss = false;
    let mut control = Control {
        follow: round.follow.as_ref().map(|f| (f, output.as_ref())),
        commands,
        binding,
        snapshot,
        exit: false,
        stopped: false,
        stop_all: false,
        task_id,
        pending: Vec::new(),
        last_identity: Instant::now() - Duration::from_secs(1),
    };
    let result = (|| -> Result<Progress> {
        if round.paused.is_some() && !crate::direction::focused(control.snapshot.target()) {
            // The scheduler keeps checking cancellation and binding while parked.
            return Ok(Progress::Waiting(Instant::now() + FOCUS_POLL));
        }
        if round.waiting.is_none() && round.paused.is_none() {
            workflow.validate_run()?;
            // Keep the original preflight before any input. For steps beyond a
            // wait, check pixels now but defer their detectors until needed.
            let mut pixels = 0;
            let mut deferred = false;
            for (index, step) in workflow.steps.iter().enumerate() {
                control.check()?;
                let prepared = match step.action.recognition().filter(|_| step.enabled) {
                    Some(spec) => {
                        let result = if deferred {
                            spec.templates(&mut pixels, || control.check())
                                .map(|_| None)
                        } else {
                            spec.prepare(&mut pixels, || control.check()).map(Some)
                        };
                        deferred |= spec.mode == MatchMode::Presence;
                        result.with_context(|| format!("第 {} 步模板准备失败", index + 1))?
                    }
                    None => None,
                };
                round.prepared.push(prepared);
            }
        }
        let prepared = &mut round.prepared;
        let mut exclusive = None;
        let mut held_keys = HeldKeys {
            target: control.snapshot.target().clone(),
            keys: Vec::new(),
        };
        let mut clicked_recipient = None;
        let mut last_match: Option<(usize, (u32, u32))> = None;
        let resume = round
            .waiting
            .as_ref()
            .map(|w| w.index)
            .or_else(|| round.paused.as_ref().map(|p| p.index));
        for (index, step) in workflow
            .steps
            .iter()
            .enumerate()
            .skip(resume.unwrap_or(0))
            .filter(|(_, s)| s.enabled)
        {
            current_step = index + 1;
            let _log_context = crate::logging::task_step(task_id, current_step);
            control.check()?;
            if matches!(step.action, Action::WaitImage { .. }) {
                ensure!(held_keys.keys.is_empty(), "等待图片前需先松开按键");
                drop(exclusive.take());
                clicked_recipient = None;
                last_match = None;
            } else if exclusive.is_none() {
                scheduler::phase(task_id, "等待自动按键释放", None);
                let mut request = output.request_workflow();
                exclusive = Some(loop {
                    control.check()?;
                    if let Some(lease) = request.try_begin() {
                        break lease;
                    }
                    *status.write() = "任务编排：等待当前按键释放".into();
                    control.wait(10)?;
                });
            }
            if prepared[index].is_none() {
                if let Some(spec) = step.action.recognition() {
                    prepared[index] = Some(
                        spec.prepare(&mut 0, || control.check())
                            .with_context(|| format!("第 {} 步模板准备失败", index + 1))?,
                    );
                }
            }
            let step_started = round
                .waiting
                .as_ref()
                .map(|w| w.since)
                .or_else(|| round.paused.as_ref().map(|p| p.since))
                .unwrap_or_else(Instant::now);
            let (kind, phase) = match &step.action {
                Action::Keys { .. } | Action::KeySequence { .. } => ("keyboard", "发送按键"),
                Action::Mouse { .. } | Action::Click { .. } => ("mouse", "移动并点击"),
                Action::WaitImage { .. } => ("image_wait", "等待图片出现"),
                Action::Find { .. } => ("image_find", "寻找图像"),
                Action::ImageClick { .. } => ("image_click", "识图并点击"),
            };
            if resume != Some(index) {
                *status.write() = format!("任务编排：第 {}/{} 步", index + 1, workflow.steps.len());
                if let Some(view) = scheduler::RUNTIME.write().get_mut(&task_id) {
                    view.step = index + 1;
                    view.steps = workflow.steps.len();
                    view.phase = phase.into();
                    if let Action::KeySequence { keys, mode, .. } = &step.action {
                        let names = keys
                            .iter()
                            .take(4)
                            .map(|key| {
                                crate::hotkey::key_display_name(*key)
                                    .trim_end_matches('键')
                                    .to_owned()
                            })
                            .collect::<Vec<_>>()
                            .join(" + ");
                        view.phase = format!(
                            "{} {}{}",
                            match mode {
                                KeyMode::Tap => "点按",
                                KeyMode::Hold | KeyMode::Down => "按住",
                                KeyMode::Up => "松开",
                            },
                            names,
                            if keys.len() > 4 { " …" } else { "" }
                        );
                    } else if let Action::Mouse { x, y, kind, .. } = &step.action {
                        view.phase = format!(
                            "{} ({x}, {y})",
                            if *kind == MouseKind::Move {
                                "移动"
                            } else {
                                "点击"
                            }
                        );
                    }
                    view.deadline = None;
                    view.message = format!(
                        "第 {} 轮 · 第 {}/{} 步",
                        view.finished_rounds() + 1,
                        index + 1,
                        workflow.steps.len()
                    );
                }
                crate::logging::log_event(
                    "workflow_step",
                    &format!(
                        "task_id={task_id} step={} kind={kind} event=started delay_ms={}",
                        index + 1,
                        step.delay_ms
                    ),
                );
            }
            let mut skipped_click = false;
            let key_receiver = || match clicked_recipient {
                Some(recipient) => crate::input::AutomaticReceiver::for_recipient(
                    control.snapshot.target(),
                    recipient,
                ),
                None => Ok(crate::input::AutomaticReceiver::for_run(
                    control.snapshot.target(),
                )),
            };
            match &step.action {
                Action::WaitImage {
                    region, poll_ms, ..
                } => {
                    let waiting = round.waiting.get_or_insert(Waiting {
                        index,
                        since: step_started,
                        miss: None,
                    });
                    let matcher = prepared[index]
                        .as_ref()
                        .context("等待图片缺少已准备的模板")?;
                    let scan_start = Instant::now();
                    let snap = control.snapshot.clone();
                    let frame = match wait_capture.as_deref_mut() {
                        Some(recent) => recent(&snap, *poll_ms, &mut || control.check()),
                        None => capture(&snap, &mut || control.check()),
                    };
                    control.check()?;
                    ensure!(binding.is_current(&snap), "绑定窗口已更改");
                    let probe = match frame {
                        Ok(frame) => {
                            waiting.probe_shared(frame, *region, matcher, || control.check())
                        }
                        Err(error) => Err(error),
                    };
                    control.check()?;
                    ensure!(binding.is_current(&snap), "绑定窗口已更改");
                    match probe {
                        Ok(Some(hit)) => {
                            round.waiting = None;
                            crate::logging::log_event(
                                "workflow_image",
                                &format!(
                                    "event=condition_met score={:.5} elapsed_ms={}",
                                    hit.score,
                                    step_started.elapsed().as_millis()
                                ),
                            );
                            scheduler::phase(task_id, "图片已出现", None);
                        }
                        missed => {
                            let failed = missed.is_err();
                            let label = match missed {
                                Err(error) => format!("等待图片 · {error}，将重试"),
                                Ok(_) => "等待图片出现".to_owned(),
                            };
                            scheduler::phase(task_id, &label, None);
                            *status.write() = format!("任务编排：第 {} 步 · {label}", index + 1);
                            let delay = crate::image_match::scan_delay(
                                *poll_ms,
                                scan_start.elapsed(),
                                failed,
                            );
                            if resume != Some(index) {
                                // Only the detector at the current cursor survives a yield.
                                prepared[..index].fill_with(|| None);
                            }
                            let delay = if failed {
                                delay.max(Duration::from_millis((*poll_ms).into()))
                            } else {
                                delay
                            };
                            return Ok(Progress::Waiting(Instant::now() + delay));
                        }
                    }
                }
                Action::KeySequence {
                    keys,
                    interval_ms,
                    mode,
                    hold_ms,
                } => {
                    let active_hold_ms = if *mode == KeyMode::Hold { *hold_ms } else { 0 };
                    crate::logging::log_event(
                        "workflow_keyboard",
                        &format!("mode={mode:?} key_count={} interval_ms={interval_ms} hold_ms={active_hold_ms}", keys.len()),
                    );
                    last_match = None;
                    let receiver = key_receiver()?;
                    for (position, &vk) in keys.iter().enumerate() {
                        control.check()?;
                        ensure!(binding.is_current(&control.snapshot), "绑定窗口已更改");
                        if *mode == KeyMode::Up {
                            held_keys.up(vk)?;
                        } else {
                            binding.with_current_target(&control.snapshot, |_| {
                                held_keys.down(receiver, vk)
                            })?;
                            if *mode == KeyMode::Tap {
                                control.finish_tap(&mut held_keys, vk)?;
                            }
                        }
                        if *mode == KeyMode::Tap || position + 1 < keys.len() {
                            control.wait(*interval_ms)?;
                        }
                    }
                    if *mode == KeyMode::Hold {
                        scheduler::phase(
                            task_id,
                            "按住按键",
                            Some(Instant::now() + Duration::from_millis(u64::from(*hold_ms))),
                        );
                        let pressed = Instant::now();
                        control.wait(*hold_ms)?;
                        for &vk in keys.iter().rev() {
                            held_keys.up(vk)?;
                        }
                        if let Some((request, _)) = control.follow {
                            crate::logging::log_event(
                                "workflow_keyboard",
                                &format!(
                                    "event=hold_released nav_run={} held_ms={} since_submit_ms={}",
                                    request.run,
                                    pressed.elapsed().as_millis(),
                                    request.submitted.elapsed().as_millis()
                                ),
                            );
                        }
                    }
                }
                Action::Keys {
                    value,
                    text,
                    interval_ms,
                } => {
                    last_match = None;
                    let receiver = key_receiver()?;
                    if *text {
                        for unit in value.encode_utf16() {
                            control.check()?;
                            binding.with_current_target(&control.snapshot, |target| {
                                receiver.text(target, unit)
                            })?;
                            control.wait(*interval_ms)?;
                        }
                    } else {
                        for vk in parse_keys(value)? {
                            control.check()?;
                            binding.with_current_target(&control.snapshot, |_| {
                                held_keys.down(receiver, vk)
                            })?;
                            control.finish_tap(&mut held_keys, vk)?;
                            control.wait(*interval_ms)?;
                        }
                    }
                }
                Action::Find { timeout_ms, .. } | Action::ImageClick { timeout_ms, .. } => {
                    let can_pause =
                        control.follow.is_some() && *timeout_ms > 0 && held_keys.keys.is_empty();
                    let mut window = if let Some(paused) = round.paused.take() {
                        // Never activate a window on resume. Only the already
                        // focused, original binding may reach a fresh capture.
                        paused.resume()?
                    } else {
                        if let Action::ImageClick { click, .. } = &step.action {
                            let snap = control.snapshot.clone();
                            platform::prepare_image_click(binding, &snap, click, |ms| {
                                control.wait(ms)
                            })?;
                        }
                        SearchWindow::new(*timeout_ms, control.follow.is_some())
                    };
                    let probe = window.probe(
                        &step.action,
                        prepared[index].as_ref().unwrap(),
                        &mut control,
                        &mut capture,
                    );
                    let frames = window.search.frames;
                    let found = match probe {
                        Err(error) if can_pause && error.is::<crate::direction::FocusLost>() => {
                            let now = Instant::now();
                            // Only this typed focus interruption can pause a read.
                            // Stop, Esc and stale bindings remain terminal.
                            control.stopped = false;
                            let grace_ms = window.focus_left.as_millis();
                            round.paused = Some(PausedSearch {
                                index,
                                since: step_started,
                                paused_at: now,
                                window,
                            });
                            scheduler::phase(task_id, "识图暂停 · 等待原窗口回到前台", None);
                            crate::logging::log_event(
                                "workflow_image",
                                &format!("event=focus_paused frames={frames} grace_ms={grace_ms}"),
                            );
                            return Ok(Progress::Waiting(now + FOCUS_POLL));
                        }
                        Err(error) => {
                            crate::logging::log_event(
                                "workflow_image",
                                &format!(
                                    "event=search_failed frames={frames} completed={} elapsed_ms={} error={error:#}",
                                    window.search.completed,
                                    step_started.elapsed().as_millis()
                                ),
                            );
                            return Err(error);
                        }
                        Ok(found) => found,
                    };
                    if let Some((dimensions, hit)) = found.filter(|(_, hit)| !hit.ambiguous) {
                        crate::logging::log_event("workflow_image", &format!(
                            "event=matched frames={frames} frame={}x{} candidate={} score={:.5} center={:?} ambiguous={} elapsed_ms={}",
                            dimensions.0, dimensions.1, hit.candidate, hit.score, hit.center(), hit.ambiguous, step_started.elapsed().as_millis()
                        ));
                        if let Action::ImageClick { click, .. } = &step.action {
                            control.check()?;
                            let snap = control.snapshot.clone();
                            ensure!(binding.is_current(&snap), "绑定窗口已更改");
                            let target = snap.target();
                            ensure!(
                                platform::client_size(target)? == dimensions,
                                "识图后窗口尺寸改变"
                            );
                            let (x, y) = hit.center();
                            platform::ensure_image_foreground(&snap, click)?;
                            scheduler::phase(task_id, "已找到图像 · 准备点击", None);
                            let recipient = platform::mouse_image_bound(
                                binding,
                                &snap,
                                x,
                                y,
                                MouseKind::LeftClick,
                                click,
                                |ms| control.wait(ms),
                            )
                            .context("识图命中后的鼠标点击阶段失败")?;
                            // Real input changes focus asynchronously. Resolve it when the
                            // next keyboard step starts, instead of caching the old focus.
                            clicked_recipient =
                                (click.method != ClickMethod::Auto).then_some(recipient);
                        }
                        last_match = matches!(step.action, Action::Find { .. })
                            .then_some((index, dimensions));
                        *status.write() = format!(
                            "第 {} 步命中 {:.1}%，中心 {:?}",
                            index + 1,
                            hit.score * 100.0,
                            hit.center()
                        );
                    } else {
                        let proceed = step.action.continue_on_miss();
                        let ambiguous = found.is_some();
                        crate::logging::log_event("workflow_image", &format!(
                            "event=not_matched frames={frames} ambiguous={ambiguous} best={:?} continue_on_miss={proceed} elapsed_ms={}",
                            found.map(|(_, h)| (h.candidate, h.score)), step_started.elapsed().as_millis()
                        ));
                        if !proceed {
                            image_miss = held_keys.keys.is_empty();
                            ensure!(!ambiguous, "同一张图有多个相似位置，请缩小搜索区域");
                            if *timeout_ms == 0 {
                                bail!("识图未匹配，后续点击已停止");
                            }
                            bail!("识图等待结束，未命中");
                        }
                        last_match = None;
                        clicked_recipient = None;
                        skipped_click = true;
                        let reason = if ambiguous {
                            "匹配不唯一"
                        } else {
                            "未命中"
                        };
                        *status.write() = format!("第 {} 步{reason}，跳过点击并继续", index + 1);
                    }
                }
                Action::Click {
                    matched,
                    x,
                    y,
                    right,
                } => {
                    let mut expected_size = None;
                    let point = if *matched {
                        let (found, size) = last_match.take().context("没有可点击的识图结果")?;
                        let Action::Find {
                            templates: _,
                            region,
                            ..
                        } = &workflow.steps[found].action
                        else {
                            bail!("识图步骤无效")
                        };
                        let snap = control.snapshot.clone();
                        platform::prepare_image_click(
                            binding,
                            &snap,
                            &ClickOptions::default(),
                            |ms| control.wait(ms),
                        )?;
                        let deadline = Instant::now() + Duration::from_secs(5);
                        let frame = capture(&snap, &mut || {
                            control.check()?;
                            platform::ensure_image_foreground(&snap, &ClickOptions::default())?;
                            ensure!(Instant::now() <= deadline, "点击复核超时，请缩小搜索区域");
                            Ok(())
                        })
                        .context("点击复核截图阶段失败")?;
                        ensure!(frame.dimensions() == size, "窗口尺寸已变化，请重新识图");
                        expected_size = Some(size);
                        let hit =
                            locate(frame, prepared[found].as_ref().unwrap(), *region, || {
                                control.check()?;
                                platform::ensure_image_foreground(&snap, &ClickOptions::default())?;
                                ensure!(Instant::now() <= deadline, "点击复核超时，请缩小搜索区域");
                                Ok(())
                            })?
                            .context("点击前复核未匹配，已停止")?;
                        ensure!(!hit.ambiguous, "点击前复核有多个目标，已停止");
                        hit.center()
                    } else {
                        (*x, *y)
                    };
                    last_match = None;
                    control.check()?;
                    let snap = control.snapshot.clone();
                    ensure!(binding.is_current(&snap), "绑定窗口已更改");
                    let target = snap.target();
                    if let Some(size) = expected_size {
                        ensure!(
                            platform::client_size(target)? == size,
                            "点击前窗口尺寸改变，已停止"
                        );
                    }
                    let kind = if *right {
                        MouseKind::RightClick
                    } else {
                        MouseKind::LeftClick
                    };
                    let options = ClickOptions::default();
                    let result = if *matched {
                        platform::mouse_image_bound(
                            binding,
                            &snap,
                            point.0,
                            point.1,
                            kind,
                            &options,
                            |ms| control.wait(ms),
                        )
                    } else {
                        platform::mouse_bound(
                            binding,
                            &snap,
                            point.0,
                            point.1,
                            kind,
                            &options,
                            |ms| control.wait(ms),
                        )
                    };
                    result.context("鼠标点击阶段失败")?;
                    clicked_recipient = None;
                }
                Action::Mouse { x, y, kind, click } => {
                    last_match = None;
                    control.check()?;
                    let snap = control.snapshot.clone();
                    ensure!(binding.is_current(&snap), "绑定窗口已更改");
                    let recipient =
                        platform::mouse_bound(binding, &snap, *x, *y, *kind, click, |ms| {
                            control.wait(ms)
                        })
                        .context("鼠标事件阶段失败")?;
                    if *kind != MouseKind::Move {
                        clicked_recipient =
                            (click.method != ClickMethod::Auto).then_some(recipient);
                    }
                }
            }
            if step.delay_ms > 0 {
                scheduler::phase(
                    task_id,
                    "步骤完成 · 等待下一步",
                    Some(Instant::now() + Duration::from_millis(u64::from(step.delay_ms))),
                );
            }
            control.wait(step.delay_ms)?;
            crate::logging::log_event(
                "workflow_step",
                &format!(
                    "task_id={task_id} step={} kind={kind} event=completed elapsed_ms={} skipped_click={skipped_click}",
                    index + 1,
                    step_started.elapsed().as_millis()
                ),
            );
        }
        held_keys.release_all()?;
        Ok(Progress::Complete)
    })();
    match &result {
        Ok(Progress::Waiting(_)) => {}
        Ok(Progress::Complete) => {
            *status.write() = format!(
                "任务编排已完成 · {} 步 · {:.0} ms",
                workflow.steps.iter().filter(|s| s.enabled).count(),
                start.elapsed().as_secs_f64() * 1000.0
            )
        }
        Err(e) => {
            let _log_context = crate::logging::task_step(task_id, current_step);
            crate::logging::log_error(
                "workflow_task",
                &format!("task_id={task_id} step={current_step} error={e:#}"),
            );
            *status.write() = format!("当前轮中断：{e:#}");
        }
    };
    Outcome {
        exit: control.exit,
        stopped: control.stopped,
        stop_all: control.stop_all,
        pending: control.pending,
        image_miss,
        result: result.map_err(|e| format!("{e:#}")),
    }
}

// Only a completed miss on identical pixels can be reused. A hit is consumed
// immediately and never carried over to a later step or round.
impl Waiting {
    #[cfg(test)]
    fn probe(
        &mut self,
        frame: RgbaImage,
        region: Option<Region>,
        matcher: &vision::Matcher,
        check: impl FnMut() -> Result<()>,
    ) -> Result<Option<vision::Hit>> {
        self.probe_shared(Arc::new(frame), region, matcher, check)
    }

    fn probe_shared(
        &mut self,
        frame: Arc<RgbaImage>,
        region: Option<Region>,
        matcher: &vision::Matcher,
        mut check: impl FnMut() -> Result<()>,
    ) -> Result<Option<vision::Hit>> {
        let search = match region {
            Some(r) => Arc::new(r.crop(&frame)?),
            None => frame,
        };
        check()?;
        if self
            .miss
            .as_ref()
            .is_some_and(|prev| Arc::ptr_eq(prev, &search) || prev.as_ref() == search.as_ref())
        {
            return Ok(None);
        }
        self.miss = None;
        let hit = matcher.find_shared(search.clone(), check)?;
        if hit.is_none() {
            self.miss = Some(search);
        }
        Ok(hit)
    }
}

#[cfg(test)]
#[test]
#[ignore = "release-mode synthetic 1080p wait probe"]
fn wait_image_static_probe_cost() {
    let pattern = RgbaImage::from_fn(32, 20, |x, y| {
        image::Rgba([
            (x * 37 + y * 93) as u8,
            (y * 17) as u8,
            (x * y * 7) as u8,
            255,
        ])
    });
    let matcher = vision::Matcher::for_mode(
        &[vision::Template::for_mode(pattern.clone(), MatchMode::Presence).unwrap()],
        950,
        MatchMode::Presence,
    )
    .unwrap();
    let mut frame = RgbaImage::from_fn(1920, 1080, |x, y| {
        image::Rgba([x as u8, y as u8, (x ^ y) as u8, 255])
    });
    let mut waiting = Waiting {
        index: 0,
        since: Instant::now(),
        miss: None,
    };
    let started = Instant::now();
    assert!(waiting
        .probe(frame.clone(), None, &matcher, || Ok(()))
        .unwrap()
        .is_none());
    let cold = started.elapsed();
    let repeated = Instant::now();
    for _ in 0..30 {
        let mut checks = 0;
        assert!(waiting
            .probe(frame.clone(), None, &matcher, || {
                checks += 1;
                Ok(())
            })
            .unwrap()
            .is_none());
        assert_eq!(checks, 1);
    }
    let static_frame = repeated.elapsed() / 30;
    image::imageops::replace(&mut frame, &pattern, 100, 100);
    assert!(waiting
        .probe(frame, None, &matcher, || Ok(()))
        .unwrap()
        .is_some());
    assert!(waiting.miss.is_none());
    eprintln!("1920x1080 synthetic frame, capture excluded, first miss {cold:?}, identical miss including frame copy {static_frame:?}");
}
