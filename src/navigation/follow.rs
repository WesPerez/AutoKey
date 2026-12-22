//! Start the configured schedule and wait only for its first round.
//! Subsequent rounds retain their window, focus and cancellation checks.
use super::*;
use crate::{
    workflow::{
        scheduler::{Source, RUNTIME},
        Task, TaskBook,
    },
    AppCommand,
};
use parking_lot::RwLock;
use std::sync::mpsc::{self, Sender, TryRecvError};

#[derive(Clone)]
pub(super) struct Tasks {
    pub book: Arc<RwLock<TaskBook>>,
    pub commands: Sender<AppCommand>,
}

impl Tasks {
    pub fn selected(&self, options: Options) -> Result<Option<Task>> {
        let Some(id) = options.follow.filter(|_| options.collect.is_some()) else {
            return Ok(None);
        };
        let task = self
            .book
            .read()
            .tasks
            .iter()
            .find(|t| t.id == id)
            .cloned()
            .context("后续任务已删除，请重新选择")?;
        task.validate_schedule().context("后续任务的时间设置无效")?;
        task.workflow().validate_run().context("后续任务步骤无效")?;
        Ok(Some(task))
    }
}

#[derive(Debug)]
pub(crate) enum FollowError {
    Failed(String),
    FocusLost,
    TaskChanged,
    Cancelled(String),
}
#[derive(Debug)]
pub(crate) enum FirstRound {
    Completed,
    ImageMiss(String),
}
type Reply = Result<FirstRound, FollowError>;

pub(super) enum FollowOutcome {
    Complete(String),
    Incomplete(String),
}

pub(crate) struct Continuation {
    pub run: u64,
    pub task: Task,
    pub submitted: Instant,
    prompt: Option<arrows::Sequence>,
    #[cfg(test)]
    pub(crate) prompt_checks: std::collections::VecDeque<bool>,
    epoch: u64,
    escape: u64,
    generation: u64,
    cancel: Arc<AtomicBool>,
    abandoned: Arc<AtomicBool>,
    lost_focus: AtomicBool,
    reply: Option<Sender<Reply>>,
}

// Only an unambiguous match to the answered row can delay a follow-up.
// A resized window, masked pixels or capture failure are inconclusive.
fn same_prompt(
    expected: arrows::Sequence,
    size: (u32, u32),
    capture: impl FnOnce(Rect) -> Result<image::RgbaImage>,
) -> Result<bool> {
    for arrow in expected.0 {
        let [x, y, w, h] = arrow.bounds;
        ensure!(x + w <= size.0 && y + h <= size.1, "方向提示区域已超出窗口");
    }
    let roi @ [x, y, ..] = expected.region(size);
    let frame = capture(roi)?;
    let found = arrows::Detector::default().read(&frame);
    Ok(found.sequence.is_some_and(|mut seq| {
        seq.offset(x, y);
        expected.agrees(seq)
    }))
}

impl Continuation {
    pub fn original_prompt_visible(&mut self, snap: &BindingSnapshot) -> Option<bool> {
        #[cfg(test)]
        if let Some(visible) = self.prompt_checks.pop_front() {
            return Some(visible);
        }
        let expected = self.prompt?;
        let target = snap.target();
        let size = crate::workflow::platform::client_size(target).ok()?;
        same_prompt(expected, size, |roi| {
            #[cfg(not(test))]
            {
                platform::navigation_frame(target, Some(roi))
            }
            #[cfg(test)]
            {
                bail!("测试窗口不读取桌面 {roi:?}")
            }
        })
        .ok()
    }

    pub fn check(
        &self,
        output: &OutputGate,
        binding: &WindowBinding,
        snap: &BindingSnapshot,
    ) -> Result<()> {
        self.check_live(output, binding, snap)?;
        let focused = keys::focused(snap.target());
        self.lost_focus.store(!focused, Ordering::Release);
        ensure!(focused, FocusLost);
        Ok(())
    }

    // A parked read-only search still observes stop, Esc and binding changes.
    pub fn check_live(
        &self,
        output: &OutputGate,
        binding: &WindowBinding,
        snap: &BindingSnapshot,
    ) -> Result<()> {
        ensure!(
            !self.cancel.load(Ordering::Acquire)
                && !self.abandoned.load(Ordering::Acquire)
                && self.epoch == output.navigation_epoch()
                && self.escape == crate::hook::escape_epoch()
                && (cfg!(test) || !crate::hook::key_is_down(27)),
            "后续任务已取消"
        );
        ensure!(
            self.generation == snap.generation() && binding.is_current(snap),
            "后续任务的绑定窗口已经改变"
        );
        Ok(())
    }
    pub fn take(output: &OutputGate, task_id: u64, run: u64) -> Option<Self> {
        let mut pending = output.continuation.lock();
        if pending
            .as_ref()
            .is_some_and(|c| c.run == run && c.task.id == task_id)
        {
            pending.take()
        } else {
            None
        }
    }
    pub fn reject(mut self, reason: String) {
        self.notify(Err(FollowError::Failed(reason)));
    }
    pub fn round_finished(&mut self, result: Result<(), String>, image_miss: bool) {
        // The scheduler keeps this guard across intervals, but only the first
        // terminal round can release navigation or request automatic output.
        self.notify(match result {
            Ok(()) => Ok(FirstRound::Completed),
            Err(reason) if image_miss => Ok(FirstRound::ImageMiss(reason)),
            Err(reason) => Err(FollowError::Failed(reason)),
        });
    }
    pub fn task_changed(mut self) {
        self.notify(Err(FollowError::TaskChanged));
    }
    pub fn cancel(mut self, reason: String) {
        self.notify(Err(if self.lost_focus.load(Ordering::Acquire) {
            FollowError::FocusLost
        } else {
            FollowError::Cancelled(reason)
        }));
    }
    fn notify(&mut self, result: Reply) {
        let Some(reply) = self.reply.take() else {
            return;
        };
        crate::logging::navigation(
            "nav_follow",
            &format!(
                "run={} task_id={} first_round={result:?}",
                self.run, self.task.id
            ),
        );
        let _ = reply.send(result);
    }
    #[cfg(test)]
    pub(crate) fn enqueue_test(
        task: Task,
        binding: &WindowBinding,
        output: &OutputGate,
    ) -> (AppCommand, mpsc::Receiver<Reply>) {
        let (reply, rx) = mpsc::channel();
        let run = keys::owner();
        let command = AppCommand::RunNavigationTask(task.id, run);
        *output.continuation.lock() = Some(Self {
            run,
            submitted: Instant::now(),
            prompt: None,
            prompt_checks: Default::default(),
            task,
            epoch: output.navigation_epoch(),
            escape: crate::hook::escape_epoch(),
            generation: binding.snapshot().unwrap().generation(),
            cancel: Default::default(),
            abandoned: Default::default(),
            lost_focus: Default::default(),
            reply: Some(reply),
        });
        (command, rx)
    }
}
impl Drop for Continuation {
    fn drop(&mut self) {
        // StopTask/StopWorkflow can remove a schedule while an image wait is
        // parked. Always report cancellation to the navigation worker once.
        if self.reply.is_some() {
            self.notify(Err(FollowError::Cancelled("后续任务已停止".into())));
        }
    }
}
impl Worker {
    pub(super) fn follow(&self, task: Task, answer: arrows::Sequence) -> Result<FollowOutcome> {
        use FollowOutcome::{Complete, Incomplete};
        self.check(true)?;
        let id = task.id;
        if let Some(view) = RUNTIME.read().get(&id).filter(|v| v.active) {
            self.event(
                "nav_follow",
                format!("task_id={id} skipped=already_running"),
            );
            let message = "已发送四个方向，后续任务已在运行，未重复启动".into();
            // A new marker may arrive during the previous schedule's cooldown.
            // Do not restart that task or leave automatic output off indefinitely.
            return Ok(
                if matches!(view.source, Source::Navigation(_)) && view.finished_rounds() > 0 {
                    Complete(message)
                } else {
                    Incomplete(message)
                },
            );
        }
        let run = self.run_id;
        let abandoned = Arc::new(AtomicBool::new(false));
        let (reply, rx) = mpsc::channel();
        self.status(format!("方向已发送 · 正在执行后续任务「{}」", task.name));
        {
            let mut pending = self.gate.continuation.lock();
            ensure!(pending.is_none(), "其他后续任务仍在等待");
            *pending = Some(Continuation {
                run,
                submitted: Instant::now(),
                prompt: Some(answer),
                #[cfg(test)]
                prompt_checks: Default::default(),
                task,
                epoch: self.epoch,
                escape: self.escape.context("尚未进入寻路流程")?,
                generation: self.snap.generation(),
                cancel: self.cancel.clone(),
                abandoned: abandoned.clone(),
                lost_focus: Default::default(),
                reply: Some(reply),
            });
        }
        let result = (|| -> Result<FollowOutcome> {
            self.tasks
                .commands
                .send(AppCommand::RunNavigationTask(id, run))
                .context("任务调度线程已关闭")?;
            self.event("nav_follow", format!("task_id={id} submitted=true"));
            let mut pending_until = Some(Instant::now() + Duration::from_secs(5));
            loop {
                match rx.try_recv() {
                    Ok(Ok(first)) => {
                        self.check(false)?;
                        return Ok(Complete(match first {
                            FirstRound::Completed => "已发送四个方向，后续任务首轮已完成".into(),
                            FirstRound::ImageMiss(reason) => {
                                format!("已发送四个方向，后续任务首轮已跳过 · {reason}")
                            }
                        }));
                    }
                    Ok(Err(FollowError::Failed(e))) => {
                        self.check(true)?;
                        return Ok(Incomplete(format!("已发送四个方向，后续任务失败 · {e}")));
                    }
                    Ok(Err(FollowError::FocusLost)) => return Err(FocusLost.into()),
                    Ok(Err(FollowError::TaskChanged)) => {
                        self.check(true)?;
                        return Ok(Incomplete(
                            "已发送四个方向，采集期间任务已修改或删除，本轮跳过后续任务".into(),
                        ));
                    }
                    Ok(Err(FollowError::Cancelled(e))) => {
                        // A task-only stop must not disable its parent listener.
                        // Esc, shutdown, panel stop and a stale binding still win.
                        self.check(true)?;
                        return Ok(Incomplete(format!("已发送四个方向，后续任务已取消 · {e}")));
                    }
                    Err(TryRecvError::Disconnected) => bail!("后续任务已停止或没有排入调度"),
                    Err(TryRecvError::Empty) => {}
                }
                if pending_until.is_some_and(|limit| Instant::now() >= limit) {
                    pending_until = None;
                    if let Some(pending) = Continuation::take(&self.gate, id, run) {
                        pending.reject("后续任务排队超时".into());
                        continue;
                    }
                }
                // The scheduler owns focus checks once the request is submitted.
                // Racing its image pause here would abandon the entire schedule.
                self.wait(40, false)?;
            }
        })();
        if result.is_err() {
            // A worker leaving early must retire its child, never write
            // the panel's stop token or mask the original error.
            abandoned.store(true, Ordering::Release);
            Continuation::take(&self.gate, id, run);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrows::{tests::prompt, Detector};
    use image::{imageops, Rgba, RgbaImage};

    #[test]
    fn handoff_checks_only_the_same_visible_answer_in_its_original_region() {
        let mut page = RgbaImage::from_pixel(800, 400, Rgba([23, 44, 74, 255]));
        let row = prompt(&[39, 37, 37, 40]);
        imageops::replace(&mut page, &row, 160, 100);
        let expected = Detector::default().read(&page).sequence.unwrap();
        let visible = |page: &RgbaImage| {
            same_prompt(expected, page.dimensions(), |[x, y, w, h]| {
                assert!(x > 0 && y > 0 && w < page.width() && h < page.height());
                Ok(imageops::crop_imm(page, x, y, w, h).to_image())
            })
            .unwrap()
        };
        assert!(visible(&page));
        let [x, y, ..] = expected.0[0].bounds;
        page[(x, y)].0[3] = 0;
        assert!(!visible(&page));
        imageops::replace(&mut page, &prompt(&[37, 39, 37, 40]), 160, 100);
        assert!(!visible(&page));
        page.fill(255);
        assert!(!visible(&page));
        assert!(same_prompt(expected, (20, 10), |_| panic!("outside client")).is_err());
        assert!(same_prompt(expected, page.dimensions(), |_| bail!("busy")).is_err());
    }
}
