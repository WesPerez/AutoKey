use super::*;
use crate::config::AppPreferences;
#[cfg(test)]
use crate::config::Config;
use parking_lot::Mutex;
use std::collections::{BTreeMap, VecDeque};
use std::sync::mpsc::RecvTimeoutError;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Source {
    #[default]
    Manual,
    Shortcut,
    Navigation(u64),
    Binding,
    StartAll,
    Once,
    Step,
}
impl Source {
    fn label(self) -> &'static str {
        match self {
            Self::Manual => "手动",
            Self::Shortcut => "快捷键",
            Self::Navigation(_) => "寻路",
            Self::Binding => "随绑定",
            Self::StartAll => "全部启动",
            Self::Once => "单次",
            Self::Step => "单步",
        }
    }
}
impl std::fmt::Display for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Manual => "manual",
            Self::Shortcut => "shortcut",
            Self::Navigation(run) => return write!(f, "navigation nav_run={run}"),
            Self::Binding => "binding",
            Self::StartAll => "start_all",
            Self::Once => "once",
            Self::Step => "step",
        })
    }
}

// Preserve the trigger even when a start-all is expanded into individual tasks.
struct Pending {
    command: AppCommand,
    source: Source,
}
impl From<AppCommand> for Pending {
    fn from(command: AppCommand) -> Self {
        let source = match command {
            AppCommand::StartTaskShortcut(..) => Source::Shortcut,
            AppCommand::RunNavigationTask(_, run) => Source::Navigation(run),
            AppCommand::StartWorkflow => Source::StartAll,
            AppCommand::RunTaskOnce(_) => Source::Once,
            AppCommand::RunWorkflowStep(..) => Source::Step,
            _ => Source::Manual,
        };
        Self { command, source }
    }
}

#[derive(Clone, Default)]
pub struct TaskStatus {
    pub(crate) source: Source,
    pub profile: String,
    pub name: String,
    pub total_runs: Option<u32>,
    pub step: usize,
    pub steps: usize,
    pub phase: String,
    pub deadline: Option<Instant>,
    pub active: bool,
    pub next_due: Option<Instant>,
    pub runs: u64,
    pub skipped: u64,
    pub last_skipped: bool,
    pub message: String,
}
pub static RUNTIME: once_cell::sync::Lazy<RwLock<BTreeMap<u64, TaskStatus>>> =
    once_cell::sync::Lazy::new(|| RwLock::new(BTreeMap::new()));
pub fn phase(id: u64, label: &str, deadline: Option<Instant>) {
    if let Some(view) = RUNTIME.write().get_mut(&id) {
        view.phase = label.to_owned();
        view.deadline = deadline;
    }
}
impl TaskStatus {
    pub fn finished_rounds(&self) -> u64 {
        self.runs + self.skipped
    }
    pub fn progress(&self) -> String {
        let done = self.finished_rounds();
        let label = if self.skipped > 0 {
            "已执行"
        } else {
            "已完成"
        };
        let rounds = self.total_runs.map_or_else(
            || format!("{label} {done} 轮 · 持续循环"),
            |total| {
                format!(
                    "{label} {done}/{total} 轮 · 剩余 {}",
                    u64::from(total).saturating_sub(done)
                )
            },
        );
        let rounds = if self.skipped > 0 {
            format!("{rounds} · 成功 {} · 跳过 {}", self.runs, self.skipped)
        } else {
            rounds
        };
        if self.active && self.next_due.is_none() && self.step > 0 {
            format!("第 {}/{} 步 · {rounds}", self.step, self.steps)
        } else {
            rounds
        }
    }
    pub fn activity(&self, now: Instant) -> String {
        if self.active && self.finished_rounds() > 0 {
            if let Some(due) = self.next_due {
                return format!(
                    "{} · {} {:.1}s",
                    self.source.label(),
                    if self.last_skipped {
                        "已跳过 · 下轮"
                    } else {
                        "下轮"
                    },
                    due.saturating_duration_since(now).as_secs_f32()
                );
            }
        }
        let label = if self.active {
            &self.phase
        } else {
            &self.message
        };
        match self.deadline.or(self.next_due).filter(|_| self.active) {
            Some(due) => format!(
                "{label} · {:.1}s",
                due.saturating_duration_since(now).as_secs_f32()
            ),
            None => label.clone(),
        }
    }
}
#[cfg(test)]
pub(crate) static TEST_LOCK: Mutex<()> = Mutex::new(());

// Give the client one transition window after answering. Do not add
// another delay to a configured wait or repeat it on subsequent rounds.
fn keyboard_handoff(workflow: &Workflow) -> Option<Duration> {
    let first = workflow.steps.iter().find(|s| s.enabled)?;
    matches!(
        first.action,
        Action::KeySequence { .. } | Action::Keys { text: false, .. }
    )
    .then_some(Duration::from_millis(500))
}

// Wake once inside the existing transition window. Revisit only a row
// that is still visible, never an input, and leave other tasks runnable.
#[derive(Clone, Copy)]
struct Handoff {
    ready: Instant,
    limit: Instant,
}

impl Handoff {
    const POLL: Duration = Duration::from_millis(100);

    fn new(submitted: Instant, ready: Instant) -> Option<Self> {
        let limit = submitted + Duration::from_millis(1500);
        (ready < limit).then_some(Self { ready, limit })
    }

    fn next(self, now: Instant, visible: Option<bool>) -> Option<Instant> {
        (visible == Some(true) && now < self.limit)
            .then(|| (now + Self::POLL).max(self.ready).min(self.limit))
    }
}

struct Scheduled {
    id: u64,
    name: String,
    interval_ms: u32,
    workflow: Workflow,
    round: Round,
    due: Instant,
    handoff: Option<Handoff>,
    remaining: Option<u32>,
    between_rounds: bool,
}
#[derive(Default)]
struct Queue {
    tasks: Vec<Scheduled>,
}
impl Queue {
    fn add(&mut self, task: Task, once: bool) -> Result<bool> {
        if self.tasks.iter().any(|t| t.id == task.id) {
            return Ok(false);
        }
        ensure!(self.tasks.len() < 32, "最多同时启动 32 个任务");
        task.validate_schedule()?;
        let workflow = Workflow { steps: task.steps };
        workflow.validate_run()?;
        let remaining = if once {
            Some(1)
        } else {
            std::num::NonZeroU32::new(task.repeat_count).map(|n| n.get())
        };
        let due = Instant::now() + Duration::from_millis(u64::from(task.start_delay_ms));
        self.tasks.push(Scheduled {
            id: task.id,
            name: task.name,
            interval_ms: task.interval_ms,
            workflow,
            round: Round::default(),
            due,
            handoff: None,
            remaining,
            between_rounds: false,
        });
        Ok(true)
    }
    fn next(&self) -> Option<usize> {
        self.tasks
            .iter()
            .enumerate()
            .min_by_key(|(_, t)| t.due)
            .map(|(i, _)| i)
    }
    fn stop(&mut self, id: u64) {
        self.tasks.retain(|t| t.id != id);
    }
    fn park(&mut self, index: usize, due: Instant) {
        self.tasks[index].due = due;
        // All waiting tasks share one 32 MiB negative-frame budget. Dropping
        // a cache entry only means more work on that task's next check.
        let total: usize = self.tasks.iter().map(|t| t.round.cached_bytes()).sum();
        if total > 32 * 1024 * 1024 {
            self.tasks[index].round.discard_frame();
        }
    }
    fn finish(&mut self, id: u64, now: Instant) {
        if let Some(t) = self.tasks.iter_mut().find(|t| t.id == id) {
            if t.remaining == Some(1) {
                self.stop(id);
            } else {
                if let Some(remaining) = &mut t.remaining {
                    *remaining -= 1;
                }
                // The caller retains the window guard across rounds. Discard
                // this round's detectors, pixel caches and paused steps.
                t.round = Round::default();
                t.between_rounds = true;
                t.due = now + Duration::from_millis(u64::from(t.interval_ms));
            }
        }
    }
}

// A saved image wait is already an active task while the user is choosing
// a window. Publish to the same view used by the editor and the overlay.
pub(crate) fn startup_waits(book: &TaskBook) -> Vec<u64> {
    let mut views = RUNTIME.write();
    book.tasks
        .iter()
        .filter(|task| task.auto_start())
        .map(|task| {
            views.insert(
                task.id,
                TaskStatus {
                    name: task.name.clone(),
                    total_runs: (task.repeat_count != 0).then_some(task.repeat_count),
                    active: true,
                    phase: "等待绑定窗口".into(),
                    source: Source::Binding,
                    ..Default::default()
                },
            );
            task.id
        })
        .collect()
}

pub(crate) fn mark_stopped(id: u64) -> Option<String> {
    let mut views = RUNTIME.write();
    let view = views.get_mut(&id).filter(|v| v.active)?;
    view.active = false;
    view.deadline = None;
    view.next_due = None;
    view.message = "已停止".into();
    Some(view.name.clone())
}

pub enum Launch {
    Command(AppCommand),
    Startup(Vec<u64>),
}
impl From<AppCommand> for Launch {
    fn from(command: AppCommand) -> Self {
        Self::Command(command)
    }
}

#[allow(clippy::too_many_arguments)]
pub fn run(
    initial: impl Into<Launch>,
    commands: &Receiver<AppCommand>,
    tasks: &Arc<RwLock<TaskBook>>,
    _preferences: &Arc<RwLock<AppPreferences>>,
    edit_gate: &Arc<Mutex<()>>,
    binding: &Arc<WindowBinding>,
    output: &Arc<OutputGate>,
    status: &RwLock<String>,
) -> bool {
    run_with_executor(
        initial,
        commands,
        tasks,
        _preferences,
        edit_gate,
        binding,
        output,
        status,
        |workflow, round, commands, binding, snapshot, output, status, id| {
            let mut live_capture =
                |snap: &BindingSnapshot, check: &mut dyn FnMut() -> Result<()>| {
                    platform::capture_shared(binding, snap, check)
                };
            let mut wait_capture =
                |snap: &BindingSnapshot, poll_ms: u32, check: &mut dyn FnMut() -> Result<()>| {
                    let max_age = Duration::from_millis((u64::from(poll_ms) / 2).clamp(55, 125));
                    platform::capture_recent_shared(binding, snap, max_age, check)
                };
            execute_slice_with_wait_capture(
                workflow,
                round,
                commands,
                binding,
                snapshot,
                output,
                status,
                id,
                &mut live_capture,
                Some(&mut wait_capture),
            )
        },
    )
}

#[allow(clippy::too_many_arguments)]
fn run_with_executor(
    initial: impl Into<Launch>,
    commands: &Receiver<AppCommand>,
    tasks: &Arc<RwLock<TaskBook>>,
    _preferences: &Arc<RwLock<AppPreferences>>,
    edit_gate: &Arc<Mutex<()>>,
    binding: &Arc<WindowBinding>,
    output: &Arc<OutputGate>,
    status: &RwLock<String>,
    mut execute: impl FnMut(
        &Workflow,
        &mut Round,
        &Receiver<AppCommand>,
        &Arc<WindowBinding>,
        BindingSnapshot,
        &Arc<OutputGate>,
        &RwLock<String>,
        u64,
    ) -> Outcome,
) -> bool {
    let initial = initial.into();
    let Some(snapshot) = binding.snapshot() else {
        if let Launch::Startup(ids) = initial {
            for id in ids {
                mark_stopped(id);
            }
        }
        *status.write() = "请先绑定目标窗口".into();
        return false;
    };
    let profile = String::new();
    let mut queue = Queue::default();
    let (initial, mut startup) = match initial {
        Launch::Command(command) => (command, None),
        Launch::Startup(ids) => (AppCommand::StartWorkflow, Some(ids)),
    };
    let mut pending = VecDeque::from([Pending::from(initial)]);
    let mut exit = false;
    loop {
        while let Some(Pending { command, source }) = pending.pop_front() {
            let startup_batch = startup.take();
            let source = if startup_batch.is_some() {
                Source::Binding
            } else {
                source
            };
            // Use the Start button's repeat budget. Navigation waits for round one.
            let mut follow = None;
            let command = if let AppCommand::RunNavigationTask(id, run) = command {
                let Some(request) = crate::navigation::Continuation::take(output, id, run) else {
                    continue;
                };
                if let Err(error) = request.check(output, binding, &snapshot) {
                    request.cancel(error.to_string());
                    continue;
                }
                follow = Some(request);
                AppCommand::StartTask(id)
            } else if let AppCommand::ToggleTask(id) = command {
                if queue.tasks.iter().any(|t| t.id == id) {
                    AppCommand::StopTask(id)
                } else {
                    AppCommand::StartTask(id)
                }
            } else {
                command
            };
            match command {
                AppCommand::Exit => {
                    exit = true;
                    queue.tasks.clear();
                }
                AppCommand::Stop | AppCommand::StopWorkflow | AppCommand::ToggleWorkflow => {
                    queue.tasks.clear();
                    *status.write() = "任务编排已停止".into();
                    pending.clear();
                }
                AppCommand::StopTask(id) => {
                    queue.stop(id);
                    if let Some(name) = mark_stopped(id) {
                        *status.write() = format!("{name} · 已停止");
                    }
                }
                AppCommand::StartWorkflow
                | AppCommand::StartTaskShortcut(..)
                | AppCommand::StartTask(_)
                | AppCommand::RunTaskOnce(_)
                | AppCommand::RunWorkflowStep(..) => {
                    let book = {
                        let _edit = edit_gate.lock();
                        tasks.read().clone()
                    };
                    if let Some(request) = follow.take() {
                        if !book.tasks.contains(&request.task) {
                            request.task_changed();
                            continue;
                        }
                        follow = Some(request);
                    }
                    if let Some(ids) = &startup_batch {
                        // A task can have changed between opening the app and binding.
                        let mut views = RUNTIME.write();
                        for id in ids {
                            if !book
                                .tasks
                                .iter()
                                .any(|task| task.id == *id && task.auto_start())
                            {
                                views.remove(id);
                            }
                        }
                    }
                    for mut task in book.tasks {
                        let selected = match command {
                            AppCommand::StartWorkflow if startup_batch.is_some() => {
                                task.auto_start()
                                    && startup_batch
                                        .as_ref()
                                        .is_some_and(|ids| ids.contains(&task.id))
                            }
                            AppCommand::StartWorkflow => task.enabled,
                            AppCommand::StartTask(id)
                            | AppCommand::StartTaskShortcut(id, _)
                            | AppCommand::RunTaskOnce(id)
                            | AppCommand::RunWorkflowStep(id, _) => task.id == id,
                            _ => false,
                        };
                        if !selected {
                            continue;
                        }
                        if let AppCommand::RunWorkflowStep(_, index) = command {
                            let Some(step) = task.steps.get(index).cloned() else {
                                continue;
                            };
                            task.steps = vec![step];
                            task.steps[0].enabled = true;
                        }
                        let id = task.id;
                        let _log_context = crate::logging::task_step(id, 0);
                        let schedule_details = format!(
                            "repeats={} interval_ms={} start_delay_ms={} steps={}",
                            task.repeat_count,
                            task.interval_ms,
                            task.start_delay_ms,
                            task.steps.iter().filter(|s| s.enabled).count()
                        );
                        let name = task.name.clone();
                        let once = matches!(
                            command,
                            AppCommand::RunTaskOnce(_) | AppCommand::RunWorkflowStep(..)
                        );
                        match queue.add(task, once) {
                            Ok(true) => {
                                let scheduled = queue.tasks.last_mut().unwrap();
                                if let Some(request) = follow.take() {
                                    if let Some(minimum) = keyboard_handoff(&scheduled.workflow) {
                                        scheduled.due =
                                            scheduled.due.max(request.submitted + minimum);
                                        scheduled.handoff =
                                            Handoff::new(request.submitted, scheduled.due);
                                        crate::logging::log_event("workflow_keyboard", &format!("event=handoff nav_run={} minimum_ms={} remaining_ms={}", request.run, minimum.as_millis(), scheduled.due.saturating_duration_since(Instant::now()).as_millis()));
                                    }
                                    scheduled.round.follow = Some(request);
                                }
                                let mut views = RUNTIME.write();
                                let view = views.entry(id).or_default();
                                *view = TaskStatus::default();
                                view.profile = profile.clone();
                                view.name = name.clone();
                                view.source = source;
                                view.total_runs = scheduled.remaining;
                                view.phase = "启动等待".into();
                                view.active = true;
                                view.next_due = Some(scheduled.due);
                                if scheduled.handoff.is_some() {
                                    scheduled.due -= Handoff::POLL;
                                }
                                view.message = "等待第 1 轮".into();
                                drop(views);
                                crate::logging::log_event(
                                    "workflow_task",
                                    &format!(
                                        "task_id={id} event=scheduled source={source} mode={} effective_runs={} {schedule_details}",
                                        if once { "once" } else { "configured" },
                                        scheduled.remaining.unwrap_or(0)
                                    ),
                                );
                            }
                            Ok(false) => {
                                crate::logging::log_event("workflow_task", &format!("task_id={id} event=ignored source={source} reason=already_running"));
                                if let Some(request) = follow.take() {
                                    crate::logging::navigation(
                                        "nav_follow",
                                        "skipped=already_running",
                                    );
                                    request.reject("后续任务已在运行，未重复启动".into());
                                }
                            }
                            Err(e) => {
                                if let Some(request) = follow.take() {
                                    request.reject(e.to_string());
                                }
                                RUNTIME.write().insert(
                                    id,
                                    TaskStatus {
                                        profile: profile.clone(),
                                        name: name.clone(),
                                        message: e.to_string(),
                                        ..Default::default()
                                    },
                                );
                                *status.write() = format!("{name}：{e}");
                            }
                        }
                    }
                }
                AppCommand::ToggleTask(_) | AppCommand::RunNavigationTask(..) => unreachable!(),
                AppCommand::BindingChanged
                | AppCommand::ResumeAutomatic { .. }
                | AppCommand::StartAutomaticShortcut(_)
                | AppCommand::Start
                | AppCommand::StopAutomatic
                | AppCommand::ToggleRunning => {}
            }
            if exit {
                break;
            }
        }
        if exit || queue.tasks.is_empty() {
            break;
        }
        if !binding.is_current(&snapshot) {
            *status.write() = "绑定改变，所有编排任务已停止".into();
            break;
        }
        // Include parked image waits and the optional start delay in cancellation.
        queue.tasks.retain_mut(|scheduled| {
            if let Some(request) = &scheduled.round.follow {
                if scheduled.due <= Instant::now() {
                    scheduled.between_rounds = false;
                }
                let state = if scheduled.between_rounds || scheduled.round.awaiting_focus() {
                    request.check_live(output, binding, &snapshot)
                } else {
                    request.check(output, binding, &snapshot)
                };
                if let Err(error) = state {
                    if let Some(view) = RUNTIME.write().get_mut(&scheduled.id) {
                        view.active = false;
                        view.deadline = None;
                        view.next_due = None;
                        view.message = error.to_string();
                    }
                    scheduled
                        .round
                        .follow
                        .take()
                        .unwrap()
                        .cancel(error.to_string());
                    return false;
                }
            }
            true
        });
        let Some(index) = queue.next() else { break };
        let now = Instant::now();
        if queue.tasks[index].due > now {
            match commands
                .recv_timeout((queue.tasks[index].due - now).min(Duration::from_millis(100)))
            {
                Ok(command) => pending.push_back(command.into()),
                Err(RecvTimeoutError::Disconnected) => {
                    exit = true;
                    break;
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            continue;
        }
        let task = &mut queue.tasks[index];
        let id = task.id;
        let _log_context = crate::logging::task_step(id, 0);
        if let (Some(handoff), Some(request)) = (task.handoff.take(), &mut task.round.follow) {
            let visible = if now < handoff.limit {
                request.original_prompt_visible(&snapshot)
            } else {
                None
            };
            let next = handoff.next(now, visible);
            let now = Instant::now();
            // Once a check succeeds, stay on the polling cadence. A slow
            // screenshot does not start another full polling interval.
            task.due = next.unwrap_or(handoff.ready);
            if next.is_some_and(|due| due < handoff.limit) {
                task.handoff = Some(handoff);
            }
            let state = match visible {
                Some(true) => "same",
                Some(false) => "not_matched",
                None => "unavailable",
            };
            crate::logging::log_event(
                "workflow_keyboard",
                &format!(
                    "event=prompt_check nav_run={} result={state} since_submit_ms={} remaining_ms={}",
                    request.run,
                    now.duration_since(request.submitted).as_millis(),
                    task.due.saturating_duration_since(now).as_millis()
                ),
            );
            if let Some(view) = RUNTIME.write().get_mut(&id) {
                view.next_due = Some(task.due);
            }
            // Recheck binding, stop and foreground state after each capture.
            continue;
        }
        let (run_number, source) = RUNTIME
            .read()
            .get(&id)
            .map_or((1, Source::Manual), |s| (s.finished_rounds() + 1, s.source));
        if !task.round.is_waiting() {
            if let Some(view) = RUNTIME.write().get_mut(&id) {
                view.message = format!("正在执行第 {} 轮", view.finished_rounds() + 1);
                view.next_due = None;
                view.phase = "准备执行".into();
                view.deadline = None;
                view.step = 0;
            }
            crate::logging::log_event(
                "workflow_task",
                &format!("task_id={id} event=run_started source={source} round={run_number}"),
            );
        }
        let outcome = execute(
            &task.workflow,
            &mut task.round,
            commands,
            binding,
            snapshot.clone(),
            output,
            status,
            id,
        );
        let cancelled = outcome.stopped
            || outcome.exit
            || outcome.stop_all
            || !binding.is_current(&snapshot)
            || !tasks.read().tasks.iter().any(|task| task.id == id);
        if let Ok(Progress::Waiting(due)) = &outcome.result {
            if !cancelled {
                queue.park(index, *due);
                pending.extend(outcome.pending.into_iter().map(Pending::from));
                continue;
            }
        }
        let name = task.name.clone();
        let continuation = task.round.follow.take();
        // A repeated click on the running task's start button must not enqueue
        // another run after this one-shot task has just completed.
        let mut pending_commands = Vec::new();
        for command in outcome.pending {
            if command == AppCommand::StartWorkflow {
                // Expand against the queue before finishing the current run:
                // all-start may add other tasks, but must not restart this one.
                let _edit = edit_gate.lock();
                {
                    pending_commands.extend(
                        tasks
                            .read()
                            .tasks
                            .iter()
                            .filter(|task| {
                                task.enabled && !queue.tasks.iter().any(|t| t.id == task.id)
                            })
                            .map(|task| Pending {
                                command: AppCommand::StartTask(task.id),
                                source: Source::StartAll,
                            }),
                    );
                }
            } else if !matches!(command,
                AppCommand::StartTask(queued) | AppCommand::StartTaskShortcut(queued, _) | AppCommand::RunTaskOnce(queued) | AppCommand::RunWorkflowStep(queued, _) if queued == id)
            {
                pending_commands.push(Pending::from(command));
            }
        }
        // Explicit cancellation stops the schedule. An ordinary step error only
        // consumes this round; the next round starts fresh after the interval.
        if cancelled {
            queue.stop(id);
        } else {
            queue.finish(id, Instant::now());
        }
        let next = queue.tasks.iter_mut().find(|t| t.id == id);
        let active = next.is_some();
        let message = match &outcome.result {
            Err(e) if cancelled => format!("第 {run_number} 轮已停止：{e:#}"),
            Ok(_) if cancelled => format!("第 {run_number} 轮已停止"),
            Ok(_) if active => format!("第 {run_number} 轮完成，等待下一轮"),
            Ok(_) => format!("已完成，共 {run_number} 轮"),
            Err(e) if active => format!("第 {run_number} 轮已跳过，等待下一轮：{e:#}"),
            Err(e) => format!("第 {run_number} 轮已跳过，设定轮次已结束：{e:#}"),
        };
        let previous_skipped = RUNTIME.read().get(&id).map_or(0, |view| view.skipped);
        let message = if !active && !cancelled && previous_skipped > 0 && outcome.result.is_ok() {
            format!(
                "已结束，共 {run_number} 轮 · 成功 {} · 跳过 {previous_skipped}",
                run_number - previous_skipped,
            )
        } else {
            message
        };
        *status.write() = format!("{name} · {message}");
        crate::logging::log_event(
            "workflow_task",
            &format!(
                "task_id={id} event=run_finished source={source} round={run_number} success={} skipped={} cancelled={cancelled} active={active} next_delay_ms={}",
                outcome.result.is_ok() && !cancelled, outcome.result.is_err() && !cancelled,
                next.as_ref().map_or(0, |t| t.interval_ms)
            ),
        );
        {
            let book = tasks.read();
            let mut views = RUNTIME.write();
            if !book.tasks.iter().any(|task| task.id == id) {
                views.remove(&id);
            } else {
                let view = views.entry(id).or_default();
                if outcome.result.is_ok() && !cancelled {
                    view.runs += 1;
                } else if !cancelled {
                    view.skipped += 1;
                }
                view.last_skipped = !cancelled && outcome.result.is_err();
                view.active = active;
                view.deadline = None;
                view.phase = if active && outcome.result.is_err() {
                    "本轮跳过 · 等待下一轮"
                } else if active {
                    "轮次间隔"
                } else {
                    "已结束"
                }
                .into();
                view.next_due = next.as_ref().map(|t| t.due);
                view.message = message;
            }
        }
        if let Some(mut request) = continuation {
            if cancelled {
                request.cancel(outcome.result.err().unwrap_or_else(|| "任务已取消".into()));
            } else {
                request.round_finished(outcome.result.map(|_| ()), outcome.image_miss);
                if let Some(next) = next {
                    next.round.follow = Some(request);
                }
            }
        }
        pending.extend(pending_commands);
        if outcome.exit {
            exit = true;
            break;
        }
        if outcome.stop_all {
            break;
        }
    }
    for view in RUNTIME.write().values_mut() {
        if view.active {
            view.active = false;
            view.deadline = None;
            view.next_due = None;
            view.message = "已停止".into();
        }
    }
    exit
}

#[cfg(test)]
mod wait_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shortcut_schedule_shows_source_and_countdown_after_skipped_round() {
        let now = Instant::now();
        let view = TaskStatus {
            source: Source::Shortcut,
            active: true,
            skipped: 1,
            last_skipped: true,
            total_runs: Some(2),
            next_due: Some(now + Duration::from_secs(120)),
            ..Default::default()
        };
        assert_eq!(view.activity(now), "快捷键 · 已跳过 · 下轮 120.0s");
        assert!(view.progress().contains("剩余 1"));
        assert_eq!(
            Source::Navigation(256).to_string(),
            "navigation nav_run=256"
        );
    }

    #[test]
    fn deleting_a_running_task_cancels_its_snapshot_without_restoring_status() {
        let _guard = TEST_LOCK.lock();
        use crate::input::tests::HiddenWindow;
        use windows::Win32::Foundation::HWND;
        let root = HiddenWindow::create(HWND::default());
        let binding = Arc::new(WindowBinding::for_hidden_window(root.0, root.0));
        let task = task(fastrand::u64(1..), 100);
        let id = task.id;
        let book = Arc::new(RwLock::new(TaskBook { tasks: vec![task] }));
        let (tx, rx) = std::sync::mpsc::channel();
        let mut rounds = 0;
        run_with_executor(
            AppCommand::StartTask(id),
            &rx,
            &book,
            &Arc::new(RwLock::new(AppPreferences::default())),
            &Arc::new(Mutex::new(())),
            &binding,
            &Arc::new(OutputGate::default()),
            &RwLock::new(String::new()),
            |_, _, commands, _, _, _, _, _| {
                rounds += 1;
                assert_eq!(rounds, 1);
                book.write().tasks.clear();
                RUNTIME.write().remove(&id);
                tx.send(AppCommand::StopTask(id)).unwrap();
                assert_eq!(commands.try_recv().unwrap(), AppCommand::StopTask(id));
                Outcome {
                    result: Ok(Progress::Complete),
                    image_miss: false,
                    stopped: true,
                    stop_all: false,
                    exit: false,
                    pending: vec![],
                }
            },
        );
        assert_eq!(rounds, 1);
        assert!(!RUNTIME.read().contains_key(&id));
        assert!(root.key_message().is_none());
    }

    fn task(id: u64, interval_ms: u32) -> Task {
        Task {
            id,
            interval_ms,
            repeat_count: 0,
            steps: vec![Step::new(Action::Keys {
                value: "A".into(),
                text: true,
                interval_ms: 0,
            })],
            ..Default::default()
        }
    }
    // Exercise the real step executor and native messages on an invisible test
    // window; only capture is injected, so no physical input or desktop capture.
    #[test]
    fn failed_rounds_restart_from_first_step_and_consume_exact_repeat_budget() {
        let _guard = TEST_LOCK.lock();
        use crate::input::tests::HiddenWindow;
        use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::*};
        for (configured, force_once, failures, expected) in [
            (2, false, 1, 2),
            (3, false, 1, 3),
            (3, false, 3, 3),
            (1, false, 1, 1),
            (0, true, 1, 1),
        ] {
            let root = HiddenWindow::create(HWND::default());
            let binding = Arc::new(WindowBinding::for_hidden_window(root.0, root.0));
            let frame = RgbaImage::from_fn(8, 8, |x, y| {
                image::Rgba([(x * 30) as u8, (y * 30) as u8, 0, 255])
            });
            let key = |vk, mode| Step {
                enabled: true,
                delay_ms: 0,
                action: Action::KeySequence {
                    keys: vec![vk],
                    mode,
                    interval_ms: 0,
                    hold_ms: 0,
                },
            };
            let task = Task {
                interval_ms: 100,
                repeat_count: configured,
                steps: vec![
                    key(0x41, KeyMode::Down),
                    Step {
                        enabled: true,
                        delay_ms: 0,
                        action: Action::Find {
                            templates: vec![Picture::from_image("test".into(), &frame).unwrap()],
                            threshold: 950,
                            timeout_ms: 0,
                            poll_ms: 50,
                            region: None,
                        },
                    },
                    key(0x42, KeyMode::Tap),
                ],
                ..Default::default()
            };
            let id = task.id;
            let book = Arc::new(RwLock::new(TaskBook { tasks: vec![task] }));
            let (_tx, rx) = std::sync::mpsc::channel();
            let mut rounds = Vec::new();
            let mut ended = None;
            let mut captures = 0;
            let initial = if force_once {
                AppCommand::RunTaskOnce(id)
            } else if configured == 2 {
                AppCommand::StartTaskShortcut(id, 7)
            } else {
                AppCommand::StartTask(id)
            };
            assert!(!run_with_executor(
                initial,
                &rx,
                &book,
                &Arc::new(RwLock::new(AppPreferences::default())),
                &Arc::new(Mutex::new(())),
                &binding,
                &Arc::new(OutputGate::default()),
                &RwLock::new(String::new()),
                |workflow, _round, commands, binding, snapshot, output, status, task_id| {
                    if let Some(ended) = ended {
                        assert!(Instant::now().duration_since(ended) >= Duration::from_millis(100));
                    }
                    let view = RUNTIME.read()[&task_id].clone();
                    if configured == 2 {
                        assert_eq!(view.source, Source::Shortcut);
                        assert_eq!(view.total_runs, Some(2));
                    }
                    rounds.push(view.finished_rounds() + 1);
                    let outcome = execute_with_capture(
                        workflow,
                        commands,
                        binding,
                        snapshot,
                        output,
                        status,
                        task_id,
                        |_, check| {
                            check()?;
                            captures += 1;
                            ensure!(captures > failures, "injected capture failure");
                            Ok(frame.clone())
                        },
                    );
                    ended = Some(Instant::now());
                    outcome
                },
            ));
            let view = RUNTIME.write().remove(&id).unwrap();
            assert_eq!(rounds, (1..=expected).collect::<Vec<_>>());
            assert_eq!(captures, expected);
            assert_eq!(view.runs, expected - failures);
            assert_eq!(view.skipped, failures);
            assert_eq!(view.finished_rounds(), expected);
            assert!(view.progress().contains("剩余 0"));
            assert!(view.progress().contains(&format!("跳过 {failures}")));
            assert!(!view.active && view.next_due.is_none());
            if expected > failures {
                assert!(view.message.contains(&format!("跳过 {failures}")));
            }
            let events: Vec<_> = std::iter::from_fn(|| root.key_message())
                .map(|m| (m.message, m.wParam.0))
                .collect();
            let mut expected_events = Vec::new();
            for round in 1..=expected {
                expected_events.push((WM_KEYDOWN, 0x41));
                if round > failures {
                    expected_events.extend([(WM_KEYDOWN, 0x42), (WM_KEYUP, 0x42)]);
                }
                expected_events.push((WM_KEYUP, 0x41));
            }
            assert_eq!(
                events, expected_events,
                "failed rounds must skip later steps and release held keys"
            );
        }
    }

    #[test]
    fn infinite_failures_continue_but_explicit_cancellation_never_restarts() {
        let _guard = TEST_LOCK.lock();
        use crate::input::tests::HiddenWindow;
        use windows::Win32::Foundation::HWND;
        for action in 0..8 {
            let root = HiddenWindow::create(HWND::default());
            let binding = Arc::new(WindowBinding::for_hidden_window(root.0, root.0));
            let mut repeated = task(fastrand::u64(1..), 100);
            // Invalid client coordinates fail before any mouse output.
            repeated.steps = vec![Step::new(Action::Mouse {
                x: 30000,
                y: 30000,
                kind: MouseKind::LeftClick,
                click: ClickOptions::background_test(),
            })];
            let id = repeated.id;
            let book = Arc::new(RwLock::new(TaskBook {
                tasks: vec![repeated],
            }));
            let (tx, rx) = std::sync::mpsc::channel();
            let mut tx = Some(tx);
            let mut attempts = 0;
            let exited = run_with_executor(
                AppCommand::StartTask(id),
                &rx,
                &book,
                &Arc::new(RwLock::new(AppPreferences::default())),
                &Arc::new(Mutex::new(())),
                &binding,
                &Arc::new(OutputGate::default()),
                &RwLock::new(String::new()),
                |workflow, _round, commands, binding, snapshot, output, status, task_id| {
                    attempts += 1;
                    assert!(attempts <= 3, "cancellation restarted a task");
                    if attempts == 3 {
                        match action {
                            6 => binding.clear(),
                            7 => {
                                drop(tx.take());
                            }
                            _ => tx
                                .as_ref()
                                .unwrap()
                                .send(match action {
                                    0 => AppCommand::StopTask(id),
                                    1 => AppCommand::ToggleTask(id),
                                    2 => AppCommand::StopWorkflow,
                                    3 => AppCommand::Stop,
                                    4 => AppCommand::ToggleWorkflow,
                                    _ => AppCommand::Exit,
                                })
                                .unwrap(),
                        }
                    }
                    execute_task(
                        workflow, commands, binding, snapshot, output, status, task_id,
                    )
                },
            );
            assert_eq!(exited, action == 5 || action == 7);
            assert_eq!(attempts, 3);
            let view = RUNTIME.write().remove(&id).unwrap();
            assert_eq!(view.runs, 0);
            assert_eq!(view.skipped, 2, "cancellation is not a failed round");
            assert!(!view.active && view.next_due.is_none());
            assert!(root.key_message().is_none());
        }
    }

    #[test]
    fn per_task_toggle_stops_only_requested_task_during_start_delay() {
        let _guard = TEST_LOCK.lock();
        use crate::input::tests::HiddenWindow;
        use windows::Win32::Foundation::HWND;
        let root = HiddenWindow::create(HWND::default());
        let binding = Arc::new(WindowBinding::for_hidden_window(root.0, root.0));
        let mut first = task(fastrand::u64(1..), 100);
        first.start_delay_ms = 5000;
        let mut second = task(fastrand::u64(1..), 100);
        second.repeat_count = 1;
        let id = first.id;
        let sibling = second.id;
        let tasks = Arc::new(RwLock::new(TaskBook {
            tasks: vec![first, second],
        }));
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(AppCommand::ToggleTask(id)).unwrap();
        assert!(!run(
            AppCommand::StartWorkflow,
            &rx,
            &tasks,
            &Arc::new(RwLock::new(AppPreferences::default())),
            &Arc::new(Mutex::new(())),
            &binding,
            &Arc::new(OutputGate::default()),
            &RwLock::new(String::new())
        ));
        let mut views = RUNTIME.write();
        assert_eq!(views.remove(&id).unwrap().runs, 0);
        assert_eq!(views.remove(&sibling).unwrap().runs, 1);
    }

    #[test]
    fn default_once_finite_repeat_and_forced_once_have_exact_limits() {
        let mut q = Queue::default();
        let mut single = task(1, 1000);
        single.repeat_count = Task::default().repeat_count;
        q.add(single, false).unwrap();
        q.finish(1, Instant::now());
        assert!(
            q.tasks.is_empty(),
            "default task must finish after exactly one round"
        );

        let mut finite = task(2, 1000);
        finite.repeat_count = 3;
        q.add(finite.clone(), false).unwrap();
        q.finish(2, Instant::now());
        assert_eq!(q.tasks[0].remaining, Some(2));
        q.finish(2, Instant::now());
        assert_eq!(q.tasks[0].remaining, Some(1));
        q.finish(2, Instant::now());
        assert!(q.tasks.is_empty());

        for task in [finite, task(3, 1000)] {
            let id = task.id;
            q.add(task, true).unwrap();
            q.finish(id, Instant::now());
            assert!(
                q.tasks.is_empty(),
                "run-once must override finite or infinite configuration"
            );
        }
        q.add(task(4, 1000), false).unwrap();
        for _ in 0..10 {
            q.finish(4, Instant::now());
        }
        assert_eq!(q.tasks[0].remaining, None);
    }

    #[test]
    fn startup_delay_and_duplicate_start_preserve_the_deadline() {
        let mut q = Queue::default();
        let mut delayed = task(1, 1000);
        delayed.start_delay_ms = 3000;
        let before = Instant::now();
        q.add(delayed.clone(), false).unwrap();
        let due = q.tasks[0].due;
        assert!(due >= before + Duration::from_secs(3));
        assert!(!q.add(delayed, true).unwrap());
        assert_eq!(q.tasks.len(), 1);
        assert_eq!(q.tasks[0].due, due);
        assert_eq!(q.tasks[0].remaining, None);
    }
    #[test]
    fn independent_deadlines_stop_and_once_do_not_accumulate_backlog() {
        let mut q = Queue::default();
        q.add(task(1, 1000), false).unwrap();
        q.add(task(2, 5000), false).unwrap();
        let second = q.tasks[1].due;
        let completed = Instant::now() + Duration::from_secs(12);
        q.finish(1, completed);
        assert_eq!(q.tasks[0].due, completed + Duration::from_secs(1));
        assert_eq!(q.tasks[1].due, second);
        assert_eq!(q.next(), Some(1));
        q.stop(1);
        assert_eq!(q.tasks.len(), 1);
        q.add(task(3, 2000), true).unwrap();
        q.finish(3, completed);
        assert_eq!(q.tasks.len(), 1);
    }

    #[test]
    fn failing_task_does_not_stop_periodic_sibling_and_stop_is_independent() {
        let _test_lock = TEST_LOCK.lock();
        use crate::input::tests::HiddenWindow;
        use windows::Win32::{Foundation::*, UI::WindowsAndMessaging::*};
        let root = HiddenWindow::create(HWND::default());
        let binding = Arc::new(WindowBinding::for_hidden_window(root.0, root.0));
        let good = task(fastrand::u64(1..), 100);
        let good_id = good.id;
        let bad = Task {
            id: fastrand::u64(1..),
            steps: vec![Step::new(Action::Mouse {
                x: 30000,
                y: 30000,
                kind: MouseKind::LeftClick,
                click: ClickOptions::background_test(),
            })],
            ..Default::default()
        };
        let bad_id = bad.id;
        let config = Arc::new(RwLock::new(Config {
            workflow: TaskBook {
                tasks: vec![bad, good],
            },
            ..Default::default()
        }));
        let (tx, rx) = std::sync::mpsc::channel();
        let stopper = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            while Instant::now() < deadline {
                if RUNTIME.read().get(&good_id).is_some_and(|s| s.runs >= 2) {
                    tx.send(AppCommand::StopTask(good_id)).unwrap();
                    return tx;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            tx.send(AppCommand::Exit).unwrap();
            tx
        });
        let exited = run(
            AppCommand::StartWorkflow,
            &rx,
            &Arc::new(RwLock::new(config.read().workflow.clone())),
            &Arc::new(RwLock::new(AppPreferences::default())),
            &Arc::new(Mutex::new(())),
            &binding,
            &Arc::new(OutputGate::default()),
            &RwLock::new(String::new()),
        );
        let _sender = stopper.join().unwrap();
        assert!(!exited, "periodic sibling failed to complete twice");
        let mut views = RUNTIME.write();
        let good = views.remove(&good_id).unwrap();
        let bad = views.remove(&bad_id).unwrap();
        assert!(good.runs >= 2 && !good.active);
        assert_eq!(bad.runs, 0);
        assert!(!bad.active && bad.message.contains("客户区"));
        let mut message = MSG::default();
        for _ in 0..2 {
            assert!(unsafe {
                PeekMessageW(&mut message, root.0, WM_CHAR, WM_CHAR, PM_REMOVE).as_bool()
            });
        }
    }

    #[test]
    fn default_task_runs_once_despite_queued_duplicate_start_and_restarts_reset_counter() {
        let _test_lock = TEST_LOCK.lock();
        use crate::input::tests::HiddenWindow;
        use windows::Win32::{Foundation::*, UI::WindowsAndMessaging::*};
        let root = HiddenWindow::create(HWND::default());
        let binding = Arc::new(WindowBinding::for_hidden_window(root.0, root.0));
        let mut one = task(fastrand::u64(1..), 100);
        one.repeat_count = 1;
        one.steps[0].delay_ms = 0;
        let id = one.id;
        let config = Arc::new(RwLock::new(Config {
            workflow: TaskBook { tasks: vec![one] },
            ..Default::default()
        }));
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(AppCommand::StartTask(id)).unwrap();
        tx.send(AppCommand::StartTaskShortcut(id, 7)).unwrap();
        tx.send(AppCommand::RunTaskOnce(id)).unwrap();
        tx.send(AppCommand::StartWorkflow).unwrap();
        for initial in [AppCommand::StartTask(id), AppCommand::StartWorkflow] {
            assert!(!run(
                initial,
                &rx,
                &Arc::new(RwLock::new(config.read().workflow.clone())),
                &Arc::new(RwLock::new(AppPreferences::default())),
                &Arc::new(Mutex::new(())),
                &binding,
                &Arc::new(OutputGate::default()),
                &RwLock::new(String::new())
            ));
            let view = RUNTIME.read().get(&id).unwrap().clone();
            assert_eq!(view.runs, 1);
            assert!(!view.active && view.next_due.is_none());
            assert_eq!(view.message, "已完成，共 1 轮");
            let mut message = MSG::default();
            assert!(unsafe {
                PeekMessageW(&mut message, root.0, WM_CHAR, WM_CHAR, PM_REMOVE).as_bool()
            });
            assert_eq!(message.wParam.0, usize::from(b'A'));
            assert!(!unsafe {
                PeekMessageW(&mut message, root.0, WM_CHAR, WM_CHAR, PM_REMOVE).as_bool()
            });
        }
        RUNTIME.write().remove(&id);
    }

    #[test]
    fn stop_during_start_delay_prevents_all_output() {
        let _test_lock = TEST_LOCK.lock();
        use crate::input::tests::HiddenWindow;
        use windows::Win32::{Foundation::*, UI::WindowsAndMessaging::*};
        let root = HiddenWindow::create(HWND::default());
        let binding = Arc::new(WindowBinding::for_hidden_window(root.0, root.0));
        let mut delayed = task(fastrand::u64(1..), 100);
        delayed.start_delay_ms = 3000;
        let id = delayed.id;
        let config = Arc::new(RwLock::new(Config {
            workflow: TaskBook {
                tasks: vec![delayed],
            },
            ..Default::default()
        }));
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(AppCommand::StopTask(id)).unwrap();
        let started = Instant::now();
        assert!(!run(
            AppCommand::StartTask(id),
            &rx,
            &Arc::new(RwLock::new(config.read().workflow.clone())),
            &Arc::new(RwLock::new(AppPreferences::default())),
            &Arc::new(Mutex::new(())),
            &binding,
            &Arc::new(OutputGate::default()),
            &RwLock::new(String::new())
        ));
        assert!(started.elapsed() < Duration::from_secs(1));
        let view = RUNTIME.write().remove(&id).unwrap();
        assert_eq!(view.runs, 0);
        assert!(!view.active);
        let mut message = MSG::default();
        assert!(!unsafe {
            PeekMessageW(&mut message, root.0, WM_CHAR, WM_CHAR, PM_REMOVE).as_bool()
        });
    }

    #[test]
    fn scheduler_emits_exact_finite_rounds_and_once_overrides_infinite() {
        let _test_lock = TEST_LOCK.lock();
        use crate::input::tests::HiddenWindow;
        use windows::Win32::{Foundation::*, UI::WindowsAndMessaging::*};
        for (configured, force_once, expected) in [(3, false, 3), (0, true, 1)] {
            let root = HiddenWindow::create(HWND::default());
            let binding = Arc::new(WindowBinding::for_hidden_window(root.0, root.0));
            let mut finite = task(fastrand::u64(1..), 100);
            finite.repeat_count = configured;
            finite.steps[0].delay_ms = 0;
            let id = finite.id;
            let config = Arc::new(RwLock::new(Config {
                workflow: TaskBook {
                    tasks: vec![finite],
                },
                ..Default::default()
            }));
            let (_tx, rx) = std::sync::mpsc::channel();
            let initial = if force_once {
                AppCommand::RunTaskOnce(id)
            } else {
                AppCommand::StartTask(id)
            };
            assert!(!run(
                initial,
                &rx,
                &Arc::new(RwLock::new(config.read().workflow.clone())),
                &Arc::new(RwLock::new(AppPreferences::default())),
                &Arc::new(Mutex::new(())),
                &binding,
                &Arc::new(OutputGate::default()),
                &RwLock::new(String::new())
            ));
            let view = RUNTIME.write().remove(&id).unwrap();
            assert_eq!(view.runs, expected);
            assert!(!view.active);
            let mut message = MSG::default();
            for _ in 0..expected {
                assert!(unsafe {
                    PeekMessageW(&mut message, root.0, WM_CHAR, WM_CHAR, PM_REMOVE).as_bool()
                });
                assert_eq!(message.wParam.0, usize::from(b'A'));
            }
            assert!(!unsafe {
                PeekMessageW(&mut message, root.0, WM_CHAR, WM_CHAR, PM_REMOVE).as_bool()
            });
        }
    }

    #[test]
    fn all_start_during_one_shot_adds_sibling_without_repeating_current_task() {
        let _test_lock = TEST_LOCK.lock();
        use crate::input::tests::HiddenWindow;
        use windows::Win32::{Foundation::*, UI::WindowsAndMessaging::*};
        let root = HiddenWindow::create(HWND::default());
        let binding = Arc::new(WindowBinding::for_hidden_window(root.0, root.0));
        let make_task = |value: &str| Task {
            repeat_count: 1,
            steps: vec![Step {
                enabled: true,
                delay_ms: 0,
                action: Action::Keys {
                    value: value.into(),
                    text: true,
                    interval_ms: 0,
                },
            }],
            ..Default::default()
        };
        let first = make_task("A");
        let second = make_task("B");
        let first_id = first.id;
        let second_id = second.id;
        let config = Arc::new(RwLock::new(Config {
            workflow: TaskBook {
                tasks: vec![first, second],
            },
            ..Default::default()
        }));
        let (tx, rx) = std::sync::mpsc::channel();
        tx.send(AppCommand::StartWorkflow).unwrap();
        assert!(!run(
            AppCommand::StartTask(first_id),
            &rx,
            &Arc::new(RwLock::new(config.read().workflow.clone())),
            &Arc::new(RwLock::new(AppPreferences::default())),
            &Arc::new(Mutex::new(())),
            &binding,
            &Arc::new(OutputGate::default()),
            &RwLock::new(String::new())
        ));
        for (id, source) in [(first_id, Source::Manual), (second_id, Source::StartAll)] {
            let view = RUNTIME.write().remove(&id).unwrap();
            assert_eq!(view.runs, 1);
            assert_eq!(view.source, source);
        }
        let mut message = MSG::default();
        for expected in [b'A', b'B'] {
            assert!(unsafe {
                PeekMessageW(&mut message, root.0, WM_CHAR, WM_CHAR, PM_REMOVE).as_bool()
            });
            assert_eq!(message.wParam.0, usize::from(expected));
        }
        assert!(!unsafe {
            PeekMessageW(&mut message, root.0, WM_CHAR, WM_CHAR, PM_REMOVE).as_bool()
        });
    }
}
