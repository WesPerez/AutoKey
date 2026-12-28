//! One image editor for presence conditions and image clicks.
use super::*;

impl Editor {
    pub(super) fn show_image_preview(&mut self, ctx: &EguiContext) -> bool {
        let Some(index) = self.preview_index else {
            return false;
        };
        let picture = self
            .step
            .as_ref()
            .and_then(|draft| match &draft.step.action {
                Action::ImageClick { templates, .. } | Action::WaitImage { templates, .. } => {
                    templates.get(index)
                }
                _ => None,
            });
        let Some((_, texture)) =
            picture.and_then(|p| self.thumbs.iter().find(|(png, _)| Arc::ptr_eq(png, &p.png)))
        else {
            self.preview_index = None;
            return false;
        };
        let mut open = true;
        let mut back = false;
        egui::Window::new(format!("候选图 {}", index + 1))
            .id(egui::Id::new("workflow-preview"))
            .anchor(egui::Align2::CENTER_CENTER, [0., 0.])
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .show(ctx, |ui| {
                theme::image_preview(ui, texture);
                ui.vertical_centered(|ui| back = ui.button("返回编辑").clicked());
            });
        if !open || back || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.preview_index = None;
        }
        true
    }

    pub(super) fn image_step(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &EguiContext,
        task: u64,
        action: &mut Action,
        binding: &Arc<WindowBinding>,
        can_verify: bool,
    ) {
        let (mode, templates, threshold, timeout, poll_ms, region, click) = match action {
            Action::ImageClick {
                continue_on_miss,
                templates,
                threshold,
                timeout_ms,
                poll_ms,
                region,
                click,
            } => {
                ui.colored_label(
                    theme::WARNING_ORANGE,
                    "前台点击 · 多张图只点击达标且得分最高的一张，同分按排列顺序",
                );
                (
                    MatchMode::Unique,
                    templates,
                    threshold,
                    Some(timeout_ms),
                    poll_ms,
                    region,
                    Some((click, continue_on_miss)),
                )
            }
            Action::WaitImage {
                templates,
                threshold,
                poll_ms,
                region,
            } => {
                ui.colored_label(
                    theme::MINT,
                    "等待任一图片出现  ·  仅检查绑定窗口，不点击、不切换前台",
                );
                (
                    MatchMode::Presence,
                    templates,
                    threshold,
                    None,
                    poll_ms,
                    region,
                    None,
                )
            }
            _ => return,
        };
        let presence = mode == MatchMode::Presence;
        ui.add_space(4.);
        let epoch = PASTE_REQUEST.load(Ordering::Acquire);
        let mut verify = false;
        let button = ui
            .horizontal(|ui| {
                let paste = ui
                    .add_enabled(templates.len() < 8, theme::soft_button("粘贴图片"))
                    .clicked();
                theme::status_chip(
                    ui,
                    &format!("候选图  {}/8", templates.len()),
                    theme::TEXT_SECONDARY,
                    theme::HEADER_BG,
                );
                if ui.available_width() > 340. && templates.len() > 1 {
                    theme::hint(
                        ui,
                        if presence {
                            "任一命中即可"
                        } else {
                            "只点最高分"
                        },
                    );
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    verify = ui
                        .add_enabled(
                            can_verify && !templates.is_empty(),
                            egui::Button::new("验证匹配（不点击）"),
                        )
                        .on_hover_text(if !can_verify {
                            "请先停止运行中的任务"
                        } else if presence {
                            "临时隐藏编辑窗口，仅检查当前一帧，不执行后续步骤"
                        } else {
                            "临时隐藏编辑窗口，按本步骤的时间设置查找图片，验证后恢复"
                        })
                        .clicked();
                });
                paste
            })
            .inner;
        let mut add_picture = false;
        let paste_id = ui.id().with("paste-gallery");
        let mut remove = None;
        ui.horizontal(|ui| {
            let side = ((ui.available_width() - ui.spacing().item_spacing.x * 7.) / 8.)
                .floor()
                .min(78.);
            for (i, picture) in templates.iter().enumerate() {
                ui.push_id(i, |ui| {
                    if !self
                        .thumbs
                        .iter()
                        .any(|(png, _)| Arc::ptr_eq(png, &picture.png))
                    {
                        if let Ok(image) = mode.decode(picture) {
                            let texture = ctx.load_texture(
                                format!("template-{i}"),
                                egui::ColorImage::from_rgba_unmultiplied(
                                    [image.width() as usize, image.height() as usize],
                                    image.as_raw(),
                                ),
                                egui::TextureOptions::NEAREST,
                            );
                            self.thumbs.push((picture.png.clone(), texture));
                        }
                    }
                    let texture = self
                        .thumbs
                        .iter()
                        .find(|(png, _)| Arc::ptr_eq(png, &picture.png))
                        .map(|(_, t)| t);
                    let (rect, r) =
                        ui.allocate_exact_size(egui::vec2(side, 64.), egui::Sense::click());
                    r.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::WidgetType::Button,
                            ui.is_enabled(),
                            format!("预览候选图 {}", i + 1),
                        )
                    });
                    ui.painter().rect(
                        rect,
                        6.,
                        theme::PANEL_BG,
                        egui::Stroke::new(
                            1.,
                            if r.hovered() || r.has_focus() {
                                theme::ACCENT_BLUE
                            } else {
                                theme::BORDER
                            },
                        ),
                    );
                    if let Some(texture) = texture {
                        let size = texture.size_vec2();
                        let scale = ((side - 8.) / size.x).min(46. / size.y).min(3.);
                        let dest = egui::Rect::from_center_size(
                            rect.center() + egui::vec2(0., 5.),
                            size * scale,
                        );
                        ui.painter().image(
                            texture.id(),
                            dest,
                            egui::Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
                            Color32::WHITE,
                        );
                        if r.clicked() {
                            self.preview_index = Some(i);
                        }
                        r.on_hover_cursor(egui::CursorIcon::ZoomIn)
                            .on_hover_text(format!(
                                "候选图 {} · {} × {} px · 单击预览",
                                i + 1,
                                size.x,
                                size.y
                            ));
                    } else {
                        theme::paint_icon(
                            ui.painter(),
                            rect.center(),
                            Icon::ImageOff,
                            20.,
                            theme::STOP_RED,
                        );
                        r.on_hover_text("图片无法读取，请重新粘贴");
                    }
                    let delete = egui::Rect::from_min_size(
                        rect.right_top() - egui::vec2(19., 0.),
                        egui::vec2(19., 19.),
                    );
                    let del = ui
                        .interact(delete, ui.id().with("remove"), egui::Sense::click())
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text(format!("移除候选图 {}", i + 1));
                    del.widget_info(|| {
                        egui::WidgetInfo::labeled(
                            egui::WidgetType::Button,
                            ui.is_enabled(),
                            format!("移除候选图 {}", i + 1),
                        )
                    });
                    ui.painter().rect_filled(delete, 5., theme::CARD_BG);
                    theme::paint_icon(
                        ui.painter(),
                        delete.center(),
                        Icon::X,
                        14.,
                        if del.hovered() || del.has_focus() {
                            theme::STOP_RED
                        } else {
                            theme::TEXT_SECONDARY
                        },
                    );
                    if del.clicked() {
                        remove = Some(i);
                    }
                });
            }
            if templates.len() < 8 {
                let empty = templates.is_empty();
                let width = if empty { ui.available_width() } else { side };
                let (rect, _) =
                    ui.allocate_exact_size(egui::vec2(width, 64.), egui::Sense::hover());
                let r = ui
                    .interact(rect, paste_id, egui::Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(if empty {
                        "单击后按 Ctrl+V 或 V 粘贴"
                    } else {
                        "单击继续粘贴"
                    });
                r.widget_info(|| {
                    egui::WidgetInfo::labeled(
                        egui::WidgetType::Button,
                        ui.is_enabled(),
                        if empty {
                            "聚焦后按 Ctrl+V 粘贴候选图"
                        } else {
                            "继续粘贴候选图"
                        },
                    )
                });
                let active = r.has_focus() || r.hovered();
                ui.painter().rect(
                    rect,
                    6.,
                    if active {
                        theme::ACCENT_BLUE_SOFT
                    } else {
                        theme::PANEL_BG
                    },
                    egui::Stroke::new(
                        1.,
                        if active {
                            theme::ACCENT_BLUE
                        } else {
                            theme::BORDER
                        },
                    ),
                );
                theme::paint_icon(
                    ui.painter(),
                    rect.center()
                        - egui::vec2(if empty { 46. } else { 0. }, if empty { 10. } else { 0. }),
                    Icon::ImagePlus,
                    22.,
                    theme::ACCENT_BLUE,
                );
                if empty {
                    ui.painter().text(
                        rect.center() + egui::vec2(10., -10.),
                        egui::Align2::CENTER_CENTER,
                        "暂无候选图",
                        egui::FontId::proportional(14.),
                        theme::TEXT_SECONDARY,
                    );
                    ui.painter().text(
                        rect.center() + egui::vec2(0., 13.),
                        egui::Align2::CENTER_CENTER,
                        if r.has_focus() {
                            "按 Ctrl+V 或 V 粘贴图片"
                        } else {
                            "点击此处后按 Ctrl+V 粘贴图片"
                        },
                        egui::FontId::proportional(12.),
                        if r.has_focus() {
                            theme::ACCENT_BLUE_DARK
                        } else {
                            theme::TEXT_MUTED
                        },
                    );
                }
                if r.clicked() {
                    r.request_focus();
                    add_picture = !empty;
                }
            }
        });
        let focused =
            ctx.memory(|m| m.has_focus(paste_id)) && ui.is_enabled() && templates.len() < 8;
        PASTE_FOCUSED.store(focused, Ordering::Release);
        let paste = focused
            && (epoch != self.paste_epoch
                || ui.input(|i| {
                    i.key_pressed(egui::Key::V)
                        || i.events.iter().any(|e| matches!(e, egui::Event::Paste(_)))
                }));
        self.paste_epoch = epoch;
        if (paste || button || add_picture) && templates.len() < 8 {
            self.paste(ctx, task, mode);
            if let Some(job) = &mut self.job {
                job.paste_focus = focused.then_some(paste_id);
            }
        }
        if let Some(i) = remove {
            let removed = templates.remove(i);
            self.thumbs
                .retain(|(png, _)| !Arc::ptr_eq(png, &removed.png));
            self.message.clear();
        }
        ui.add_space(4.);
        let timeout_ms = timeout.as_deref().copied().unwrap_or(0);
        ui.horizontal_wrapped(|ui| {
            theme::field_label(ui, 104., "相似阈值");
            let mut percent = *threshold as f64 / 10.0;
            if crate::gui::normal_numeric_cursor(
                ui.add_sized(
                    [86., 25.],
                    egui::DragValue::new(&mut percent)
                        .range(50.0..=100.0)
                        .speed(0.1)
                        .max_decimals(1)
                        .suffix(" %"),
                ),
            )
            .changed()
            {
                *threshold = (percent * 10.0).round() as u16;
            }
            ui.add_space(10.);
            if presence {
                ui.label("检测间隔")
                    .on_hover_text("等待期间检查画面的频率，整轮执行后的间隔在任务中设置");
                seconds(ui, poll_ms, 0.25..=60.0);
            } else if let Some(timeout) = timeout {
                ui.label("最多等待");
                seconds(ui, timeout, 0.0..=60.0);
                ui.add_space(10.);
                ui.label("重试间隔");
                seconds(ui, poll_ms, 0.05..=5.0);
                if *timeout == 0 {
                    theme::hint(ui, "单帧识别");
                }
            }
        });
        if let Some((click, continue_on_miss)) = click {
            click_options(ui, click, Some(continue_on_miss));
        }
        egui::CollapsingHeader::new(if region.is_some() {
            "限定搜索区域 · 已启用"
        } else {
            "限定搜索区域"
        })
        .id_salt(("workflow-region", self.generation))
        .default_open(region.is_some())
        .show(ui, |ui| {
            let mut limited = region.is_some();
            if ui
                .checkbox(&mut limited, "只在指定客户区范围搜索")
                .changed()
            {
                *region = limited.then_some(Region {
                    x: 0,
                    y: 0,
                    width: 300,
                    height: 200,
                });
            }
            if let Some(r) = region {
                ui.horizontal_wrapped(|ui| {
                    for (label, value) in [
                        ("X", &mut r.x),
                        ("Y", &mut r.y),
                        ("宽", &mut r.width),
                        ("高", &mut r.height),
                    ] {
                        ui.label(label);
                        crate::gui::normal_numeric_cursor(ui.add(
                            egui::DragValue::new(value).range(if matches!(label, "宽" | "高") {
                                1..=10000
                            } else {
                                0..=10000
                            }),
                        ));
                    }
                });
            }
        });
        if verify {
            let request = verify::Request {
                mode,
                pictures: templates.clone(),
                threshold: *threshold,
                region: *region,
                timeout_ms,
                poll_ms: *poll_ms,
            };
            let snapshot = binding.snapshot().context("请先绑定窗口");
            let preview = snapshot.and_then(|snapshot| {
                crate::window::begin_capture_preview().map(|preview| (snapshot, preview))
            });
            match preview {
                Ok((snapshot, preview)) => {
                    let binding = binding.clone();
                    self.job(ctx, task, false, move |cancel| {
                        let result = request.run_shared(
                            || {
                                ensure!(!cancel.load(Ordering::Acquire), "已取消");
                                preview.check()?;
                                ensure!(binding.is_current(&snapshot), "绑定已改变");
                                Ok(())
                            },
                            |check| platform::capture_shared(&binding, &snapshot, check),
                        );
                        // Restore even on errors/unwinding, via the UI message
                        // queue. Never wait for a hidden viewport to repaint.
                        drop(preview);
                        result.map(JobResult::Match)
                    });
                }
                Err(error) => self.message = format!("{error:#}"),
            }
        }
    }
}
