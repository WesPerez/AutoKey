use super::*;
use crate::key_capture::WindowKeyCapture;
use eframe::egui::{self, Color32, RichText};
use std::path::PathBuf;
const JUMP_TAG: u64 = 0x4E41564A554D50;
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
    Navigate,
    Map,
    Prompt,
}
pub struct Panel {
    binding: Arc<WindowBinding>,
    tasks: Tasks,
    capture: WindowKeyCapture,
    gate: Arc<OutputGate>,
    options: Options,
    cancel: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
    state: Arc<Mutex<State>>,
    texture: Option<egui::TextureHandle>,
}
fn path() -> std::path::PathBuf {
    crate::config::app_directory().join("navigation.json")
}
fn load_options() -> Result<Options> {
    if cfg!(test) {
        return Ok(Options::default());
    }
    match std::fs::read(path()) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Options::default()),
        Err(e) => Err(e.into()),
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
    }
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
        Self {
            binding,
            tasks: Tasks { book, commands },
            capture,
            gate,
            options,
            cancel: Default::default(),
            worker: None,
            state: Arc::new(Mutex::new(state)),
            texture: None,
        }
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
        self.cancel.store(true, Ordering::Release);
        if let Some(w) = &self.worker {
            w.thread().unpark()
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
        self.capture.cancel_external(COLLECT_TAG);
        self.texture = None;
        *self.state.lock() = State::default();
        let Some(snap) = self.binding.snapshot() else {
            self.state.lock().message = "请先绑定目标窗口".into();
            return;
        };
        self.cancel = Default::default();
        if job != Job::Prompt {
            self.state.lock().message = "正在定位地图".into();
        }
        let mut w = Worker {
            run_id: keys::owner(),
            frames: 0,
            options: self.options,
            tasks: self.tasks.clone(),
            gate: self.gate.clone(),
            binding: self.binding.clone(),
            snap,
            epoch: self.gate.navigation_epoch(),
            escape: crate::hook::escape_epoch(),
            cancel: self.cancel.clone(),
            state: self.state.clone(),
            vision: Default::default(),
            roi: None,
            last_preview: None,
            step_px: None,
            target: None,
        };
        match thread::Builder::new()
            .name("minimap-navigation".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match job {
                    Job::Prompt => w
                        .scan_prompt(false)
                        .map(|s| format!("方向预览 {} · 未发送按键", s.text())),
                    Job::Map | Job::Navigate => w.run(job == Job::Map),
                }));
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
        } else {
            &mut self.options.collect
        };
        if let Some(v) = self.capture.take_external(tag) {
            if keys::action_key(v) {
                *key = Some(v);
                self.state.lock().message = format!("已设置{label} · 保存后下次启动沿用");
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
        ui.label(label);
        if ui
            .add_sized([75., 26.], egui::Button::new(text))
            .on_hover_text("点击后按一个键，Esc 取消录制")
            .clicked()
            && !self.capture.arm_external(tag)
        {
            self.state.lock().message = "请在 AutoKey 内录制按键".into();
        }
        if ui
            .small_button(if armed { "取消" } else { "清空" })
            .clicked()
        {
            self.capture.cancel_external(tag);
            if !armed {
                *key = None;
            }
        }
    }
    fn settings(&mut self, ui: &mut egui::Ui) {
        ui.label(RichText::new("移动与采集").strong());
        ui.horizontal(|ui| {
            self.record(ui, JUMP_TAG, "跳跃键");
            ui.add_space(12.);
            self.record(ui, COLLECT_TAG, "采集键");
        });
        let enabled = self.options.collect.is_some();
        if enabled {
            ui.label("到点采集一次，确认四个方向后从左到右依次按键。");
        } else {
            ui.weak("采集键留空时到点即停。设置后自动识别并输入方向。");
        }
        ui.separator();
        ui.add_enabled_ui(enabled, |ui| {
            ui.horizontal(|ui| {
                ui.label("识别超时");
                timing(ui, &mut self.options.arrow_timeout, 500..=15000);
                ui.add_space(10.);
                ui.label("方向间隔");
                timing(ui, &mut self.options.arrow_gap, 35..=1000);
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
                        "无 · 方向输入后结束".into()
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
                        ui.selectable_value(&mut self.options.follow, None, "无 · 方向输入后结束");
                        for t in &book.tasks {
                            ui.selectable_value(&mut self.options.follow, Some(t.id), display(t))
                                .on_hover_text(format!(
                                    "{} · 启动延迟 {} ms",
                                    t.name, t.start_delay_ms
                                ));
                        }
                    });
            });
            if missing {
                ui.colored_label(
                    Color32::from_rgb(186, 79, 0),
                    "原后续任务已删除，启动前请重新选择。",
                );
            } else if uses_mouse {
                ui.colored_label(
                    Color32::from_rgb(170, 74, 0),
                    "后续任务会操作真实鼠标，只执行一轮。",
                );
            } else {
                ui.weak("在「任务编排」建按键、点击或识图步骤。这里只执行一轮。");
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
            if ui.button("保存设置").clicked() {
                self.state.lock().message =
                    match crate::config::write_json_atomic(&path(), &self.options) {
                        Ok(()) => {
                            crate::logging::navigation(
                                "nav_settings",
                                &format!("saved={:?}", self.options),
                            );
                            "已保存寻路、采集与方向设置".into()
                        }
                        Err(e) => {
                            crate::logging::log_error("nav_settings", &e);
                            e.to_string()
                        }
                    };
            }
            if ui.button("恢复默认").clicked() {
                self.options = Default::default();
                self.capture.cancel_external(JUMP_TAG);
                self.capture.cancel_external(COLLECT_TAG);
            }
            ui.weak("保存后下次启动沿用");
        });
        keys::VIRTUAL.store(self.options.virtual_key, Ordering::Release);
    }
    fn prompt_panel(&mut self, ui: &mut egui::Ui, busy: bool) {
        ui.separator();
        ui.horizontal(|ui| {
            ui.label(RichText::new("方向与样图").strong());
            if ui
                .add_enabled(!busy, egui::Button::new("预览方向"))
                .on_hover_text("短时识别绑定窗口内的一组箭头，不发送按键")
                .clicked()
            {
                self.start(Job::Prompt);
            }
            if ui
                .add_enabled(!busy, egui::Button::new("粘贴样图"))
                .on_hover_text(
                    "粘贴地图或方向截图，也可拖入最多 32 张图片。点击地图结果查看路线，仅预览。",
                )
                .clicked()
            {
                self.samples(Vec::new());
            }
            ui.weak("Ctrl+V 或拖入多张图");
        });
        let mut state = self.state.lock();
        if state.prompts.is_empty() {
            ui.weak("采集后自动识别。可用地图或方向截图测试，不发键。");
        } else {
            let mut selected = None;
            for (n, item) in state.prompts.iter().enumerate() {
                ui.horizontal(|ui| {
                    if state.prompts.len() > 1 {
                        ui.label(format!("{:02}", n + 1));
                    }
                    let map = state.samples.iter().find(|m| m.index == n);
                    if let Some(m) = map {
                        let scene = &m.scene;
                        let note = preview_status(scene, self.options.jump.is_some());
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
                                .size(22.)
                                .strong()
                                .color(Color32::from_rgb(17, 85, 153)),
                        );
                    }
                    if state.sent > 0 {
                        ui.label(format!("已发 {}/4", state.sent));
                    }
                    ui.add(egui::Label::new(&item.note).truncate())
                        .on_hover_text(&item.note);
                });
            }
            if let Some(index) = selected {
                state.select_map(index);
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
                    ui.heading("小地图寻路");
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
                    ui.add(egui::Label::new(title).truncate());
                });
                ui.add_space(5.);
                ui.label("预览不发键。点右上角「启动」后切回绑定窗口，保持前台。紫点出现后自动移动，按 Esc 停止。");
                ui.separator();
                ui.columns(2, |c| {
                    let left = &mut c[0];
                    let mut state = self.state.lock();
                    let preview = state.preview.take();
                    let scene = state.scene.clone();
                    let failures = state.failures.clone();
                    let steps = state.steps;
                    let elapsed = state.elapsed;
                    let selected = state.selected;
                    drop(state);
                    left.label(
                        RichText::new(selected.map_or_else(
                            || "识别与路线".into(),
                            |n| format!("识别与路线 · 样图 {:02}（仅预览）", n + 1),
                        ))
                        .strong(),
                    );
                    if let Some(image) = preview {
                        self.texture =
                            Some(ctx.load_texture("navigation_map", image, Default::default()));
                    }
                    let width = left.available_width() - 2.;
                    let height = if ctx.screen_rect().height() < 530. {
                        148.
                    } else {
                        185.
                    };
                    let (rect, _) =
                        left.allocate_exact_size(egui::vec2(width, height), egui::Sense::hover());
                    let paint = left.painter();
                    paint.rect_filled(rect, 8., Color32::from_rgb(18, 36, 50));
                    if let (Some(tex), Some(s)) = (&self.texture, &scene) {
                        let scale = (width / tex.size_vec2().x).min(height / tex.size_vec2().y);
                        let area =
                            egui::Rect::from_center_size(rect.center(), tex.size_vec2() * scale);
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
                            s.preview_with_jump(&failures, self.options.jump.is_some()),
                        ) {
                            if let Some(end) = landing {
                                paint.line_segment([at(p), at(end)], (2., Color32::GOLD));
                                p = end;
                            }
                            for m in path {
                                paint.line_segment([at(p), at(m.to)], (2., Color32::LIGHT_BLUE));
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
                        paint.text(
                            rect.center(),
                            egui::Align2::CENTER_CENTER,
                            "预览识别后显示地图与路线",
                            egui::FontId::proportional(15.),
                            Color32::LIGHT_GRAY,
                        );
                    }
                    left.label("绿色平台  ·  红色候选绳  ·  黄色待验证  ·  蓝色路线");
                    self.prompt_panel(left, busy);
                    c[1].add_enabled_ui(!busy, |ui| self.settings(ui));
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
        self.stop();
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}
