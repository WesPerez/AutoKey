//! UI panel for the "蘑菇识别" tab.

use super::{ClickMode, Phase, Snapshot};
use crate::gui::theme::{ACCENT_BLUE, BORDER, CARD_BG, STOP_RED, TEXT_PRIMARY, TEXT_SECONDARY};
use eframe::egui;

pub(super) struct UiActions {
    pub toggle: bool,
    pub clear_log: bool,
}

pub(super) fn show_panel(
    ctx: &egui::Context,
    running: bool,
    snap: &Snapshot,
    auto_monitor: &mut bool,
    auto_click: &mut bool,
    auto_confirm: &mut bool,
    click_mode: &mut ClickMode,
) -> UiActions {
    let mut actions = UiActions {
        toggle: false,
        clear_log: false,
    };

    egui::CentralPanel::default().show(ctx, |ui| {
        egui::ScrollArea::vertical().show(ui, |ui| {
            ui.add_space(4.0);

            // Header & controls card
            egui::Frame::none()
                .fill(CARD_BG)
                .stroke(egui::Stroke::new(1.0, BORDER))
                .rounding(8.0)
                .inner_margin(egui::Margin::same(14.0))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("蘑菇识别 · 菲欧娜自动追踪")
                                .size(16.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        ui.add_space(10.0);
                        let (badge_text, badge_color) = phase_badge(snap.phase);
                        egui::Frame::none()
                            .fill(badge_color.gamma_multiply(0.14))
                            .rounding(4.0)
                            .inner_margin(egui::Margin::symmetric(8.0, 3.0))
                            .show(ui, |ui| {
                                ui.label(
                                    egui::RichText::new(badge_text)
                                        .size(12.0)
                                        .strong()
                                        .color(badge_color),
                                );
                            });

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let btn = if running {
                                egui::Button::new(
                                    egui::RichText::new("停止监控")
                                        .color(egui::Color32::WHITE)
                                        .strong(),
                                )
                                .fill(STOP_RED)
                                .min_size(egui::vec2(96.0, 30.0))
                            } else {
                                egui::Button::new(
                                    egui::RichText::new("开启监控")
                                        .color(egui::Color32::WHITE)
                                        .strong(),
                                )
                                .fill(ACCENT_BLUE)
                                .min_size(egui::vec2(96.0, 30.0))
                            };
                            if ui.add(btn).clicked() {
                                actions.toggle = true;
                            }
                        });
                    });

                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new(&snap.message)
                            .size(13.0)
                            .color(TEXT_SECONDARY),
                    );

                    ui.add_space(10.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.checkbox(auto_monitor, "绑定后自动开启识别监控");
                        ui.add_space(12.0);
                        ui.checkbox(auto_click, "自动点击数字 (1-4，默认关闭)");
                        ui.add_space(12.0);
                        ui.checkbox(auto_confirm, "完成后自动点击确认 (默认关闭)");
                        ui.add_space(12.0);
                        ui.label("点击方式:");
                        ui.radio_value(click_mode, ClickMode::Auto, "前台自动");
                        ui.radio_value(click_mode, ClickMode::Background, "后台消息");
                    });
                });

            ui.add_space(10.0);

            // Live 4-slot tracker + 4-round answers card
            egui::Frame::none()
                .fill(CARD_BG)
                .stroke(egui::Stroke::new(1.0, BORDER))
                .rounding(8.0)
                .inner_margin(egui::Margin::same(14.0))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("实时追踪状态")
                                .size(14.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.label(
                                egui::RichText::new(format!(
                                    "已完成 {} 轮闭环 · 轮询 {:.0}/画面变化 {:.0} FPS · 截图 {:.1}ms · 识别 {:.1}ms",
                                    snap.completed_runs,
                                    snap.fps,
                                    snap.changed_fps,
                                    snap.last_capture_ms,
                                    snap.last_proc_ms
                                ))
                                .size(12.0)
                                .color(TEXT_SECONDARY),
                            );
                        });
                    });

                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("当前目标槽位:").color(TEXT_SECONDARY));
                        ui.add_space(6.0);
                        for slot in 1..=4u8 {
                            let active = snap.target_slot == Some(slot);
                            let fill = if active {
                                ACCENT_BLUE
                            } else {
                                egui::Color32::from_rgb(240, 243, 248)
                            };
                            let text_col = if active {
                                egui::Color32::WHITE
                            } else {
                                TEXT_PRIMARY
                            };
                            egui::Frame::none()
                                .fill(fill)
                                .stroke(egui::Stroke::new(1.0, BORDER))
                                .rounding(6.0)
                                .inner_margin(egui::Margin::symmetric(18.0, 8.0))
                                .show(ui, |ui| {
                                    ui.label(
                                        egui::RichText::new(if active {
                                            format!("{slot} ★")
                                        } else {
                                            format!("{slot}")
                                        })
                                        .size(15.0)
                                        .strong()
                                        .color(text_col),
                                    );
                                });
                            ui.add_space(6.0);
                        }
                    });

                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("本局 4 次答案:").color(TEXT_SECONDARY));
                        ui.add_space(6.0);
                        for round in 0..4usize {
                            let label = snap
                                .answers
                                .get(round)
                                .map(|d| format!("第{}轮: {d}", round + 1))
                                .unwrap_or_else(|| format!("第{}轮: -", round + 1));
                            let filled = snap.answers.get(round).is_some();
                            egui::Frame::none()
                                .fill(if filled {
                                    egui::Color32::from_rgb(232, 245, 236)
                                } else {
                                    egui::Color32::from_rgb(246, 247, 250)
                                })
                                .stroke(egui::Stroke::new(1.0, BORDER))
                                .rounding(5.0)
                                .inner_margin(egui::Margin::symmetric(10.0, 5.0))
                                .show(ui, |ui| {
                                    ui.label(
                                        egui::RichText::new(label)
                                            .size(13.0)
                                            .color(if filled {
                                                egui::Color32::from_rgb(22, 118, 62)
                                            } else {
                                                TEXT_SECONDARY
                                            }),
                                    );
                                });
                            ui.add_space(4.0);
                        }
                    });

                    ui.add_space(6.0);
                    ui.label(
                        egui::RichText::new(format!(
                            "总捕获/画面变化/内容未变: {}/{}/{} · 截图失败: {} · 弹窗状态: {}",
                            snap.frames,
                            snap.changed_frames,
                            snap.unchanged_frames,
                            snap.capture_failures,
                            if snap.popup_visible { "已锁定中央弹窗" } else { "等待出现" }
                        ))
                        .size(12.0)
                        .color(TEXT_SECONDARY),
                    );
                    if let Some(cue) = snap.initial_cue {
                        ui.label(
                            egui::RichText::new(format!("初始锁定方式: {cue}"))
                                .size(12.0)
                                .color(TEXT_SECONDARY),
                        );
                    }
                });

            ui.add_space(10.0);

            // Event log card
            egui::Frame::none()
                .fill(CARD_BG)
                .stroke(egui::Stroke::new(1.0, BORDER))
                .rounding(8.0)
                .inner_margin(egui::Margin::same(14.0))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            egui::RichText::new("执行记录")
                                .size(14.0)
                                .strong()
                                .color(TEXT_PRIMARY),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.small_button("清空").clicked() {
                                actions.clear_log = true;
                            }
                        });
                    });
                    ui.add_space(6.0);
                    if snap.logs.is_empty() {
                        ui.label(
                            egui::RichText::new("暂无记录 · 开启监控后默认仅识别并写入 logs/ 持久化日志，不执行自动点击。")
                                .size(12.0)
                                .color(TEXT_SECONDARY),
                        );
                    } else {
                        for line in snap.logs.iter().rev().take(12) {
                            ui.label(egui::RichText::new(line).size(12.0).color(TEXT_PRIMARY));
                        }
                    }
                });
        });
    });

    actions
}

fn phase_badge(phase: Phase) -> (&'static str, egui::Color32) {
    match phase {
        Phase::Idle => ("待机", egui::Color32::from_rgb(107, 114, 128)),
        Phase::WaitingPopup => ("等待弹窗", egui::Color32::from_rgb(37, 99, 235)),
        Phase::LockingTarget => ("锁定初始目标", egui::Color32::from_rgb(217, 119, 6)),
        Phase::TrackingShuffle => ("高速追踪中", egui::Color32::from_rgb(220, 38, 38)),
        Phase::WaitingConfirm => ("等待确认框", egui::Color32::from_rgb(124, 58, 237)),
    }
}
