use super::*;
use crate::gui::theme::{self, Icon};
use crate::key_capture::WindowKeyCapture;
use eframe::egui::{self, Color32, RichText};
use std::path::PathBuf;
const JUMP_TAG: u64 = 0x4E41564A554D50;
const ROPE_TAG: u64 = 0x4E4156524F50;
const COLLECT_TAG: u64 = 0x4E4156434F4C;
// The Windows message hook and the root viewport are on the same thread.
// A pending paste belongs only to the selected tab and is cleared on exit.
thread_local! {
    static SAMPLE_PASTE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}
pub(crate) fn native_message(msg: &windows::Win32::UI::WindowsAndMessaging::MSG) {
    if SAMPLE_PASTE.get().is_some()
        && !crate::key_capture::recording_in(msg.hwnd.0 as isize)
        && crate::workflow::clipboard::native_paste(msg)
    {
        SAMPLE_PASTE.set(Some(true));
    }
}
pub(crate) fn suspend_paste() {
    SAMPLE_PASTE.set(None);
}
#[derive(PartialEq, Eq, Clone, Copy)]
enum Job {
    Startup,
    Navigate,
    Map,
    Prompt,
}
#[derive(Default)]
struct PreviewCache {
    scene: Option<Scene>,
    failures: Vec<Move>,
    keys: (bool, Option<u16>),
    path: Option<(Option<Point>, Vec<Move>)>,
}
impl PreviewCache {
    fn route(
        &mut self,
        scene: &Scene,
        failures: &[Move],
        options: Options,
    ) -> Option<(Option<Point>, &[Move])> {
        let keys = (options.jump.is_some(), options.rope);
        if self.keys != keys || self.scene.as_ref() != Some(scene) || failures != self.failures {
            self.keys = keys;
            self.scene = Some(scene.clone());
            self.failures.clear();
            self.failures.extend_from_slice(failures);
            self.path = scene.preview_with_jump(failures, keys.0, keys.1);
        }
        self.path
            .as_ref()
            .map(|(landing, path)| (*landing, path.as_slice()))
    }
}
pub struct Panel {
    binding: Arc<WindowBinding>,
    tasks: Tasks,
    capture: WindowKeyCapture,
    gate: Arc<OutputGate>,
    options: Options,
    cancel: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
    generation: u64,
    settings_file: Option<PathBuf>,
    pending_save: bool,
    state: Arc<Mutex<State>>,
    texture: Option<egui::TextureHandle>,
    preview_cache: PreviewCache,
}
fn path() -> std::path::PathBuf {
    crate::config::app_directory().join("navigation.json")
}
fn load_options() -> Result<Options> {
    if cfg!(test) {
        return Ok(Options::default());
    }
    read_options(&path())
}
fn read_options(file: &std::path::Path) -> Result<Options> {
    match std::fs::read(file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Options::default()),
        Err(e) => Err(e.into()),
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
    }
}
fn save_options(file: &std::path::Path, options: &Options, explicit: bool) -> Result<()> {
    if !explicit {
        // Never silently replace an unreadable configuration with defaults.
        let previous = read_options(file)?;
        if previous == *options {
            return Ok(());
        }
    }
    crate::config::write_json_atomic(file, options)
}
impl Panel {
    pub fn new(
        gate: Arc<OutputGate>,
        binding: Arc<WindowBinding>,
        book: Arc<parking_lot::RwLock<crate::workflow::TaskBook>>,
        commands: std::sync::mpsc::Sender<crate::AppCommand>,
        capture: WindowKeyCapture,
    ) -> Self {
        let mut state = State::default();
        let mut options = load_options().unwrap_or_else(|e| {
            crate::logging::log_error("nav_settings", &e);
            state.message = "寻路设置读取失败，暂用默认值，原文件未修改".into();
            Options::default()
        });
        options.clamp();
        keys::VIRTUAL.store(options.virtual_key, Ordering::Release);
        let mut panel = Self {
            generation: binding.generation(),
            settings_file: (!cfg!(test)).then(path),
            pending_save: false,
            binding,
            tasks: Tasks { book, commands },
            capture,
            gate,
            options,
            cancel: Default::default(),
            worker: None,
            state: Arc::new(Mutex::new(state)),
            texture: None,
            preview_cache: Default::default(),
        };
        if panel.options.start_with_app {
            panel.start(Job::Startup);
        }
        panel
    }
    #[cfg(test)]
    pub fn sample_fixture(&mut self) {
        let file = std::env::temp_dir().join(format!("navigation-test-{}.png", fastrand::u64(..)));
        super::tests::map((60, 112), Some((88, 32)))
            .save(&file)
            .unwrap();
        self.samples(vec![file.clone(); 32]);
        let deadline = Instant::now() + Duration::from_secs(15);
        while self.running() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(10));
        }
        std::fs::remove_file(file).unwrap();
        assert_eq!(self.state.lock().samples.len(), 32);
    }

    #[cfg(test)]
    pub fn fixture(&self, im: image::RgbaImage) {
        let s = Vision::default().read(&im).unwrap();
        let mut state = self.state.lock();
        state.preview = Some(map_preview(&im, s.frame));
        state.scene = Some(s);
    }
    #[cfg(test)]
    pub fn prompt_fixture(&mut self, im: image::RgbaImage) {
        self.state.lock().prompts = vec![collection::Reading::new(
            &arrows::Detector::default().read(&im),
        )];
        self.capture.inject_external_result(COLLECT_TAG, 90);
    }
    pub fn status(&self) -> String {
        self.state.lock().message.clone()
    }
    pub fn running(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| !w.is_finished())
    }
    pub fn stop(&self) {
        self.request_stop("panel");
    }
    pub(crate) fn shutdown(&self) {
        self.request_stop("shutdown");
    }
    fn request_stop(&self, source: &str) {
        if !self.cancel.swap(true, Ordering::AcqRel) && self.running() {
            crate::logging::navigation("nav_stop", &format!("source={source}"));
        }
        if let Some(w) = &self.worker {
            w.thread().unpark()
        }
    }
    pub(crate) fn sync_binding(&mut self) {
        let current = self.binding.generation();
        if self.generation == current {
            return;
        }
        let running = self.running();
        if running && (!self.gate.navigation_running() || self.cancel.load(Ordering::Acquire)) {
            // A preview or a stopping worker cannot take over a new binding.
            // Leave the generation pending until that worker has exited.
            return;
        }
        self.generation = current;
        if !running && self.options.start_with_app && self.binding.snapshot().is_some() {
            self.start(Job::Startup);
        }
    }
    pub fn toggle(&mut self) {
        if self.running() {
            self.stop()
        } else {
            self.start(Job::Navigate)
        }
    }
    fn start(&mut self, job: Job) {
        if self.running() {
            return;
        }
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
        self.capture.cancel_external(JUMP_TAG);
        self.capture.cancel_external(ROPE_TAG);
        self.capture.cancel_external(COLLECT_TAG);
        self.texture = None;
        *self.state.lock() = State::default();
        let initial = self
            .binding
            .snapshot()
            .filter(|s| self.binding.is_current(s));
        if initial.is_none() && matches!(job, Job::Map | Job::Prompt) {
            self.state.lock().message = "请先绑定目标窗口".into();
            return;
        }
        self.cancel = Default::default();
        let source = if job == Job::Startup {
            "source=binding"
        } else {
            "source=manual"
        };
        self.state.lock().message = if initial.is_none() {
            crate::logging::navigation("nav_wait_binding", source);
            "寻路已开启 · 等待绑定目标窗口"
        } else {
            "正在定位地图"
        }
        .into();
        let options = self.options;
        let tasks = self.tasks.clone();
        let gate = self.gate.clone();
        let binding = self.binding.clone();
        let epoch = gate.navigation_epoch();
        let escape = matches!(job, Job::Map | Job::Prompt).then(crate::hook::escape_epoch);
        let cancel = self.cancel.clone();
        let state = self.state.clone();
        let requested = initial.as_ref().is_some_and(|snap| {
            job != Job::Startup
                && binding.is_current(snap)
                && !keys::focused(snap.target())
                && snap.target().request_navigation_focus()
        });
        let navigation =
            matches!(job, Job::Startup | Job::Navigate).then(|| gate.navigation_started());
        match thread::Builder::new()
            .name("minimap-navigation".into())
            .spawn(move || {
                let _navigation = navigation;
                let mut initial = initial;
                let mut requested = requested;
                let mut source = source;
                loop {
                    let snap = if let Some(initial) = initial.take() {
                        initial
                    } else {
                        loop {
                            if cancel.load(Ordering::Acquire) || gate.navigation_epoch() != epoch {
                                state.lock().message = "已停止寻路".into();
                                return;
                            }
                            if let Some(snap) = binding.snapshot().filter(|s| binding.is_current(s))
                            {
                                break snap;
                            }
                            thread::park_timeout(Duration::from_millis(250));
                        }
                    };
                    let mut w = Worker {
                        run_id: keys::owner(),
                        frames: 0,
                        options,
                        tasks: tasks.clone(),
                        gate: gate.clone(),
                        binding: binding.clone(),
                        snap,
                        epoch,
                        escape,
                        cancel: cancel.clone(),
                        state: state.clone(),
                        vision: Default::default(),
                        roi: None,
                        wide_capture: false,
                        last_preview: None,
                        target: None,
                    };
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        if matches!(job, Job::Startup | Job::Navigate) {
                            w.event("nav_start", source);
                        }
                        w.prepare_capture(requested)?;
                        match job {
                            Job::Prompt => w
                                .scan_prompt()
                                .map(|s| format!("方向预览 {} · 未发送按键", s.text())),
                            Job::Map => w.run(true),
                            Job::Navigate | Job::Startup => w.monitor(),
                        }
                    }));
                    if matches!(job, Job::Startup | Job::Navigate)
                        && matches!(result, Ok(Err(_)))
                        && !binding.is_current(&w.snap)
                        && !cancel.load(Ordering::Acquire)
                        && gate.navigation_epoch() == epoch
                        && w.escape.is_none_or(|e| crate::hook::escape_epoch() == e)
                    {
                        w.event("nav_rebind", "released old window");
                        *state.lock() = State::default();
                        w.status("寻路已开启 · 等待绑定目标窗口");
                        requested = false;
                        source = "source=rebind";
                        continue;
                    }
                    let msg = match result {
                        Ok(Ok(m)) => m,
                        Ok(Err(e)) => format!("{e:#}"),
                        Err(_) => "寻路线程异常退出".into(),
                    };
                    w.event(
                        "navigation",
                        format!("stop steps={} reason={msg}", w.state.lock().steps),
                    );
                    w.status(msg);
                    break;
                }
            }) {
            Ok(handle) => self.worker = Some(handle),
            Err(e) => self.state.lock().message = e.to_string(),
        }
    }
    pub(crate) fn samples(&mut self, paths: Vec<PathBuf>) {
        if self.running() {
            return;
        }
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
        self.capture.cancel_external(JUMP_TAG);
        self.capture.cancel_external(ROPE_TAG);
        self.capture.cancel_external(COLLECT_TAG);
        self.cancel = Default::default();
        let cancel = self.cancel.clone();
        let state = self.state.clone();
        self.texture = None;
        *state.lock() = State {
            message: "正在识别样图 · 仅预览".into(),
            ..Default::default()
        };
        let escape = crate::hook::escape_epoch();
        match thread::Builder::new()
            .name("navigation-samples".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    samples::analyze(paths, &state, &cancel, escape)
                }));
                let msg = match result {
                    Ok(Ok(m)) => m,
                    Ok(Err(e)) => format!("{e:#}"),
                    Err(_) => "样图解码异常".into(),
                };
                crate::logging::navigation("nav_samples", &msg);
                state.lock().message = msg;
            }) {
            Ok(w) => self.worker = Some(w),
            Err(e) => self.state.lock().message = e.to_string(),
        }
    }
    fn record(&mut self, ui: &mut egui::Ui, tag: u64, label: &str) {
        let key = if tag == JUMP_TAG {
            &mut self.options.jump
        } else if tag == ROPE_TAG {
            &mut self.options.rope
        } else {
            &mut self.options.collect
        };
        if let Some(v) = self.capture.take_external(tag) {
            if keys::action_key(v) {
                *key = Some(v);
            } else if v != 27 {
                self.state.lock().message = "请选择单个按键，避开方向键和修饰键".into();
            }
        }
        let armed = self.capture.external_active(tag);
        let text = if armed {
            "请按键…".into()
        } else {
            key.map_or("未设置".into(), crate::hotkey::key_display_name)
        };
        let title = ui.label(label);
        if tag == JUMP_TAG {
            title.on_hover_text("抓绳时先跳再按 ↑。下跳时先按住 ↓ 再点这个键，落到下一层。");
        } else if tag == ROPE_TAG {
            title.on_hover_text("按一次直达同一竖线最高平台，留空则只走普通路线");
        }
        if ui
            .add_sized([59., 26.], egui::Button::new(text))
            .on_hover_text("点击后按一个键，Esc 取消录制")
            .clicked()
            && !self.capture.arm_external(tag)
        {
            self.state.lock().message = "请在 AutoKey 内录制按键".into();
        }
        if ui
            .small_button("×")
            .on_hover_text(if armed {
                "取消录制"
            } else {
                "清空按键"
            })
            .clicked()
        {
            self.capture.cancel_external(tag);
            if !armed {
                *key = None;
            }
        }
    }
    fn persist(&mut self, explicit: bool) -> bool {
        self.pending_save = false;
        let Some(file) = &self.settings_file else {
            return true;
        };
        match save_options(file, &self.options, explicit) {
            Ok(()) => {
                crate::logging::navigation("nav_settings", &format!("saved={:?}", self.options));
                self.state.lock().message = "已保存寻路、采集与方向设置".into();
                true
            }
            Err(e) => {
                crate::logging::log_error("nav_settings", &e);
                self.state.lock().message = format!("设置仅本次生效，保存失败：{e:#}");
                false
            }
        }
    }
    pub(crate) fn flush_settings(&mut self) {
        if self.pending_save {
            self.persist(false);
        }
    }
    #[cfg(test)]
    pub(crate) fn test_settings_file(&mut self, file: PathBuf) {
        self.options = read_options(&file).unwrap();
        self.settings_file = Some(file);
    }
    fn settings(&mut self, ui: &mut egui::Ui) {
        let before = self.options;
        let mut explicit = false;
        ui.horizontal(|ui| theme::heading(ui, Icon::SlidersHorizontal, "移动与采集"));
        ui.add_space(3.);
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.;
            for (tag, label) in [
                (JUMP_TAG, "跳跃键"),
                (ROPE_TAG, "绳索"),
                (COLLECT_TAG, "采集键"),
            ] {
                ui.push_id(tag, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 3.;
                        self.record(ui, tag, label);
                    })
                });
            }
        });
        let enabled = self.options.collect.is_some();
        if self.gate.navigating() {
            theme::hint(ui, "寻路或后续任务首轮执行中，自动按键暂缓输出。");
        } else if enabled {
            ui.label(if self.options.follow.is_some() {
                "方向发完，后续任务首轮结束后开启自动按键。"
            } else {
                "到点采集，发完四个方向后开启自动按键。"
            });
        } else {
            theme::hint(ui, "采集键留空时到点后等待下一个紫点。");
        }
        ui.separator();
        ui.add_enabled_ui(enabled, |ui| {
            ui.horizontal(|ui| {
                ui.label("识别超时");
                timing(ui, &mut self.options.arrow_timeout, 500..=15000);
                ui.add_space(10.);
                ui.label("首键及键间随机 500–1000 ms");
            });
            ui.horizontal(|ui| {
                ui.label("采集重试");
                ui.add(
                    egui::DragValue::new(&mut self.options.collect_retries)
                        .range(0..=3)
                        .suffix(" 次"),
                )
                .on_hover_text(
                    "方向未连续确认且画面持续不完整时，等待 3 秒复核位置再采集。冲突或手动接手后不重试。设为 0 可关闭。",
                );
                theme::hint(ui, "未确认时等 3 秒复核");
            });
            let book = self.tasks.book.read();
            let selected = book
                .tasks
                .iter()
                .find(|t| Some(t.id) == self.options.follow);
            let display = |t: &crate::workflow::Task| {
                let name: String = t.name.chars().take(16).collect();
                format!(
                    "{name} · {} 步",
                    t.steps.iter().filter(|s| s.enabled).count()
                )
            };
            let missing = selected.is_none() && self.options.follow.is_some();
            let uses_mouse = selected.is_some_and(|task| {
                task.steps.iter().any(|s| {
                    use crate::workflow::Action;
                    s.enabled
                        && matches!(
                            s.action,
                            Action::Mouse { .. } | Action::Click { .. } | Action::ImageClick { .. }
                        )
                })
            });
            let selected_name = selected.map_or_else(
                || {
                    if missing {
                        "任务已删除，请重新选择".into()
                    } else {
                        "无 · 继续等待紫点".into()
                    }
                },
                display,
            );
            ui.horizontal(|ui| {
                ui.label("后续任务");
                egui::ComboBox::from_id_salt("nav_follow")
                    .width(253.)
                    .selected_text(selected_name)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.options.follow, None, "无 · 继续等待紫点");
                        for t in &book.tasks {
                            ui.selectable_value(&mut self.options.follow, Some(t.id), display(t))
                                .on_hover_text(format!(
                                    "{} · 启动延迟 {} ms · {}",
                                    t.name,
                                    t.start_delay_ms,
                                    crate::workflow::ui::schedule_summary(t)
                                ));
                        }
                    });
            });
            if missing {
                ui.colored_label(
                    Color32::from_rgb(186, 79, 0),
                    "原后续任务已删除，采集后将跳过编排。",
                );
            } else if uses_mouse {
                ui.colored_label(
                    Color32::from_rgb(170, 74, 0),
                    "按任务设置循环，每轮可能操作真实鼠标。",
                );
            } else if selected.is_some() {
                ui.weak("首轮识图超时也会恢复按键。后续轮次照常运行。");
            } else {
                ui.weak("可选择一个已保存的编排任务。");
            }
        });
        ui.separator();
        ui.horizontal(|ui| {
            ui.label(RichText::new("公共方向键").strong());
            ui.radio_value(&mut self.options.virtual_key, false, "扩展扫描码");
            ui.radio_value(&mut self.options.virtual_key, true, "虚拟键");
        })
        .response
        .on_hover_text("前台方向键使用系统输入，后台沿用窗口消息。普通自动按键不变。");
        ui.collapsing("寻路时间设置", |ui| {
            egui::Grid::new("navigation_timing")
                .spacing([12., 4.])
                .show(ui, |ui| {
                    for (name, val, range, end) in [
                        ("等待紫点", &mut self.options.idle, 100..=2000, false),
                        ("移动复查", &mut self.options.moving, 25..=120, true),
                        ("横移按住", &mut self.options.tap, 20..=250, false),
                        ("攀爬超时", &mut self.options.timeout, 800..=12000, true),
                    ] {
                        ui.label(name);
                        timing(ui, val, range);
                        if end {
                            ui.end_row();
                        }
                    }
                });
        });
        ui.add_space(5.);
        ui.horizontal(|ui| {
            if ui.add(theme::primary("保存设置")).clicked() {
                explicit = true;
            }
            if ui.button("恢复默认").clicked() {
                self.options = Default::default();
                self.capture.cancel_external(JUMP_TAG);
                self.capture.cancel_external(ROPE_TAG);
                self.capture.cancel_external(COLLECT_TAG);
            }
            theme::hint(ui, "更改自动保存");
        });
        if explicit {
            self.persist(true);
        } else {
            self.pending_save |= before != self.options;
            if !ui.ctx().input(|i| i.pointer.primary_down()) || before.follow != self.options.follow
            {
                self.flush_settings();
            }
        }
        keys::VIRTUAL.store(self.options.virtual_key, Ordering::Release);
    }
    fn prompt_panel(&mut self, ui: &mut egui::Ui, busy: bool, allow_import: bool) {
        ui.separator();
        ui.horizontal(|ui| {
            theme::heading(ui, Icon::Images, "方向与样图");
            if ui
                .add_enabled(!busy, egui::Button::new("预览方向"))
                .on_hover_text("短时识别绑定窗口内的一组箭头，不发送按键")
                .clicked()
            {
                self.start(Job::Prompt);
            }
            if ui
                .add_enabled(allow_import && !busy, theme::soft_button("粘贴样图"))
                .on_hover_text(
                    "粘贴地图或方向截图，也可拖入最多 32 张图片。点击地图结果查看路线，仅预览。",
                )
                .clicked()
            {
                self.samples(Vec::new());
            }
            theme::hint(ui, "Ctrl+V 或拖入多张图");
        });
        let mut state = self.state.lock();
        if state.prompts.is_empty() {
            theme::hint(ui, "采集后自动识别。可用地图或方向截图测试，不发键。");
        } else {
            let mut selected = None;
            let bottom = ui.clip_rect().bottom() - 14.;
            let height = (bottom - ui.cursor().top()).clamp(58., 280.);
            egui::ScrollArea::vertical()
                .id_salt("sample-results")
                .auto_shrink([false, true])
                .max_height(height)
                .min_scrolled_height(height)
                .show(ui, |ui| {
                    for (n, item) in state.prompts.iter().enumerate() {
                        ui.horizontal(|ui| {
                            if state.prompts.len() > 1 {
                                ui.label(
                                    RichText::new(format!("{:02}", n + 1))
                                        .monospace()
                                        .color(theme::TEXT_MUTED),
                                );
                            }
                            let map = state.samples.iter().find(|m| m.index == n);
                            if let Some(m) = map {
                                let scene = &m.scene;
                                let note = m.status(self.options);
                                if ui
                                    .selectable_label(state.selected == Some(n), "地图")
                                    .on_hover_text("查看此图的平台、绳子和路线")
                                    .clicked()
                                {
                                    selected = Some(n);
                                }
                                if item.sequence.is_none() {
                                    ui.add(
                                        egui::Label::new(format!(
                                            "黄 {}  紫 {}  ·  {note}",
                                            pos(scene.player),
                                            pos(scene.goal)
                                        ))
                                        .truncate(),
                                    )
                                    .on_hover_text(note);
                                    return;
                                }
                            }
                            if let Some(seq) = item.sequence {
                                ui.label(
                                    RichText::new(seq.text())
                                        .size(21.)
                                        .strong()
                                        .color(theme::ACCENT_BLUE_DARK),
                                );
                            }
                            if state.sent > 0 {
                                ui.label(format!("已发 {}/4", state.sent));
                            }
                            ui.add(egui::Label::new(&item.note).truncate())
                                .on_hover_text(&item.note);
                        });
                    }
                });
            if let Some(index) = selected {
                state.select_map(index);
                ui.ctx().request_repaint();
            }
        }
    }
    pub fn show(&mut self, ctx: &egui::Context, modal_open: bool) {
        let editing = ctx
            .memory(|m| m.focused())
            .is_some_and(|id| egui::TextEdit::load_state(ctx, id).is_some());
        let allow_import = !modal_open
            && !self.running()
            && !self.capture.external_active(JUMP_TAG)
            && !self.capture.external_active(ROPE_TAG)
            && !self.capture.external_active(COLLECT_TAG)
            && !editing
            && !ctx.memory(|m| m.any_popup_open());
        let paste = SAMPLE_PASTE.replace(allow_import.then_some(false)) == Some(true);
        if allow_import {
            let files: Vec<_> = ctx.input(|i| {
                i.raw
                    .dropped_files
                    .iter()
                    .filter_map(|f| f.path.clone())
                    .take(33)
                    .collect()
            });
            if !files.is_empty()
                || paste
                || ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Paste(_))))
            {
                self.samples(files);
            }
        }
        let busy = self.running();
        let title = self
            .binding
            .snapshot()
            .map(|s| s.target().title())
            .unwrap_or_else(|| "未绑定 · 请在上方选择目标窗口".into());
        egui::CentralPanel::default().show(ctx, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.horizontal(|ui| {
                    theme::heading(ui, Icon::Map, "小地图寻路");
                    if ui
                        .checkbox(&mut self.options.start_with_app, "随绑定开启")
                        .on_hover_text(
                            "每次绑定窗口后持续监听紫点。手动停止后，下次绑定会重新开启。",
                        )
                        .changed()
                    {
                        if !self.persist(false) {
                            self.options.start_with_app = !self.options.start_with_app;
                        } else if self.options.start_with_app && !self.running() {
                            self.start(Job::Startup);
                        }
                    }
                    ui.add_space(6.);
                    if ui
                        .add_enabled(!busy, egui::Button::new("预览识别"))
                        .on_hover_text("只读取可见的地图，不发送按键")
                        .clicked()
                    {
                        self.start(Job::Map);
                    }
                    if ui.button("打开日志目录").clicked() {
                        let dir = crate::config::app_directory().join("logs");
                        if let Err(e) = std::process::Command::new("explorer.exe").arg(dir).spawn()
                        {
                            self.state.lock().message = e.to_string();
                        }
                    }
                    ui.add(
                        egui::Label::new(RichText::new(&title).color(theme::TEXT_SECONDARY))
                            .truncate(),
                    )
                    .on_hover_text(title);
                });
                ui.add_space(4.);
                ui.colored_label(
                    theme::TEXT_SECONDARY,
                    "预览不发键。执行中按 Esc 停止，等待目标时 Esc 不关闭监听。",
                );
                ui.add_space(6.);
                ui.spacing_mut().item_spacing.x = 10.;
                ui.columns(2, |c| {
                    let compact = ctx.screen_rect().height() < 530.;
                    let panel = theme::card().inner_margin(if compact { 9. } else { 12. });
                    panel.show(&mut c[0], |left| {
                        left.set_width(left.available_width());
                        left.spacing_mut().item_spacing.x = 6.;
                        let mut state = self.state.lock();
                        let preview = state.preview.take();
                        let scene = state.scene.clone();
                        let failures = state.failures.clone();
                        let steps = state.steps;
                        let elapsed = state.elapsed;
                        let selected = state.selected;
                        drop(state);
                        let subtitle = selected.map_or_else(
                            || "识别与路线".into(),
                            |n| format!("识别与路线 · 样图 {:02}（仅预览）", n + 1),
                        );
                        left.horizontal(|ui| theme::heading(ui, Icon::Route, &subtitle));
                        if let Some(image) = preview {
                            if let Some(texture) = &mut self.texture {
                                texture.set(image, Default::default());
                            } else {
                                self.texture = Some(ctx.load_texture(
                                    "navigation_map",
                                    image,
                                    Default::default(),
                                ));
                            }
                        }
                        let width = left.available_width() - 2.;
                        let height = if compact && scene.is_some() {
                            118.
                        } else if compact {
                            148.
                        } else {
                            185.
                        };
                        let can_paste = allow_import && !busy && scene.is_none();
                        let sense = if can_paste {
                            egui::Sense::click()
                        } else {
                            egui::Sense::hover()
                        };
                        let (rect, area_response) =
                            left.allocate_exact_size(egui::vec2(width, height), sense);
                        if can_paste
                            && area_response
                                .on_hover_cursor(egui::CursorIcon::PointingHand)
                                .on_hover_text("单击粘贴截图，仅预览识别结果")
                                .clicked()
                        {
                            self.samples(Vec::new());
                        }
                        let paint = left.painter();
                        paint.rect_filled(rect, 8., theme::TEXT_PRIMARY);
                        if let (Some(tex), Some(s)) = (&self.texture, &scene) {
                            let scale = (width / tex.size_vec2().x).min(height / tex.size_vec2().y);
                            let area = egui::Rect::from_center_size(
                                rect.center(),
                                tex.size_vec2() * scale,
                            );
                            paint.image(
                                tex.id(),
                                area,
                                egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
                                Color32::WHITE,
                            );
                            let at = |(x, y): Point| {
                                area.left_top() + egui::vec2(x as f32, y as f32) * scale
                            };
                            let base = if s.terrain.anchored {
                                (15. * s.frame[3] as f32 / 175.).round() as i32
                            } else if s.terrain.dark {
                                15
                            } else {
                                12
                            };
                            for a in &s.terrain.shelves {
                                paint.line_segment(
                                    [at((a.l, a.y + base)), at((a.r, a.y + base))],
                                    (1.4, Color32::LIGHT_GREEN),
                                );
                            }
                            for r in &s.terrain.ropes {
                                paint.line_segment(
                                    [
                                        at((r.x, s.terrain.shelves[r.upper].y + base)),
                                        at((r.x, s.terrain.shelves[r.lower].y + base)),
                                    ],
                                    (
                                        1.5,
                                        if r.score < 65 {
                                            Color32::GOLD
                                        } else {
                                            Color32::LIGHT_RED
                                        },
                                    ),
                                );
                            }
                            if let (Some(mut p), Some((landing, path))) = (
                                s.player,
                                self.preview_cache.route(s, &failures, self.options),
                            ) {
                                if let Some(end) = landing {
                                    paint.line_segment([at(p), at(end)], (2., Color32::GOLD));
                                    p = end;
                                }
                                for m in path {
                                    paint
                                        .line_segment([at(p), at(m.to)], (2., Color32::LIGHT_BLUE));
                                    p = m.to;
                                }
                            }
                            left.label(format!(
                                "{} · 平台 {} 段    候选绳 {} 根    {:.1} ms",
                                if s.terrain.anchored {
                                    "地标匹配"
                                } else {
                                    "自动识别"
                                },
                                s.terrain.shelves.len(),
                                s.terrain.ropes.len(),
                                elapsed
                            ));
                            left.label(format!(
                                "黄点 {}     紫点 {}     动作 {} 次",
                                pos(s.player),
                                if s.tracked {
                                    format!("{}（跟踪）", pos(s.goal))
                                } else {
                                    pos(s.goal)
                                },
                                steps
                            ));
                        } else {
                            theme::paint_icon(
                                paint,
                                rect.center() - egui::vec2(0., 16.),
                                Icon::Scan,
                                32.,
                                Color32::from_rgb(117, 249, 207),
                            );
                            paint.text(
                                rect.center() + egui::vec2(0., 18.),
                                egui::Align2::CENTER_CENTER,
                                if busy {
                                    "正在识别…"
                                } else {
                                    "单击粘贴或拖入地图截图"
                                },
                                egui::FontId::proportional(15.),
                                Color32::LIGHT_GRAY,
                            );
                        }
                        left.horizontal(|ui| {
                            for (color, label) in [
                                (theme::MINT, "平台"),
                                (theme::STOP_RED, "候选绳"),
                                (Color32::from_rgb(208, 147, 6), "待验证"),
                                (theme::ACCENT_BLUE, "路线"),
                            ] {
                                let (rect, _) = ui
                                    .allocate_exact_size(egui::vec2(14., 3.), egui::Sense::hover());
                                ui.painter().rect_filled(rect, 1., color);
                                ui.colored_label(theme::TEXT_SECONDARY, label);
                                ui.add_space(4.);
                            }
                        });
                        self.prompt_panel(left, busy, allow_import);
                    });
                    panel.show(&mut c[1], |ui| {
                        ui.set_width(ui.available_width());
                        ui.spacing_mut().item_spacing =
                            egui::vec2(7., if compact { 7. } else { 9. });
                        ui.add_enabled_ui(!busy, |ui| self.settings(ui));
                    });
                });
            });
        });
    }
}
fn timing(ui: &mut egui::Ui, val: &mut u64, range: std::ops::RangeInclusive<u64>) {
    crate::gui::normal_numeric_cursor(ui.add(egui::DragValue::new(val).range(range).suffix(" ms")));
}
fn pos(p: Option<Point>) -> String {
    p.map_or("—".into(), |(x, y)| format!("({x}, {y})"))
}
impl Drop for Panel {
    fn drop(&mut self) {
        suspend_paste();
        self.flush_settings();
        self.shutdown();
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

#[test]
fn all_navigation_options_survive_restart_clear_and_corrupt_file() {
    let file = std::env::temp_dir().join(format!("nav-{}.json", fastrand::u64(..)));
    let mut options = Options {
        start_with_app: true,
        jump: Some(88),
        rope: Some(82),
        collect: Some(90),
        follow: Some(15082723674243556179),
        arrow_timeout: 2135,
        collect_retries: 3,
        virtual_key: true,
        idle: 450,
        moving: 60,
        tap: 90,
        timeout: 3500,
    };
    save_options(&file, &options, false).unwrap();
    assert_eq!(read_options(&file).unwrap(), options);
    options.collect = None;
    save_options(&file, &options, false).unwrap();
    assert_eq!(read_options(&file).unwrap(), options);
    options.follow = None;
    save_options(&file, &options, false).unwrap();
    assert_eq!(read_options(&file).unwrap(), options);
    save_options(&file, &Options::default(), false).unwrap();
    assert_eq!(read_options(&file).unwrap(), Options::default());
    std::fs::write(&file, b"broken").unwrap();
    assert!(save_options(&file, &options, false).is_err());
    assert_eq!(std::fs::read(&file).unwrap(), b"broken");
    std::fs::remove_file(file).unwrap();
}

#[test]
fn manual_navigation_survives_rebinding_and_rearms_after_stop() {
    use crate::input::tests::HiddenWindow;
    let win = HiddenWindow::create(Default::default());
    let mut panel = Panel::new(
        Default::default(),
        Default::default(),
        Default::default(),
        std::sync::mpsc::channel().0,
        Default::default(),
    );
    panel.options.start_with_app = true;
    panel.toggle();
    for _ in 0..2 {
        panel.binding.bind_hidden_for_test(win.0);
        panel.sync_binding();
        let until = Instant::now() + Duration::from_secs(3);
        while panel.status().contains("等待绑定") {
            assert!(Instant::now() < until && panel.running());
            thread::sleep(Duration::from_millis(10));
        }
        panel.binding.clear();
        panel.sync_binding();
        while !panel.status().contains("等待绑定") {
            assert!(
                Instant::now() < until && panel.running(),
                "{}",
                panel.status()
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
    panel.stop();
    panel.worker.take().unwrap().join().unwrap();
    panel.sync_binding();
    assert!(!panel.running());
    panel.binding.bind_hidden_for_test(win.0);
    panel.sync_binding();
    assert!(panel.running());
    panel.stop();
    // A bind can arrive before the cancelled listener has actually exited.
    panel.binding.bind_hidden_for_test(win.0);
    panel.sync_binding();
    let until = Instant::now() + Duration::from_secs(3);
    while panel.cancel.load(Ordering::Acquire) {
        assert!(Instant::now() < until);
        thread::sleep(Duration::from_millis(10));
        panel.sync_binding();
    }
    assert!(panel.running());
    panel.stop();
    panel.worker.take().unwrap().join().unwrap();
    assert!(win.key_message().is_none());
}

#[test]
fn app_start_waits_without_a_binding_and_can_be_stopped_from_the_tray() {
    let mut panel = Panel::new(
        Default::default(),
        Default::default(),
        Default::default(),
        std::sync::mpsc::channel().0,
        Default::default(),
    );
    assert!(!panel.options.start_with_app && !panel.running());
    panel.start(Job::Startup);
    assert!(panel.running());
    assert!(panel.status().contains("等待绑定"));
    assert!(panel.gate.navigation_running());
    assert!(!panel.gate.automatic_paused());
    panel.stop();
    panel.worker.take().unwrap().join().unwrap();
    assert!(panel.status().contains("已停止"));
    assert!(!panel.gate.navigation_running());
}
