use super::{counts, theme, Color32, Icon, Settings, MAX_TARGETS};
use crate::monitor::{text::MAX_CHARS, TextTarget};

#[derive(Default)]
pub(super) struct TextEditor {
    pub open: bool,
    value: String,
    editing: Option<u64>,
    tolerant: bool,
    error: String,
    focus: bool,
    licenses_open: bool,
}
impl TextEditor {
    pub fn licenses(&mut self, ui: &mut egui::Ui) {
        if ui
            .small_button("许可")
            .on_hover_text("本地识别模型与字典许可")
            .clicked()
        {
            self.licenses_open = true;
        }
        if self.licenses_open {
            egui::Window::new("文字识别组件许可")
                .open(&mut self.licenses_open)
                .default_width(510.)
                .default_height(320.)
                .vscroll(true)
                .show(ui.ctx(), |ui| {
                    ui.label(include_str!("../../../vendor/ocr/NOTICE"));
                    ui.separator();
                    ui.label(include_str!("../../../vendor/ocr/LICENSE"));
                    ui.separator();
                    ui.label(include_str!("../../../vendor/ocr/OpenCC-LICENSE.txt"));
                });
        }
    }
    fn reset(&mut self) {
        *self = Self {
            open: true,
            focus: true,
            ..Default::default()
        };
    }
    pub fn show(
        &mut self,
        ui: &mut egui::Ui,
        settings: &mut Settings,
        profile: &str,
        details: bool,
    ) {
        ui.horizontal(|ui| {
            ui.spacing_mut().button_padding.y = 2.;
            for (label, flag) in [("全部启用", true), ("全部停用", false)] {
                if ui.button(label).clicked() {
                    for t in &mut settings.texts {
                        t.enabled = flag;
                    }
                }
            }
            let n = settings.texts.iter().filter(|t| t.enabled).count();
            ui.colored_label(
                theme::TEXT_SECONDARY,
                format!("已启用 {n}  ·  {} / {MAX_TARGETS} 段", settings.texts.len()),
            );
        });
        ui.add_space(4.);
        let input = egui::ScrollArea::vertical()
            .id_salt("phrase_input")
            .max_height(if details && ui.ctx().screen_rect().height() < 530. {
                38.
            } else {
                64.
            })
            .show(ui, |ui| {
                ui.add(
                    egui::TextEdit::multiline(&mut self.value)
                        .id_salt(("monitor_phrase", profile))
                        .desired_rows(2)
                        .desired_width(f32::INFINITY)
                        .hint_text("输入或粘贴一段文字，可跨行"),
                )
            })
            .inner;
        if std::mem::take(&mut self.focus) {
            input.request_focus();
        }
        ui.horizontal(|ui| {
            ui.checkbox(&mut self.tolerant, "长句容错").on_hover_text(
                "至少 8 个字符的非数字短语，允许一处错字、漏字或多字。可能增加误报。",
            );
            let len = self.value.trim().chars().count();
            ui.small(format!("{len}/{MAX_CHARS}"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let edit = self.editing;
                let label = if edit.is_some() {
                    "保存修改"
                } else {
                    "添加文字"
                };
                if ui.add_enabled(len > 0, egui::Button::new(label)).clicked() {
                    match settings.save_text(edit, &self.value, self.tolerant) {
                        Ok(_) => self.reset(),
                        Err(e) => self.error = e.to_string(),
                    }
                }
                if edit.is_some() && ui.button("取消").clicked() {
                    self.reset();
                }
            });
        });
        if input.changed() {
            self.error.clear();
        }
        if self.error.is_empty() {
            ui.small("任一段命中即提示 · 忽略简繁、大小写和空白");
        } else {
            ui.colored_label(Color32::from_rgb(177, 51, 51), &self.error);
        }
        let height = (ui.available_height() - if details { 232. } else { 152. }).max(56.);
        let counts = counts::snapshot(profile);
        let mut delete = None;
        egui::ScrollArea::vertical()
            .id_salt("monitor_phrases")
            .max_height(height)
            .auto_shrink([false, true])
            .show(ui, |ui| {
                for (i, t) in settings.texts.iter_mut().enumerate() {
                    ui.push_id(t.id, |ui| {
                        let chosen = self.editing == Some(t.id);
                        let bg = if chosen {
                            theme::MINT_SOFT
                        } else {
                            theme::PANEL_BG
                        };
                        egui::Frame::none()
                            .fill(bg)
                            .rounding(6.)
                            .inner_margin(4.)
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 4.;
                                    ui.checkbox(&mut t.enabled, "")
                                        .on_hover_text("启用 / 停用这段文字");
                                    let name =
                                        t.value.split_whitespace().collect::<Vec<_>>().join(" ");
                                    let resp = ui
                                        .add_sized(
                                            [ui.available_width() - 86., 22.],
                                            egui::Label::new(name)
                                                .truncate()
                                                .sense(egui::Sense::click()),
                                        )
                                        .on_hover_text(&t.value);
                                    if ui
                                        .add(theme::icon_button(
                                            Icon::Pencil,
                                            theme::ACCENT_BLUE,
                                            "编辑文字",
                                        ))
                                        .clicked()
                                        || resp.clicked()
                                    {
                                        self.edit(t);
                                    }
                                    if ui
                                        .add(theme::icon_button(
                                            Icon::Trash2,
                                            theme::TEXT_SECONDARY,
                                            "删除文字",
                                        ))
                                        .clicked()
                                    {
                                        delete = Some(i);
                                    }
                                });
                                ui.horizontal(|ui| {
                                    ui.small(format!(
                                        "#{}   {}",
                                        i + 1,
                                        if t.tolerant {
                                            "长句容错"
                                        } else {
                                            "精确匹配"
                                        }
                                    ));
                                    ui.colored_label(
                                        theme::TEXT_SECONDARY,
                                        format!("{} 次", counts.get(&t.id).copied().unwrap_or(0)),
                                    );
                                    if ui
                                        .add(theme::icon_button(
                                            Icon::RotateCcw,
                                            theme::TEXT_SECONDARY,
                                            "重置文字命中次数",
                                        ))
                                        .clicked()
                                    {
                                        counts::reset(profile, t.id);
                                    }
                                });
                            });
                    });
                }
            });
        if let Some(index) = delete {
            let removed = settings.texts.remove(index);
            if self.editing == Some(removed.id) {
                self.reset();
            }
            counts::reset(profile, removed.id);
        }
    }
    fn edit(&mut self, target: &TextTarget) {
        self.editing = Some(target.id);
        self.value.clone_from(&target.value);
        self.tolerant = target.tolerant;
        self.focus = true;
        self.error.clear();
    }
}
