use super::*;
use crate::gui::order::{move_item, OrderEditor};
use crate::gui::theme::{self, Icon};
mod image_step;
use crate::key_capture::WindowKeyCapture;
use egui::{Color32, Context as EguiContext, TextureHandle};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    mpsc,
};

// egui-winit consumes Ctrl+V when the clipboard has no text. Observe the native
// shortcut only while our image box owns focus; never register a global hotkey.
static PASTE_FOCUSED: AtomicBool = AtomicBool::new(false);
static PASTE_REQUEST: AtomicU64 = AtomicU64::new(0);
pub fn native_message(msg: &windows::Win32::UI::WindowsAndMessaging::MSG) {
    if PASTE_FOCUSED.load(Ordering::Acquire) && clipboard::native_paste(msg) {
        PASTE_REQUEST.fetch_add(1, Ordering::AcqRel);
    }
}

enum JobResult {
    Pictures(Vec<Picture>),
    Point(i32, i32),
    Match(String),
}
struct Job {
    paste_focus: Option<egui::Id>,
    receiver: Receiver<Result<JobResult, String>>,
    cancel: Arc<AtomicBool>,
    generation: u64,
    started: Instant,
    point: bool,
}
impl Drop for Job {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}
#[derive(Clone, Copy)]
enum StepEdit {
    Move(usize),
    Duplicate,
    Delete,
}

impl StepEdit {
    const ACTIONS: [Self; 2] = [Self::Duplicate, Self::Delete];

    fn label(self) -> &'static str {
        match self {
            Self::Move(_) => "调整序号",
            Self::Duplicate => "复制步骤",
            Self::Delete => "删除步骤",
        }
    }

    fn available(self, index: usize, count: usize) -> bool {
        index < count
            && match self {
                Self::Move(to) => to < count && to != index,
                Self::Duplicate => count < 100,
                Self::Delete => true,
            }
    }

    fn apply_to_task(self, task: &mut Task, index: usize) -> Option<usize> {
        let selected = self.apply(&mut task.steps, index)?;
        if matches!(self, Self::Move(0)) || (index == 0 && !matches!(self, Self::Duplicate)) {
            task.start_with_app = false;
        }
        Some(selected)
    }

    fn apply(self, steps: &mut Vec<Step>, index: usize) -> Option<usize> {
        if !self.available(index, steps.len()) {
            return None;
        }
        let selected = match self {
            Self::Move(to) => {
                move_item(steps, index, to);
                to
            }
            Self::Duplicate => {
                steps.insert(index + 1, steps[index].clone());
                index + 1
            }
            Self::Delete => {
                steps.remove(index);
                index.min(steps.len().saturating_sub(1))
            }
        };
        Some(selected)
    }
}

struct TaskDraft {
    task: Task,
    original: Option<u64>,
    repeat_mode: RepeatMode,
}
#[derive(Clone, Copy, PartialEq)]
enum RepeatMode {
    Once,
    Count,
    Continuous,
}
impl RepeatMode {
    fn of(count: u32) -> Self {
        match count {
            0 => Self::Continuous,
            1 => Self::Once,
            _ => Self::Count,
        }
    }
}
impl TaskDraft {
    fn repeat_controls(&mut self, ui: &mut egui::Ui) {
        ui.label("运行方式");
        let before = self.repeat_mode;
        ui.selectable_value(&mut self.repeat_mode, RepeatMode::Once, "仅一次");
        ui.selectable_value(&mut self.repeat_mode, RepeatMode::Count, "指定次数");
        ui.selectable_value(&mut self.repeat_mode, RepeatMode::Continuous, "持续循环");
        if self.repeat_mode != before {
            self.task.repeat_count = match self.repeat_mode {
                RepeatMode::Once => 1,
                RepeatMode::Count => self.task.repeat_count.max(1),
                RepeatMode::Continuous => 0,
            };
        }
        if self.repeat_mode == RepeatMode::Count {
            crate::gui::normal_numeric_cursor(
                ui.add(
                    egui::DragValue::new(&mut self.task.repeat_count)
                        .range(1..=1_000_000)
                        .suffix(" 次"),
                ),
            );
        }
    }
}
struct StepDraft {
    starts_task: bool,
    step: Step,
    index: Option<usize>,
    generation: u64,
}
#[derive(Default)]
pub struct Editor {
    task: Option<u64>,
    selected: usize,
    reveal_selection: bool,
    editing_number: usize,
    order: OrderEditor,
    reveal_key: Option<usize>,
    draft: Option<TaskDraft>,
    step: Option<StepDraft>,
    choosing: bool,
    job: Option<Job>,
    generation: u64,
    delete_task: Option<u64>,
    pub message: String,
    thumbs: Vec<(Arc<Vec<u8>>, TextureHandle)>,
    preview_index: Option<usize>,
    paste_epoch: u64,
    key_capture: Option<WindowKeyCapture>,
    capture_index: Option<usize>,
    #[cfg(test)]
    paste_fixture: Option<Picture>,
    #[cfg(test)]
    pub(crate) defer_job_poll: bool,
}
impl Drop for Editor {
    fn drop(&mut self) {
        self.cancel_key_capture();
        PASTE_FOCUSED.store(false, Ordering::Release);
    }
}
impl Editor {
    // The top-level run button cannot execute a half-edited task.
    pub fn busy(&self) -> bool {
        self.draft.is_some() || self.job.is_some()
    }
    pub fn suspend(&mut self) {
        self.order.clear();
        self.reveal_key = None;
        self.cancel_key_capture();
        self.job = None;
        self.paste_epoch = PASTE_REQUEST.load(Ordering::Acquire);
        PASTE_FOCUSED.store(false, Ordering::Release);
    }
    fn open_task(&mut self, task: Task, original: Option<u64>) {
        self.order.clear();
        self.reveal_key = None;
        self.selected = 0;
        self.reveal_selection = true;
        self.message.clear();
        self.draft = Some(TaskDraft {
            repeat_mode: RepeatMode::of(task.repeat_count),
            task,
            original,
        });
    }
    fn open_step(&mut self, step: Step, index: Option<usize>) {
        self.order.clear();
        self.reveal_key = None;
        // task_dialog may have temporarily taken the draft. Cancel the recorder
        // itself before changing editor owners or their generation tags.
        if let Some(capture) = &self.key_capture {
            capture.cancel();
        }
        self.generation = self.generation.wrapping_add(1);
        self.step = Some(StepDraft {
            starts_task: false,
            step,
            index,
            generation: self.generation,
        });
        self.choosing = false;
        self.message.clear();
        self.thumbs.clear();
    }
    fn close_step(&mut self) {
        self.order.clear();
        self.reveal_key = None;
        self.cancel_key_capture();
        self.job = None;
        self.step = None;
        self.preview_index = None;
        self.thumbs.clear();
        self.message.clear();
        PASTE_FOCUSED.store(false, Ordering::Release);
    }
    fn capture_tag(&self) -> u64 {
        0x5746_4B45_0000_0000 | (self.generation & 0xFFFF_FFFF)
    }
    fn cancel_key_capture(&mut self) {
        if let Some(capture) = &self.key_capture {
            capture.cancel_external(self.capture_tag());
            if let Some(draft) = &self.draft {
                capture.cancel_external(draft.task.id ^ 0x53484f5254435554);
            }
        }
        self.capture_index = None;
    }
    fn job(
        &mut self,
        ctx: &EguiContext,
        task: u64,
        point: bool,
        run: impl FnOnce(Arc<AtomicBool>) -> Result<JobResult> + Send + 'static,
    ) {
        if self.job.is_some() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let context = ctx.clone();
        let step_number = self.editing_number;
        let (tx, rx) = mpsc::channel();
        match std::thread::Builder::new()
            .name("task-editor".into())
            .spawn(move || {
                let _log_context = crate::logging::task_step(task, step_number);
                let result = run(worker_cancel);
                if let Err(error) = &result {
                    crate::logging::log_error(
                        "workflow_editor",
                        &format!("event=operation_failed coordinate_read={point} error={error:#}"),
                    );
                }
                let _ = tx.send(result.map_err(|e| format!("{e:#}")));
                context.request_repaint();
            }) {
            Ok(_) => {
                self.job = Some(Job {
                    paste_focus: None,
                    receiver: rx,
                    cancel,
                    generation: self.generation,
                    started: Instant::now(),
                    point,
                });
                self.message = if point {
                    "3 秒后读取鼠标位置，请移到绑定窗口内".into()
                } else {
                    "处理中…".into()
                };
            }
            Err(e) => self.message = e.to_string(),
        }
    }
    fn poll(&mut self, ctx: &EguiContext) {
        #[cfg(test)]
        if self.defer_job_poll {
            return;
        }
        let result = self.job.as_ref().and_then(|j| match j.receiver.try_recv() {
            Ok(r) => Some(r),
            Err(mpsc::TryRecvError::Disconnected) => Some(Err("操作线程已停止".into())),
            Err(mpsc::TryRecvError::Empty) => None,
        });
        let Some(result) = result else {
            return;
        };
        let job = self.job.take().unwrap();
        let applied = (|| -> Result<()> {
            let result = result.map_err(anyhow::Error::msg)?;
            let draft = self
                .step
                .as_mut()
                .filter(|s| s.generation == job.generation)
                .context("原步骤已关闭")?;
            match result {
                JobResult::Pictures(pictures) => {
                    let (Action::ImageClick { templates, .. }
                    | Action::WaitImage { templates, .. }) = &mut draft.step.action
                    else {
                        bail!("原步骤类型已改变")
                    };
                    ensure!(
                        templates.len() + pictures.len() <= 8,
                        "最多 8 张候选图，当前已添加 {} 张",
                        templates.len()
                    );
                    templates.extend(pictures);
                    if let Some(id) = job.paste_focus.filter(|_| templates.len() < 8) {
                        ctx.memory_mut(|memory| {
                            if memory.focused().is_none() {
                                memory.request_focus(id);
                            }
                        });
                    }
                    self.message = "图片已粘贴，确认步骤后保存。".into();
                }
                JobResult::Point(x, y) => {
                    let Action::Mouse { x: px, y: py, .. } = &mut draft.step.action else {
                        bail!("原步骤类型已改变")
                    };
                    *px = x;
                    *py = y;
                    self.message = format!("已记录坐标 ({x}, {y})，未执行鼠标动作。");
                }
                JobResult::Match(message) => self.message = message,
            }
            Ok(())
        })();
        if let Err(e) = applied {
            self.message = e.to_string();
        }
    }
    fn paste(&mut self, ctx: &EguiContext, task: u64, mode: MatchMode) {
        #[cfg(test)]
        {
            let _ = mode;
            let picture = self.paste_fixture.take();
            self.job(ctx, task, false, move |_| {
                Ok(JobResult::Pictures(
                    vec![picture.context("测试未提供图片")?],
                ))
            });
        }
        #[cfg(not(test))]
        self.job(ctx, task, false, move |cancel| {
            ensure!(!cancel.load(Ordering::Acquire), "已取消");
            let pictures = match mode {
                MatchMode::Presence => clipboard::read_many()?,
                MatchMode::Unique => {
                    vec![Picture::from_image("粘贴图片".into(), &clipboard::read()?)?]
                }
            };
            Ok(JobResult::Pictures(pictures))
        });
    }
    #[cfg(test)]
    pub(crate) fn inject_paste(&mut self, picture: Picture) {
        self.paste_fixture = Some(picture);
    }

    #[cfg(test)]
    pub(crate) fn inject_key(&mut self, index: usize, key: u16) {
        self.capture_index = Some(index);
        self.key_capture
            .as_ref()
            .expect("key recorder attached")
            .inject_external_result(self.capture_tag(), key);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        ctx: &EguiContext,
        book: &mut TaskBook,
        binding: &Arc<WindowBinding>,
        running: bool,
        _profile: &str,
        commands: &mpsc::Sender<AppCommand>,
        key_capture: &WindowKeyCapture,
    ) {
        self.key_capture = Some(key_capture.clone());
        self.poll(ctx);
        PASTE_FOCUSED.store(false, Ordering::Release);
        let runtime = scheduler::RUNTIME.read().clone();
        let modal = self.draft.is_some() || self.delete_task.is_some();
        egui::CentralPanel::default()
            .frame(egui::Frame::none().fill(theme::APP_BG).inner_margin(
                if ctx.screen_rect().height() < 590. {
                    10.
                } else {
                    16.
                },
            ))
            .show(ctx, |ui| {
                ui.add_enabled_ui(!modal, |ui| {
                    ui.horizontal(|ui| {
                        theme::heading(ui, Icon::ListChecks, "任务列表");
                        let checked = book.tasks.iter().filter(|t| t.enabled).count();
                        theme::status_chip(
                            ui,
                            &format!("已勾选 {checked} / {}", book.tasks.len()),
                            theme::ACCENT_BLUE_DARK,
                            theme::ACCENT_BLUE_SOFT,
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui
                                .add_enabled(book.tasks.len() < 32, theme::primary("＋ 新建任务"))
                                .clicked()
                            {
                                self.open_task(
                                    Task {
                                        name: format!("任务 {}", book.tasks.len() + 1),
                                        ..Default::default()
                                    },
                                    None,
                                );
                            }
                            if ui
                                .add_enabled(
                                    book.tasks.len() < 32,
                                    egui::Button::new("＋ 识图循环").fill(theme::MINT_SOFT),
                                )
                                .on_hover_text("从等待图片开始，整轮结束后间隔 10 秒，可修改")
                                .clicked()
                            {
                                self.open_task(
                                    Task {
                                        name: format!("识图循环 {}", book.tasks.len() + 1),
                                        repeat_count: 0,
                                        interval_ms: 10_000,
                                        ..Default::default()
                                    },
                                    None,
                                );
                                self.open_step(Step::new(wait_image()), None);
                                if let Some(step) = &mut self.step {
                                    step.starts_task = true;
                                }
                            }
                            if ui
                                .add_enabled(
                                    book.tasks.iter().any(|t| {
                                        t.enabled && !runtime.get(&t.id).is_some_and(|v| v.active)
                                    }),
                                    egui::Button::new("运行勾选任务"),
                                )
                                .clicked()
                            {
                                let _ = commands.send(AppCommand::StartWorkflow);
                            }
                        });
                    });
                    ui.add_space(4.);
                    ui.separator();
                    let migration = super::store::migration_note();
                    if !migration.is_empty() {
                        ui.colored_label(Color32::from_rgb(180, 106, 40), migration);
                    }
                    egui::ScrollArea::vertical()
                        .id_salt("tasks")
                        .show(ui, |ui| {
                            if book.tasks.is_empty() {
                                ui.add_space((ui.available_height() * 0.24).min(124.));
                                ui.vertical_centered(|ui| {
                                    theme::glyph(ui, Icon::Workflow, 42., theme::ACCENT_BLUE);
                                    ui.add_space(10.);
                                    ui.heading("暂无任务");
                                });
                            }
                            for task in &mut book.tasks {
                                let view = runtime.get(&task.id);
                                let active = view.is_some_and(|s| s.active);
                                ui.push_id(task.id, |ui| {
                                    theme::card()
                                        .fill(if self.task == Some(task.id) {
                                            theme::ACCENT_BLUE_SOFT
                                        } else {
                                            Color32::WHITE
                                        })
                                        .stroke(egui::Stroke::new(
                                            1.0,
                                            if active {
                                                theme::MINT
                                            } else if self.task == Some(task.id) {
                                                theme::ACCENT_BLUE
                                            } else {
                                                theme::BORDER
                                            },
                                        ))
                                        .inner_margin(egui::Margin::symmetric(10., 5.))
                                        .show(ui, |ui| {
                                            ui.set_width(ui.available_width());
                                            ui.spacing_mut().item_spacing.y = 2.;
                                            ui.horizontal(|ui| {
                                                ui.add_enabled(
                                                    !active,
                                                    egui::Checkbox::new(&mut task.enabled, ""),
                                                );
                                                let response = ui
                                                    .scope(|ui| {
                                                        ui.set_max_width(
                                                            (ui.available_width() - 400.0)
                                                                .max(80.0),
                                                        );
                                                        ui.add(
                                                            egui::Button::new(
                                                                egui::RichText::new(&task.name)
                                                                    .strong()
                                                                    .size(16.0)
                                                                    .color(theme::TEXT_PRIMARY),
                                                            )
                                                            .truncate()
                                                            .frame(false),
                                                        )
                                                    })
                                                    .inner
                                                    .on_hover_text(&task.name);
                                                if response.clicked() {
                                                    self.task = Some(task.id);
                                                }
                                                if response.double_clicked() {
                                                    self.open_task(task.clone(), Some(task.id));
                                                }
                                                response.context_menu(|ui| {
                                                    self.task_menu(ui, task, active)
                                                });
                                                if ui
                                                    .small_button(
                                                        task.shortcut.map_or(
                                                            "设置快捷键".into(),
                                                            |key| key.label(),
                                                        ),
                                                    )
                                                    .on_hover_text("打开任务设置，录制独立快捷键")
                                                    .clicked()
                                                {
                                                    self.open_task(task.clone(), Some(task.id));
                                                }
                                                ui.with_layout(
                                                    egui::Layout::right_to_left(
                                                        egui::Align::Center,
                                                    ),
                                                    |ui| {
                                                        ui.menu_button(
                                                            egui::RichText::new(
                                                                char::from(Icon::Ellipsis)
                                                                    .to_string(),
                                                            )
                                                            .font(theme::icon_font(16.)),
                                                            |ui| self.task_menu(ui, task, active),
                                                        )
                                                        .response
                                                        .on_hover_text("更多操作");
                                                        if ui.button("查看步骤").clicked() {
                                                            self.open_task(
                                                                task.clone(),
                                                                Some(task.id),
                                                            );
                                                        }
                                                        if active {
                                                            if ui
                                                                .add(egui::Button::new(
                                                                    egui::RichText::new("停止")
                                                                        .color(theme::STOP_RED),
                                                                ))
                                                                .clicked()
                                                            {
                                                                let _ = commands.send(
                                                                    AppCommand::StopTask(task.id),
                                                                );
                                                            }
                                                        } else if ui
                                                            .add(theme::soft_button(
                                                                if task.repeat_count == 0 {
                                                                    "开始循环"
                                                                } else {
                                                                    "运行任务"
                                                                },
                                                            ))
                                                            .clicked()
                                                        {
                                                            let _ = commands.send(
                                                                AppCommand::StartTask(task.id),
                                                            );
                                                        }
                                                    },
                                                );
                                            });
                                            ui.horizontal(|ui| {
                                                ui.spacing_mut().interact_size.y = 17.;
                                                ui.add_space(2.);
                                                theme::glyph(
                                                    ui,
                                                    if task.has_image_wait() {
                                                        Icon::Scan
                                                    } else {
                                                        Icon::ListOrdered
                                                    },
                                                    15.,
                                                    theme::TEXT_MUTED,
                                                );
                                                let summary = format!(
                                                    "{} 个步骤{}  ·  {}  ·  启动延迟 {:.2} 秒",
                                                    task.steps.len(),
                                                    if task.has_image_wait() {
                                                        " · 等待图片"
                                                    } else {
                                                        ""
                                                    },
                                                    schedule_summary(task),
                                                    task.start_delay_ms as f64 / 1000.0
                                                );
                                                ui.add(
                                                    egui::Label::new(
                                                        egui::RichText::new(&summary)
                                                            .size(12.)
                                                            .color(theme::TEXT_SECONDARY),
                                                    )
                                                    .truncate(),
                                                )
                                                .on_hover_text(summary);
                                            });
                                            if let Some(error) = shortcut::ERRORS
                                                .read()
                                                .get(&shortcut::Owner::Task(task.id))
                                            {
                                                ui.colored_label(
                                                    Color32::from_rgb(190, 60, 60),
                                                    error,
                                                );
                                            }
                                            if let Some(view) = view {
                                                ui.colored_label(
                                                    if active {
                                                        Color32::from_rgb(24, 96, 174)
                                                    } else {
                                                        Color32::from_rgb(100, 110, 124)
                                                    },
                                                    format!(
                                                        "{}  ·  {}",
                                                        view.activity(Instant::now()),
                                                        view.progress()
                                                    ),
                                                );
                                            }
                                        });
                                    ui.add_space(2.);
                                });
                            }
                        });
                });
            });
        if self.draft.is_some() {
            self.task_dialog(ctx, book, binding, running, "", &runtime);
        }
        if let Some(id) = self.delete_task {
            let mut remove = false;
            let mut cancel = false;
            egui::Window::new("删除任务")
                .id(egui::Id::new("delete-task"))
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.label("确认删除此任务及其步骤？");
                    if let Some(task) = book.tasks.iter().find(|t| t.id == id) {
                        ui.add(
                            egui::Label::new(egui::RichText::new(&task.name).strong()).truncate(),
                        )
                        .on_hover_text(&task.name);
                    }
                    ui.horizontal(|ui| {
                        remove = ui.button("确认删除").clicked();
                        cancel = ui.button("取消").clicked();
                    });
                });
            if remove {
                // A hotkey may have started this task after the dialog opened.
                // Cancel the scheduler's snapshot as well as deleting the row.
                let _ = commands.send(AppCommand::StopTask(id));
                book.tasks.retain(|t| t.id != id);
                scheduler::RUNTIME.write().remove(&id);
                self.delete_task = None;
            } else if cancel {
                self.delete_task = None;
            }
        }
    }
    fn task_menu(&mut self, ui: &mut egui::Ui, task: &Task, active: bool) {
        if ui.button("查看 / 编辑步骤").clicked() {
            self.open_task(task.clone(), Some(task.id));
            ui.close_menu();
        }
        ui.separator();
        if ui
            .add_enabled(
                !active,
                egui::Button::new(egui::RichText::new("删除任务").color(theme::STOP_RED)),
            )
            .clicked()
        {
            self.delete_task = Some(task.id);
            ui.close_menu();
        }
    }

    fn task_dialog(
        &mut self,
        ctx: &EguiContext,
        book: &mut TaskBook,
        binding: &Arc<WindowBinding>,
        running: bool,
        _profile: &str,
        runtime: &std::collections::BTreeMap<u64, scheduler::TaskStatus>,
    ) {
        if self.choosing {
            self.type_dialog(ctx);
            return;
        }
        if self.step.is_some() {
            self.step_dialog(ctx, binding, running);
            return;
        }
        let mut draft = self.draft.take().unwrap();
        let running_view = runtime.get(&draft.task.id).filter(|v| v.active);
        let active = running_view.is_some();
        let eligible = draft.task.starts_with_image_wait();
        draft.task.start_with_app &= eligible;
        let has_wait = draft.task.has_image_wait();
        let can_order = !active
            && !self
                .key_capture
                .as_ref()
                .is_some_and(|capture| capture.external_active(draft.task.id ^ 0x53484f5254435554));
        let current_step = running_view
            .filter(|v| v.next_due.is_none())
            .and_then(|v| v.step.checked_sub(1));
        let mut save = false;
        let mut close = false;
        let mut open = true;
        let title = if draft.original.is_some() {
            "编辑任务"
        } else {
            "新建任务"
        };
        egui::Window::new(title)
            .id(egui::Id::new("task-editor"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(760.0)
            .min_width(690.)
            .max_width((ctx.screen_rect().width() - 40.0).max(500.0))
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.add_enabled_ui(!active, |ui| {
                    ui.horizontal(|ui| {
                        ui.label("任务名称");
                        ui.add_sized(
                            [274., 26.],
                            egui::TextEdit::singleline(&mut draft.task.name)
                                .vertical_align(egui::Align::Center)
                                .desired_width(270.0),
                        );
                        ui.add_space(12.);
                        ui.separator();
                        ui.label("独立快捷键");
                        let tag = draft.task.id ^ 0x53484f5254435554;
                        if let Some(capture) = &self.key_capture {
                            if let Some(key) = capture.take_shortcut(tag) {
                                if key.key != 0x1b {
                                    match key.validate() {
                                        Ok(()) => {
                                            draft.task.shortcut = Some(key);
                                            self.message.clear();
                                        }
                                        Err(e) => self.message = e.to_string(),
                                    }
                                }
                            }
                            let armed = capture.external_active(tag);
                            if ui
                                .button(if armed {
                                    "请按快捷键…".into()
                                } else {
                                    draft.task.shortcut.map_or("点击录制".into(), |k| k.label())
                                })
                                .clicked()
                            {
                                capture.arm_shortcut(tag);
                            }
                            if ui.button("清除").clicked() {
                                capture.cancel_external(tag);
                                draft.task.shortcut = None;
                            }
                        }
                    });
                    ui.horizontal_wrapped(|ui| {
                        draft.repeat_controls(ui);
                    });
                    ui.horizontal_wrapped(|ui| {
                        ui.label("启动延迟");
                        seconds(ui, &mut draft.task.start_delay_ms, 0.0..=86400.0);
                        if draft.task.repeat_count != 1 {
                            ui.label("轮次间隔");
                            seconds(ui, &mut draft.task.interval_ms, 0.1..=86400.0);
                            ui.label("整轮结束后计时");
                        }
                        if has_wait {
                            ui.colored_label(
                                Color32::from_rgb(18, 112, 100),
                                if draft.task.repeat_count == 1 {
                                    "命中并执行完后结束，可选持续循环"
                                } else {
                                    "下轮图片仍在也会触发"
                                },
                            );
                        }
                    });
                });
                ui.add_space(8.0);
                ui.separator();
                ui.horizontal(|ui| {
                    theme::heading(ui, Icon::ListOrdered, "执行步骤");
                    theme::status_chip(
                        ui,
                        &format!(
                            "已启用 {} / {} 步",
                            draft.task.steps.iter().filter(|s| s.enabled).count(),
                            draft.task.steps.len()
                        ),
                        theme::ACCENT_BLUE_DARK,
                        theme::ACCENT_BLUE_SOFT,
                    );
                    if ui
                        .add_enabled(
                            !active && draft.task.steps.len() < 100,
                            theme::soft_button("＋ 添加步骤"),
                        )
                        .clicked()
                    {
                        self.choosing = true;
                    }
                    ui.add_enabled(
                        !active && eligible,
                        egui::Checkbox::new(&mut draft.task.start_with_app, "随绑定开启"),
                    )
                    .on_hover_text("保存后每次绑定窗口都会重新等待图片，已启用任务会显示在悬浮窗。")
                    .on_disabled_hover_text("第一步必须是已启用的「等待图片」，运行中不可修改");
                    if can_order && draft.task.steps.len() > 1 {
                        theme::hint(ui, "点击序号调整顺序");
                    }
                });
                if let Some(view) = running_view {
                    ui.colored_label(
                        Color32::from_rgb(24, 96, 174),
                        format!(
                            "{} · {} · 停止后可编辑",
                            view.activity(Instant::now()),
                            view.progress()
                        ),
                    );
                }
                let extra = if active || !self.message.is_empty() {
                    24.0
                } else {
                    0.0
                };
                let max_height = (ctx.screen_rect().height() - 302.0 - extra).clamp(70.0, 480.0);
                let reveal = std::mem::take(&mut self.reveal_selection);
                let mut edit = None;
                let mut operation = None;
                egui::ScrollArea::vertical()
                    .id_salt(("step-lines", draft.task.id))
                    .max_height(max_height)
                    .show(ui, |ui| {
                        if draft.task.steps.is_empty() {
                            ui.add_space(16.);
                            ui.vertical_centered(|ui| {
                                ui.colored_label(theme::TEXT_MUTED, "暂无步骤")
                            });
                            ui.add_space(20.0);
                        }
                        let count = draft.task.steps.len();
                        for (index, step) in draft.task.steps.iter_mut().enumerate() {
                            ui.push_id(index, |ui| {
                                let highlighted = if active {
                                    current_step == Some(index)
                                } else {
                                    self.selected == index
                                };
                                let row = egui::Frame::none()
                                    .fill(if highlighted {
                                        Color32::from_rgb(236, 244, 255)
                                    } else {
                                        Color32::from_rgb(248, 250, 252)
                                    })
                                    .stroke(egui::Stroke::new(
                                        1.0,
                                        if highlighted {
                                            Color32::from_rgb(167, 196, 237)
                                        } else {
                                            Color32::from_rgb(226, 232, 241)
                                        },
                                    ))
                                    .rounding(8.0)
                                    .inner_margin(egui::Margin::symmetric(10., 6.))
                                    .show(ui, |ui| {
                                        ui.spacing_mut().interact_size.y = 32.;
                                        ui.horizontal(|ui| {
                                            ui.spacing_mut().interact_size.y = 25.;
                                            ui.add_enabled(
                                                !active,
                                                egui::Checkbox::without_text(&mut step.enabled),
                                            )
                                            .on_hover_text("启用或停用此步骤");
                                            if let Some(to) = ui
                                                .add_enabled_ui(can_order, |ui| {
                                                    self.order.show(ui, index, count)
                                                })
                                                .inner
                                            {
                                                operation = Some((index, StepEdit::Move(to)));
                                            }
                                            let (icon, tint) = action_style(&step.action);
                                            theme::glyph(ui, icon, 18., tint);
                                            let summary = action_summary(&step.action);
                                            let response = ui
                                                .vertical(|ui| {
                                                    ui.set_max_width(
                                                        (ui.available_width() - 260.0).max(80.0),
                                                    );
                                                    let title = ui.add(
                                                        egui::Label::new(
                                                            egui::RichText::new(action_name(
                                                                &step.action,
                                                            ))
                                                            .strong()
                                                            .size(13.0)
                                                            .color(tint),
                                                        )
                                                        .sense(egui::Sense::click()),
                                                    );
                                                    let body = ui.add(
                                                        egui::Label::new(
                                                            egui::RichText::new(&summary)
                                                                .size(12.0)
                                                                .color(Color32::from_rgb(
                                                                    76, 95, 117,
                                                                )),
                                                        )
                                                        .truncate()
                                                        .sense(egui::Sense::click()),
                                                    );
                                                    title.union(body)
                                                })
                                                .inner
                                                .on_hover_text(summary);
                                            if response.clicked() {
                                                self.selected = index;
                                            }
                                            if response.double_clicked() && !active {
                                                edit = Some(index);
                                            }
                                            response.context_menu(|ui| {
                                                if ui
                                                    .add_enabled(
                                                        !active,
                                                        egui::Button::new("编辑步骤"),
                                                    )
                                                    .clicked()
                                                {
                                                    edit = Some(index);
                                                    ui.close_menu();
                                                }
                                                for op in StepEdit::ACTIONS {
                                                    if ui
                                                        .add_enabled(
                                                            !active && op.available(index, count),
                                                            egui::Button::new(op.label()),
                                                        )
                                                        .clicked()
                                                    {
                                                        operation = Some((index, op));
                                                        ui.close_menu();
                                                    }
                                                }
                                            });
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    if ui
                                                        .add_enabled(
                                                            !active,
                                                            egui::Button::new(
                                                                egui::RichText::new("删除")
                                                                    .color(theme::STOP_RED),
                                                            ),
                                                        )
                                                        .on_hover_text(format!(
                                                            "删除第 {} 步，保存任务后生效",
                                                            index + 1
                                                        ))
                                                        .clicked()
                                                    {
                                                        operation = Some((index, StepEdit::Delete));
                                                    }
                                                    if ui
                                                        .add_enabled(
                                                            !active,
                                                            egui::Button::new("编辑"),
                                                        )
                                                        .clicked()
                                                    {
                                                        edit = Some(index);
                                                    }
                                                    if step.delay_ms == 0 {
                                                        ui.label("立即继续");
                                                    } else {
                                                        ui.label(format!(
                                                            "完成后等 {:.2} 秒",
                                                            step.delay_ms as f64 / 1000.0
                                                        ));
                                                    }
                                                },
                                            );
                                        });
                                    });
                                // Observe the click without laying an interactive widget over
                                // the checkbox, position editor or row buttons.
                                if !active
                                    && ui.rect_contains_pointer(row.response.rect)
                                    && ui.input(|i| {
                                        i.pointer.primary_clicked() || i.pointer.secondary_clicked()
                                    })
                                {
                                    self.selected = index;
                                }
                                if highlighted && reveal {
                                    row.response.scroll_to_me(None);
                                }
                                ui.add_space(2.0);
                            });
                        }
                    });
                ui.add_space(5.0);
                ui.add_enabled_ui(!active, |ui| {
                    ui.horizontal(|ui| {
                        let count = draft.task.steps.len();
                        if count > 0 {
                            theme::hint(ui, &format!("已选第 {} 步", self.selected + 1));
                        }
                        for op in StepEdit::ACTIONS {
                            if ui
                                .add_enabled(
                                    op.available(self.selected, count),
                                    egui::Button::new(egui::RichText::new(op.label()).color(
                                        if matches!(op, StepEdit::Delete) {
                                            theme::STOP_RED
                                        } else {
                                            theme::TEXT_PRIMARY
                                        },
                                    )),
                                )
                                .clicked()
                            {
                                operation = Some((self.selected, op));
                            }
                        }
                    });
                    if can_order
                        && !self.order.editing()
                        && !ctx.wants_keyboard_input()
                        && draft.task.steps.len() < 100
                        && ui.input(|i| i.key_pressed(egui::Key::Insert))
                    {
                        self.choosing = true;
                    }
                });
                if let Some(index) = edit {
                    self.selected = index;
                    self.open_step(draft.task.steps[index].clone(), Some(index));
                } else if let Some((index, op)) = operation.filter(|_| !active) {
                    if let Some(selected) = op.apply_to_task(&mut draft.task, index) {
                        self.order.clear();
                        self.selected = selected;
                        self.reveal_selection = true;
                    }
                }
                ui.separator();
                if !self.message.is_empty() {
                    ui.add(
                        egui::Label::new(egui::RichText::new(&self.message).color(theme::STOP_RED))
                            .truncate(),
                    )
                    .on_hover_text(&self.message);
                }
                ui.horizontal(|ui| {
                    save = ui
                        .add_enabled(!active, theme::primary("保存任务"))
                        .clicked();
                    close = ui.button(if active { "关闭" } else { "取消" }).clicked();
                });
            });
        draft.task.start_with_app &= draft.task.starts_with_image_wait();
        if !open || close {
            if let Some(capture) = &self.key_capture {
                capture.cancel_external(draft.task.id ^ 0x53484f5254435554);
            }
            self.draft = None;
            self.choosing = false;
            self.close_step();
            return;
        }
        if save {
            let mut candidate = book.clone();
            candidate.tasks.retain(|t| Some(t.id) != draft.original);
            candidate.tasks.push(draft.task.clone());
            match shortcut::validate(&candidate).and_then(|_| validate_task(&draft.task)) {
                Ok(()) => {
                    if let Some(c) = &self.key_capture {
                        c.cancel_external(draft.task.id ^ 0x53484f5254435554);
                    }
                    self.task = Some(draft.task.id);
                    if let Some(id) = draft.original {
                        if let Some(task) = book.tasks.iter_mut().find(|t| t.id == id) {
                            *task = draft.task;
                        }
                    } else {
                        book.tasks.push(draft.task);
                    }
                    self.message.clear();
                    return;
                }
                Err(e) => self.message = format!("{e:#}"),
            }
        }
        self.draft = Some(draft);
        if self.choosing {
            self.type_dialog(ctx);
        }
    }
    fn type_dialog(&mut self, ctx: &EguiContext) {
        let mut open = true;
        let mut action = None;
        egui::Window::new("选择步骤类型")
            .id(egui::Id::new("step-kind"))
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.set_width(362.0);
                for (name, hint, value) in [
                    (
                        "键盘事件",
                        "录制实际按键，按顺序发送",
                        Action::KeySequence {
                            keys: Vec::new(),
                            interval_ms: 10,
                            mode: KeyMode::Tap,
                            hold_ms: default_key_hold_ms(),
                        },
                    ),
                    (
                        "鼠标事件",
                        "点击坐标或移动到指定位置",
                        Action::Mouse {
                            x: 0,
                            y: 0,
                            kind: MouseKind::LeftClick,
                            click: ClickOptions::default(),
                        },
                    ),
                    ("等待图片", "任一图片出现就继续，不点击", wait_image()),
                    (
                        "识图点击",
                        "粘贴图片，匹配后点击中心",
                        Action::ImageClick {
                            continue_on_miss: false,
                            templates: vec![],
                            threshold: 900,
                            timeout_ms: 3000,
                            poll_ms: 150,
                            region: None,
                            click: ClickOptions::default(),
                        },
                    ),
                ] {
                    let (icon, color) = action_style(&value);
                    let choice = egui::Button::new(format!("{name}\n{hint}")).fill(theme::PANEL_BG);
                    let r = ui.add_sized([362.0, 54.0], choice);
                    theme::paint_icon(
                        ui.painter(),
                        egui::pos2(r.rect.left() + 32., r.rect.center().y),
                        icon,
                        23.,
                        color,
                    );
                    if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        action = Some(value);
                    }
                    ui.add_space(5.0);
                }
            });
        if !open {
            self.choosing = false;
        }
        if let Some(action) = action {
            self.open_step(Step::new(action), None);
        }
    }
    fn step_dialog(&mut self, ctx: &EguiContext, binding: &Arc<WindowBinding>, running: bool) {
        if self.show_image_preview(ctx) {
            return;
        }
        let mut draft = self.step.take().unwrap();
        let mut open = true;
        let mut save = false;
        let mut cancel = false;
        let task = &self.draft.as_ref().unwrap().task;
        self.editing_number = draft.index.unwrap_or(task.steps.len()) + 1;
        let task = task.id;
        let title = format!(
            "{} · {}",
            if draft.index.is_some() {
                "编辑步骤"
            } else {
                "添加步骤"
            },
            action_name(&draft.step.action)
        );
        egui::Window::new(title)
            .id(egui::Id::new("step-editor"))
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_width(600.0)
            .min_width(520.)
            .max_width((ctx.screen_rect().width() - 60.).max(520.))
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt(("step-fields", draft.generation))
                    .max_height((ctx.screen_rect().height() - 200.0).max(150.0))
                    .show(ui, |ui| {
                        ui.add_enabled_ui(self.job.is_none(), |ui| {
                            self.event(ui, ctx, task, &mut draft.step, binding, !running);
                            ui.separator();
                            ui.horizontal(|ui| {
                                theme::field_label(
                                    ui,
                                    104.,
                                    if matches!(draft.step.action, Action::WaitImage { .. }) {
                                        "命中后等待"
                                    } else {
                                        "完成此步骤后等待"
                                    },
                                );
                                seconds(ui, &mut draft.step.delay_ms, 0.0..=60.0);
                            });
                        });
                    });
                if !self.message.is_empty() {
                    ui.add(egui::Label::new(&self.message).truncate())
                        .on_hover_text(&self.message);
                }
                if let Some(job) = &self.job {
                    if job.point {
                        ui.label(format!(
                            "倒计时 {:.1} 秒",
                            3.0 - job.started.elapsed().as_secs_f64().min(3.0)
                        ));
                        ctx.request_repaint_after(Duration::from_millis(100));
                    }
                    if ui.button("取消当前操作").clicked() {
                        self.job = None;
                        self.message = "已取消操作".into();
                    }
                }
                ui.separator();
                ui.horizontal(|ui| {
                    save = ui
                        .add_enabled(
                            self.job.is_none()
                                && !self.key_capture.as_ref().is_some_and(|capture| {
                                    capture.external_active(self.capture_tag())
                                }),
                            theme::primary("确认步骤"),
                        )
                        .clicked();
                    cancel = ui.button("取消").clicked();
                });
            });
        if !open || cancel {
            if draft.starts_task {
                self.draft = None;
            }
            self.close_step();
            return;
        }
        if save {
            match validate_step(&draft.step) {
                Ok(()) => {
                    let task = &mut self.draft.as_mut().unwrap().task;
                    if draft.index == Some(0) && task.steps.first() != Some(&draft.step) {
                        task.start_with_app = false;
                    }
                    let steps = &mut task.steps;
                    if let Some(index) = draft.index {
                        steps[index] = draft.step;
                        self.selected = index;
                    } else {
                        self.selected = steps.len();
                        steps.push(draft.step);
                    }
                    self.reveal_selection = true;
                    self.close_step();
                    return;
                }
                Err(e) => self.message = e.to_string(),
            }
        }
        self.step = Some(draft);
    }
    #[allow(clippy::too_many_arguments)]
    fn event(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &EguiContext,
        task: u64,
        step: &mut Step,
        binding: &Arc<WindowBinding>,
        can_verify: bool,
    ) {
        let mut replace_action = None;
        match &mut step.action {
            Action::KeySequence {
                keys,
                interval_ms,
                mode,
                hold_ms,
            } => {
                ui.horizontal_wrapped(|ui| {
                    ui.selectable_value(mode, KeyMode::Tap, "按一下")
                        .on_hover_text(
                        "普通键每次按住 30～50 毫秒，方向键固定 55 毫秒。松开后再计算按键间隔。",
                    );
                    ui.selectable_value(mode, KeyMode::Hold, "按住后松开");
                    ui.selectable_value(mode, KeyMode::Down, "按下不松开");
                    ui.selectable_value(mode, KeyMode::Up, "松开");
                });
                if *mode == KeyMode::Hold {
                    ui.horizontal(|ui| {
                        theme::field_label(ui, 104., "按住时间");
                        seconds(ui, hold_ms, 0.0..=60.0);
                    });
                }
                if *mode == KeyMode::Down {
                    ui.small("保持按下直到后续松开步骤；任务结束或停止时会自动释放。");
                }
                self.recorded_keys(ui, keys);
                ui.horizontal(|ui| {
                    theme::field_label(ui, 104., "按键间隔");
                    seconds(ui, interval_ms, 0.0..=5.0);
                });
            }
            Action::Keys {
                value,
                text,
                interval_ms,
            } => {
                ui.label(if *text {
                    "旧版文字输入"
                } else {
                    "旧版按键表达式"
                });
                ui.small("保留此步骤原有行为。新建键盘事件使用实际按键录制。");
                ui.add(
                    egui::TextEdit::multiline(value)
                        .desired_rows(2)
                        .desired_width(f32::INFINITY),
                );
                ui.small(if *text {
                    "输入到绑定应用的文本控件。"
                } else {
                    "空格分隔：A B ENTER F1 LEFT"
                });
                ui.horizontal(|ui| {
                    ui.label("输入间隔");
                    seconds(ui, interval_ms, 0.0..=5.0);
                });
                if ui.button("清空内容并改为按键录制").clicked() {
                    replace_action = Some(Action::KeySequence {
                        keys: Vec::new(),
                        interval_ms: *interval_ms,
                        mode: KeyMode::Tap,
                        hold_ms: default_key_hold_ms(),
                    });
                }
            }
            Action::Mouse { x, y, kind, click } => {
                ui.horizontal_wrapped(|ui| {
                    ui.selectable_value(kind, MouseKind::LeftClick, "左键点击");
                    ui.selectable_value(kind, MouseKind::RightClick, "右键点击");
                    ui.selectable_value(kind, MouseKind::Move, "移动到此处");
                });
                ui.horizontal(|ui| {
                    ui.label("X");
                    crate::gui::normal_numeric_cursor(
                        ui.add(egui::DragValue::new(x).range(0..=32767)),
                    );
                    ui.label("Y");
                    crate::gui::normal_numeric_cursor(
                        ui.add(egui::DragValue::new(y).range(0..=32767)),
                    );
                });
                if ui.button("3 秒后获取鼠标坐标").clicked() {
                    let binding = binding.clone();
                    self.job(ctx, task, true, move |cancel| {
                        let snapshot = binding.snapshot().context("请先绑定窗口")?;
                        let until = Instant::now() + Duration::from_secs(3);
                        while Instant::now() < until {
                            ensure!(!cancel.load(Ordering::Acquire), "已取消");
                            std::thread::sleep(Duration::from_millis(25));
                        }
                        ensure!(!cancel.load(Ordering::Acquire), "已取消");
                        let (x, y) =
                            binding.with_current_target(&snapshot, platform::cursor_client)?;
                        Ok(JobResult::Point(x, y))
                    });
                }
                ui.small("运行时切到绑定窗口并操作真实鼠标，结束后不返回原位。坐标相对绑定窗口。");
                if *kind != MouseKind::Move {
                    click_options(ui, click, None);
                }
            }
            action @ (Action::ImageClick { .. } | Action::WaitImage { .. }) => {
                self.image_step(ui, ctx, task, action, binding, can_verify);
            }
            _ => {
                ui.label("已保留旧事件的识别/点击方式。可删除后添加新的识图点击事件。");
            }
        }
        if let Some(action) = replace_action {
            self.cancel_key_capture();
            step.action = action;
        }
    }

    fn recorded_keys(&mut self, ui: &mut egui::Ui, keys: &mut Vec<u16>) {
        let Some(capture) = self.key_capture.clone() else {
            ui.label("按键录制尚未就绪");
            return;
        };
        let tag = self.capture_tag();
        if let Some(key) = capture.take_external(tag) {
            if let Some(index) = self.capture_index.take() {
                if let Some(existing) = keys.get_mut(index) {
                    *existing = key;
                } else if keys.len() < 256 {
                    keys.push(key);
                    self.reveal_key = Some(index);
                }
            }
        }
        ui.horizontal(|ui| {
            theme::heading(ui, Icon::Keyboard, "按键顺序");
            theme::status_chip(
                ui,
                &format!("{} / 256", keys.len()),
                theme::TEXT_SECONDARY,
                theme::HEADER_BG,
            );
            let recording = capture.external_active(tag) && self.capture_index == Some(keys.len());
            if ui
                .add_enabled(
                    keys.len() < 256,
                    theme::soft_button(if recording {
                        "请按一个键…"
                    } else {
                        "＋ 添加按键"
                    }),
                )
                .clicked()
            {
                if capture.arm_external(tag) {
                    self.capture_index = Some(keys.len());
                } else {
                    self.message = "请在 AutoKey 窗口内录制按键".into();
                }
            }
            if capture.external_active(tag) {
                if ui.button("取消录制").clicked() {
                    self.cancel_key_capture();
                }
            } else if keys.len() > 1 {
                theme::hint(ui, "点击序号调整顺序，点击按键重新录制");
            }
        });
        let mut remove = None;
        let mut move_key = None;
        let reveal = self.reveal_key.take();
        // Keep recording and timing controls visible for long sequences.
        let rows = ((ui.ctx().screen_rect().height() - 361.) / 31.)
            .floor()
            .clamp(3., 12.);
        let max_height = rows * 31. - 5.;
        ui.add_space(3.);
        egui::ScrollArea::vertical()
            .id_salt(("key-list", self.generation))
            .max_height(max_height)
            .min_scrolled_height(max_height)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                let cols = if ui.available_width() >= 555. { 3 } else { 2 };
                ui.spacing_mut().item_spacing = egui::vec2(12., 5.);
                let width =
                    ((ui.available_width() - 12. * (cols - 1) as f32) / cols as f32).floor();
                let armed = capture.external_active(tag);
                for (row, chunk) in keys.chunks(cols).enumerate() {
                    ui.horizontal(|ui| {
                        for (column, key) in chunk.iter().copied().enumerate() {
                            let index = row * cols + column;
                            let cell = ui.push_id(index, |ui| {
                                ui.allocate_ui_with_layout(
                                    egui::vec2(width, 26.),
                                    egui::Layout::left_to_right(egui::Align::Center),
                                    |ui| {
                                        ui.spacing_mut().item_spacing.x = 4.;
                                        ui.spacing_mut().button_padding.x = 3.;
                                        ui.spacing_mut().interact_size = egui::vec2(24., 26.);
                                        if let Some(to) = ui
                                            .add_enabled_ui(!armed, |ui| {
                                                self.order.show(ui, index, keys.len())
                                            })
                                            .inner
                                        {
                                            move_key = Some((index, to));
                                        }
                                        let label = if armed && self.capture_index == Some(index) {
                                            "录制中…".into()
                                        } else {
                                            crate::hotkey::key_display_name(key)
                                        };
                                        if ui
                                            .add_sized(
                                                [width - 74., 26.],
                                                theme::soft_button(&label).truncate(),
                                            )
                                            .on_hover_text(format!(
                                                "重新录制第 {} 个按键 · {label}",
                                                index + 1
                                            ))
                                            .clicked()
                                        {
                                            if capture.arm_external(tag) {
                                                self.capture_index = Some(index);
                                            } else {
                                                self.message = "请在 AutoKey 窗口内录制按键".into();
                                            }
                                        }
                                        if ui
                                            .add(theme::icon_button(
                                                Icon::X,
                                                theme::STOP_RED,
                                                "移除按键",
                                            ))
                                            .clicked()
                                        {
                                            remove = Some(index);
                                        }
                                    },
                                );
                            });
                            if Some(index) == reveal {
                                cell.response.scroll_to_me(None);
                            }
                        }
                    });
                }
            });
        if let Some(index) = remove {
            self.cancel_key_capture();
            self.order.clear();
            keys.remove(index);
        } else if let Some((from, to)) = move_key {
            self.cancel_key_capture();
            move_item(keys, from, to);
            self.reveal_key = Some(to);
        }
        if keys.is_empty() {
            theme::hint(ui, "点击「添加按键」，再按一次要录入的键");
        }
    }
}
fn seconds(ui: &mut egui::Ui, value: &mut u32, range: std::ops::RangeInclusive<f64>) {
    let mut seconds = f64::from(*value) / 1000.0;
    if crate::gui::normal_numeric_cursor(
        ui.add_sized(
            [86., 25.],
            egui::DragValue::new(&mut seconds)
                .speed(0.1)
                .range(range)
                .suffix(" 秒")
                .max_decimals(3),
        ),
    )
    .changed()
    {
        *value = (seconds * 1000.0).round() as u32;
    }
}

fn click_options(
    ui: &mut egui::Ui,
    options: &mut ClickOptions,
    continue_on_miss: Option<&mut bool>,
) {
    ui.horizontal(|ui| {
        theme::field_label(ui, 104., "移动后等待")
            .on_hover_text("移到目标后等待，再点击坐标或图片中心");
        crate::gui::normal_numeric_cursor(
            ui.add_sized(
                [86., 25.],
                egui::DragValue::new(&mut options.move_wait_ms)
                    .range(0..=5000)
                    .suffix(" 毫秒"),
            ),
        );
        if let Some(value) = continue_on_miss {
            ui.add_space(10.);
            ui.checkbox(value, "未命中时继续下一步")
                .on_hover_text("有效画面未命中时，跳过点击，按步骤延时继续。未勾选时结束本轮。没有有效画面、截图持续失败或已停止时不继续。");
        }
    });
}

fn action_style(action: &Action) -> (Icon, Color32) {
    match action {
        Action::WaitImage { .. } => (Icon::ScanEye, theme::MINT),
        Action::KeySequence { .. } | Action::Keys { .. } => (Icon::Keyboard, theme::ACCENT_BLUE),
        Action::Mouse { .. } | Action::Click { .. } => {
            (Icon::MousePointerClick, theme::WARNING_ORANGE)
        }
        _ => (Icon::ScanSearch, theme::IRIS),
    }
}
fn action_name(action: &Action) -> &'static str {
    match action {
        Action::KeySequence { .. } => "键盘事件",
        Action::Keys { text: true, .. } => "旧版文字输入",
        Action::Keys { .. } => "旧版键盘事件",
        Action::Mouse { .. } => "鼠标事件",
        Action::WaitImage { .. } => "等待图片",
        Action::ImageClick { .. } => "识图点击",
        _ => "旧版事件",
    }
}
fn action_summary(action: &Action) -> String {
    match action {
        Action::KeySequence { keys, mode, .. } => format!(
            "{} · {}",
            match mode {
                KeyMode::Tap => "点按",
                KeyMode::Hold => "按住",
                KeyMode::Down => "按下",
                KeyMode::Up => "松开",
            },
            keys.iter()
                .map(|key| crate::hotkey::key_display_name(*key))
                .take(20)
                .collect::<Vec<_>>()
                .join(" → ")
        ),
        Action::Keys { value, text, .. } => format!(
            "{}「{}」",
            if *text { "输入" } else { "按键" },
            value
                .replace(['\r', '\n'], " ")
                .chars()
                .take(70)
                .collect::<String>()
        ),
        Action::Mouse { x, y, kind, .. } => format!(
            "{} ({x}, {y})",
            match kind {
                MouseKind::LeftClick => "左键点击",
                MouseKind::RightClick => "右键点击",
                MouseKind::Move => "仅移动",
            }
        ),
        Action::WaitImage {
            templates,
            threshold,
            poll_ms,
            ..
        } => format!(
            "任一命中即继续 · {} 张 · {:.1}% · 每 {} 秒检测",
            templates.len(),
            *threshold as f64 / 10.0,
            *poll_ms as f64 / 1000.0
        ),
        Action::ImageClick {
            templates,
            threshold,
            continue_on_miss,
            ..
        } => format!(
            "{} 张图片 · 阈值 {:.1}% · {}",
            templates.len(),
            *threshold as f64 / 10.0,
            if *continue_on_miss {
                "未命中继续"
            } else {
                "点击中心"
            }
        ),
        _ => "保留原执行方式".into(),
    }
}
pub(crate) fn schedule_summary(task: &Task) -> String {
    match task.repeat_count {
        1 => "仅运行 1 次".into(),
        0 => format!(
            "持续循环 · 轮次间隔 {:.2} 秒",
            task.interval_ms as f64 / 1000.0
        ),
        n => format!(
            "运行 {n} 次 · 轮次间隔 {:.2} 秒",
            task.interval_ms as f64 / 1000.0
        ),
    }
}
fn wait_image() -> Action {
    Action::WaitImage {
        templates: Vec::new(),
        threshold: 900,
        poll_ms: 250,
        region: None,
    }
}

fn validate_step(step: &Step) -> Result<()> {
    // A release is valid in isolation while editing. Check cross-step flow on task save.
    let mut step = step.clone();
    step.enabled = true;
    let workflow = Workflow { steps: vec![step] };
    workflow.validate()?;
    workflow.validate_pictures()
}
fn validate_task(task: &Task) -> Result<()> {
    ensure!(!task.name.trim().is_empty(), "请填写任务名称");
    task.validate_schedule()?;
    let workflow = task.workflow();
    workflow.validate_run()?;
    workflow.validate_pictures()
}

#[cfg(test)]
mod key_recording_tests {
    use super::*;

    #[test]
    fn startup_follows_original_first_wait_only() {
        let task = Task {
            start_with_app: true,
            steps: vec![Step::new(wait_image()); 3],
            ..Default::default()
        };
        for (index, op, expected) in [
            (0, StepEdit::Move(1), false),
            (1, StepEdit::Move(0), false),
            (0, StepEdit::Delete, false),
            (0, StepEdit::Duplicate, true),
            (2, StepEdit::Move(1), true),
        ] {
            let mut draft = task.clone();
            op.apply_to_task(&mut draft, index).unwrap();
            assert_eq!(draft.auto_start(), expected);
        }
        let mut invalid = task.clone();
        invalid.steps[0].enabled = false;
        assert!(!invalid.auto_start());
        let json = serde_json::to_vec(&TaskBook {
            tasks: vec![invalid, task],
        })
        .unwrap();
        let loaded: TaskBook = serde_json::from_slice(&json).unwrap();
        assert!(!loaded.tasks[0].start_with_app);
        assert!(loaded.tasks[1].auto_start());
        assert!(!serde_json::from_str::<Task>("{}").unwrap().start_with_app);
    }

    #[test]
    fn step_operations_use_the_same_bounds_for_keyboard_menu_and_toolbar() {
        let mut steps = vec![Step::new(wait_image())];
        assert!(StepEdit::Move(0).apply(&mut steps, 0).is_none());
        assert!(StepEdit::Move(1).apply(&mut steps, 0).is_none());
        assert_eq!(StepEdit::Duplicate.apply(&mut steps, 0), Some(1));
        steps[1].delay_ms = 123;
        assert_eq!(StepEdit::Move(0).apply(&mut steps, 1), Some(0));
        assert_eq!(steps[0].delay_ms, 123);
        assert_eq!(steps[1].delay_ms, 0);
        assert_eq!(StepEdit::Delete.apply(&mut steps, 0), Some(0));
        assert!(!StepEdit::Duplicate.available(0, 100));
        assert!(!StepEdit::Delete.available(0, 0));
    }
    #[test]
    fn entering_step_editor_cancels_task_shortcut_even_with_draft_taken() {
        let capture = WindowKeyCapture::default();
        capture.arm_shortcut_for_test(555);
        let mut editor = Editor::default();
        editor.key_capture = Some(capture.clone());
        assert!(editor.draft.is_none());
        editor.open_step(
            Step::new(Action::Mouse {
                x: 0,
                y: 0,
                kind: MouseKind::Move,
                click: Default::default(),
            }),
            None,
        );
        assert!(!capture.external_active(555));
    }

    #[test]
    fn a_release_step_can_be_edited_before_its_task_has_a_prior_press() {
        let release = Step::new(Action::KeySequence {
            keys: vec![0x11],
            interval_ms: 10,
            mode: KeyMode::Up,
            hold_ms: 1000,
        });
        validate_step(&release).unwrap();
        let mut task = Task {
            name: "释放步骤".into(),
            steps: vec![release],
            ..Default::default()
        };
        assert!(validate_task(&task).is_err());
        task.steps.insert(
            0,
            Step::new(Action::KeySequence {
                keys: vec![0x11],
                interval_ms: 10,
                mode: KeyMode::Down,
                hold_ms: 1000,
            }),
        );
        validate_task(&task).unwrap();
    }

    #[test]
    fn suspension_cancels_temporary_work_and_preserves_the_task_and_step_drafts() {
        let capture = WindowKeyCapture::default();
        let mut editor = Editor::default();
        editor.key_capture = Some(capture.clone());
        editor.open_task(
            Task {
                name: "未保存任务".into(),
                ..Default::default()
            },
            None,
        );
        editor.open_step(
            Step::new(Action::KeySequence {
                keys: vec![0x41],
                interval_ms: 10,
                mode: KeyMode::Tap,
                hold_ms: 1000,
            }),
            None,
        );
        let task = editor.draft.as_ref().unwrap().task.clone();
        let step = editor.step.as_ref().unwrap().step.clone();
        let tag = editor.capture_tag();
        editor.capture_index = Some(0);
        capture.inject_external_result(tag, 0x42);
        let (_, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        editor.job = Some(Job {
            paste_focus: None,
            receiver,
            cancel: cancel.clone(),
            generation: editor.generation,
            started: Instant::now(),
            point: false,
        });

        editor.suspend();

        assert_eq!(editor.draft.as_ref().unwrap().task, task);
        assert_eq!(editor.step.as_ref().unwrap().step, step);
        assert!(editor.busy());
        assert!(editor.job.is_none());
        assert!(cancel.load(Ordering::Acquire));
        assert_eq!(editor.capture_index, None);
        assert_eq!(capture.take_external(tag), None);
    }

    #[test]
    fn only_tap_steps_accept_repeated_keys() {
        for mode in [KeyMode::Tap, KeyMode::Hold, KeyMode::Down, KeyMode::Up] {
            let step = Step::new(Action::KeySequence {
                keys: vec![0x41, 0x41],
                interval_ms: 10,
                mode,
                hold_ms: 1000,
            });
            assert_eq!(validate_step(&step).is_ok(), mode == KeyMode::Tap);
        }
    }

    #[test]
    fn recorded_keys_apply_to_the_selected_item_and_preserve_repeated_physical_keys() {
        let capture = WindowKeyCapture::default();
        let mut editor = Editor::default();
        editor.generation = 1;
        editor.key_capture = Some(capture.clone());
        let ctx = EguiContext::default();
        crate::gui::install_ui_fonts(&ctx);
        let mut keys = vec![0x41];
        let render = |editor: &mut Editor, keys: &mut Vec<u16>| {
            let _ = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| editor.recorded_keys(ui, keys));
            });
        };

        editor.capture_index = Some(keys.len());
        capture.inject_external_result(editor.capture_tag(), 0x41);
        render(&mut editor, &mut keys);
        assert_eq!(keys, [0x41, 0x41]);

        editor.capture_index = Some(0);
        capture.inject_external_result(editor.capture_tag(), 0x63);
        render(&mut editor, &mut keys);
        assert_eq!(keys, [0x63, 0x41]);
        assert_eq!(editor.capture_index, None);

        let saved = Action::KeySequence {
            keys,
            interval_ms: 25,
            mode: KeyMode::Hold,
            hold_ms: 500,
        };
        let encoded = serde_json::to_string(&saved).unwrap();
        let restored: Action = serde_json::from_str(&encoded).unwrap();
        assert_eq!(saved, restored);
        assert_eq!(action_summary(&restored), "按住 · 小键盘3 → A键");
    }

    #[test]
    fn a_closed_or_different_step_does_not_consume_another_steps_capture() {
        let capture = WindowKeyCapture::default();
        let mut editor = Editor::default();
        editor.generation = 3;
        editor.key_capture = Some(capture.clone());
        editor.capture_index = Some(0);
        let old_tag = editor.capture_tag();
        capture.inject_external_result(old_tag, 0x42);
        editor.close_step();
        assert_eq!(capture.take_external(old_tag), None);

        editor.generation += 1;
        editor.capture_index = Some(0);
        capture.inject_external_result(old_tag, 0x43);
        let ctx = EguiContext::default();
        crate::gui::install_ui_fonts(&ctx);
        let mut keys = vec![0x41];
        let _ = ctx.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| editor.recorded_keys(ui, &mut keys));
        });
        assert_eq!(keys, [0x41]);
        assert_eq!(capture.take_external(old_tag), Some(0x43));
    }
}
