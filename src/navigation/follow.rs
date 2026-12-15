//! A one-shot hand-off to the existing scheduler. The GUI command stays Copy.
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
        ensure!(
            !RUNTIME.read().get(&id).is_some_and(|v| v.active),
            "所选后续任务正在运行"
        );
        task.validate_schedule().context("后续任务的时间设置无效")?;
        task.workflow().validate_run().context("后续任务步骤无效")?;
        Ok(Some(task))
    }
}

pub(crate) struct Continuation {
    pub run: u64,
    pub task: Task,
    epoch: u64,
    escape: u64,
    generation: u64,
    cancel: Arc<AtomicBool>,
    reply: Option<Sender<Result<(), String>>>,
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
                && self.epoch == output.navigation_epoch()
                && self.escape == crate::hook::escape_epoch()
                && (cfg!(test) || !crate::hook::key_is_down(27)),
            "后续任务已取消"
        );
        ensure!(
            self.generation == snap.generation() && binding.is_current(snap),
            "后续任务的绑定窗口已经改变"
        );
        ensure!(keys::focused(snap.target()), "后续任务已失去前台焦点");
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
        self.notify(result);
    }
    fn notify(&mut self, result: Result<(), String>) {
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
    ) -> (AppCommand, mpsc::Receiver<Result<(), String>>) {
        let (reply, rx) = mpsc::channel();
        let run = keys::owner();
        let command = AppCommand::RunNavigationTask(task.id, run);
        *output.continuation.lock() = Some(Self {
            run,
            task,
            epoch: output.navigation_epoch(),
            escape: crate::hook::escape_epoch(),
            generation: binding.snapshot().unwrap().generation(),
            cancel: Default::default(),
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
            self.notify(Err("后续任务已停止".into()));
        }
    }
}
impl Worker {
    pub(super) fn follow(&self, task: Task) -> Result<String> {
        self.check(true)?;
        let id = task.id;
        let run = self.run_id;
        let (reply, rx) = mpsc::channel();
        self.status(format!("方向已发送 · 正在执行后续任务「{}」", task.name));
        {
            let mut pending = self.gate.continuation.lock();
            ensure!(pending.is_none(), "其他后续任务仍在等待");
            *pending = Some(Continuation {
                run,
                task,
                epoch: self.epoch,
                escape: self.escape,
                generation: self.snap.generation(),
                cancel: self.cancel.clone(),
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
                    Ok(Ok(())) => return Ok("已发送四个方向，后续任务已完成一轮".into()),
                    Ok(Err(e)) => bail!("后续任务未完成 · {e}"),
                    Err(TryRecvError::Disconnected) => bail!("后续任务已停止或没有排入调度"),
                    Err(TryRecvError::Empty) => {}
                }
                ensure!(
                    start.elapsed() < Duration::from_secs(5)
                        || self
                            .gate
                            .continuation
                            .lock()
                            .as_ref()
                            .is_none_or(|c| c.run != run),
                    "后续任务排队超时"
                );
                self.wait(40, true)?;
            }
        })();
        if result.is_err() {
            self.cancel.store(true, Ordering::Release);
            Continuation::take(&self.gate, id, run);
        }
        result
    }
}
