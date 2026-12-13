use super::{Action, AppPreferences};
use crate::{key_capture::WindowKeyCapture, profiles::ProfileHandle, workflow::TaskBook};
use parking_lot::RwLock;

pub(super) const TAG: u64 = 0x434f4e54524f4c;

pub struct Editor {
    draft: AppPreferences,
    recording: Option<Action>,
    capture: WindowKeyCapture,
    error: String,
}

impl Drop for Editor {
    fn drop(&mut self) {
        self.capture.cancel_external(TAG);
    }
}

impl Editor {
    pub fn new(preferences: &AppPreferences, capture: &WindowKeyCapture) -> Self {
        capture.cancel();
        Self {
            draft: preferences.clone(),
            recording: None,
            capture: capture.clone(),
            error: String::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn inject_key(&mut self, action: Action, key: u16) {
        self.recording = Some(action);
        self.capture.inject_external_result(TAG, key);
    }

    // Returns true when the dialog has closed. Only the four shortcut fields
    // are committed, preserving tray/background/profile changes made meanwhile.
    pub fn show(
        &mut self,
        ctx: &egui::Context,
        preferences: &RwLock<AppPreferences>,
        tasks: &TaskBook,
        profiles: &ProfileHandle,
    ) -> bool {
        if let Some(key) = self.capture.take_shortcut(TAG) {
            if let Some(action) = self.recording.take() {
                if key.key == 0x1b {
                    self.error.clear();
                } else if let Err(error) = super::validate_key(key) {
                    self.error = error.to_string();
                } else {
                    action.set(&mut self.draft, Some(key));
                    self.error.clear();
                }
            }
        }
        let mut open = true;
        let mut close = false;
        egui::Window::new("设置")
            .id(egui::Id::new("control_shortcut_settings"))
            .open(&mut open)
            .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
            .collapsible(false)
            .resizable(false)
            .default_width(356.0)
            .show(ctx, |ui| {
                ui.label(egui::RichText::new("快捷键").strong().size(16.0));
                ui.label(
                    egui::RichText::new("点击按键后录制，Esc 取消录制；清除后可用界面按钮操作。")
                        .small()
                        .color(egui::Color32::GRAY),
                );
                ui.add_space(10.0);
                egui::Grid::new("control_shortcut_rows")
                    .spacing([16.0, 12.0])
                    .show(ui, |ui| {
                        for action in Action::ALL {
                            ui.label(action.label());
                            let armed =
                                self.recording == Some(action) && self.capture.external_active(TAG);
                            let label = if armed {
                                "请按快捷键…".into()
                            } else {
                                action
                                    .key(&self.draft)
                                    .map_or("点击录制".into(), |key| key.label())
                            };
                            if ui
                                .add_sized([152.0, 28.0], egui::Button::new(label).selected(armed))
                                .clicked()
                                && self.capture.arm_control(TAG)
                            {
                                self.recording = Some(action);
                                self.error.clear();
                            }
                            if ui
                                .small_button("清除")
                                .on_hover_text(format!("清除{}快捷键", action.label()))
                                .clicked()
                            {
                                self.capture.cancel_external(TAG);
                                self.recording = None;
                                action.set(&mut self.draft, None);
                                self.error.clear();
                            }
                            ui.end_row();
                        }
                    });
                ui.add_space(10.0);
                let conflict = super::validate(&self.draft, tasks)
                    .err()
                    .map(|e| e.to_string());
                for action in Action::ALL {
                    if action.key(&self.draft) == action.key(&preferences.read()) {
                        if let Some(error) = crate::workflow::shortcut::ERRORS
                            .read()
                            .get(&crate::workflow::shortcut::Owner::Control(action))
                        {
                            ui.colored_label(
                                egui::Color32::from_rgb(180, 45, 45),
                                format!("{}：{error}", action.label()),
                            );
                        }
                    }
                }
                if let Some(error) = conflict
                    .as_deref()
                    .or_else(|| (!self.error.is_empty()).then_some(self.error.as_str()))
                {
                    ui.colored_label(egui::Color32::from_rgb(180, 45, 45), error);
                }
                ui.separator();
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(
                            conflict.is_none() && !self.capture.external_active(TAG),
                            egui::Button::new("保存设置"),
                        )
                        .clicked()
                    {
                        let mut current = preferences.write();
                        for action in Action::ALL {
                            action.set(&mut current, action.key(&self.draft));
                        }
                        super::publish(&current);
                        drop(current);
                        profiles.request_autosave();
                        close = true;
                    }
                    if ui.button("取消").clicked() {
                        close = true;
                    }
                });
            });
        close || !open
    }
}
