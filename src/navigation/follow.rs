//! First-round hand-off to the existing scheduler. The GUI command stays Copy.
//! The selected task, input ownership and cancellation all belong to this run.
use super::*;
use crate::{
    workflow::{scheduler::RUNTIME, Task, TaskBook},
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
type Reply = Result<(), FollowError>;

pub(crate) struct Continuation {
    pub run: u64,
    pub task: Task,
    pub submitted: Instant,
    epoch: u64,
    escape: u64,
    generation: u64,
    cancel: Arc<AtomicBool>,
    abandoned: Arc<AtomicBool>,
    lost_focus: AtomicBool,
    reply: Option<Sender<Reply>>,
}

impl Continuation {
    pub fn check(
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
        if !keys::focused(snap.target()) {
            self.lost_focus.store(true, Ordering::Release);
            bail!("后续任务已失去前台焦点");
        }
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
    pub fn finish(mut self, result: Result<(), String>) {
        self.notify(result.map_err(FollowError::Failed));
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
                "run={} task_id={} finished={result:?}",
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
    pub(super) fn follow(&self, task: Task) -> Result<String> {
        self.check(true)?;
        let id = task.id;
        if RUNTIME.read().get(&id).is_some_and(|v| v.active) {
            self.event(
                "nav_follow",
                format!("task_id={id} skipped=already_running"),
            );
            return Ok("已发送四个方向，后续任务已在运行，未重复启动".into());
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
        let result = (|| -> Result<String> {
            self.tasks
                .commands
                .send(AppCommand::RunNavigationTask(id, run))
                .context("任务调度线程已关闭")?;
            self.event("nav_follow", format!("task_id={id} submitted=true"));
            let start = Instant::now();
            loop {
                match rx.try_recv() {
                    Ok(Ok(())) => return Ok("已发送四个方向，后续任务首轮已完成".into()),
                    Ok(Err(FollowError::Failed(e))) => {
                        return Ok(format!("已发送四个方向，后续任务失败 · 首轮已跳过 · {e}"));
                    }
                    Ok(Err(FollowError::FocusLost)) => return Err(FocusLost.into()),
                    Ok(Err(FollowError::TaskChanged)) => {
                        bail!("所选任务已修改或删除，请重新确认");
                    }
                    Ok(Err(FollowError::Cancelled(e))) => {
                        // A task-only stop must not disable its parent listener.
                        // Esc, shutdown, panel stop and a stale binding still win.
                        self.check(true)?;
                        return Ok(format!("已发送四个方向，后续任务已取消 · {e}"));
                    }
                    Err(TryRecvError::Disconnected) => bail!("后续任务已停止或没有排入调度"),
                    Err(TryRecvError::Empty) => {}
                }
                if start.elapsed() >= Duration::from_secs(5) {
                    if let Some(pending) = Continuation::take(&self.gate, id, run) {
                        pending.finish(Err("后续任务排队超时".into()));
                        continue;
                    }
                }
                self.wait(40, true)?;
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
