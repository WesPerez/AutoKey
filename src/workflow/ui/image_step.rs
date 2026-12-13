//! One image editor for presence conditions and image clicks.
use super::*;

impl Editor {
    pub(super) fn image_step(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &EguiContext,
        task: u64,
        action: &mut Action,
        binding: &Arc<WindowBinding>,
        can_verify: bool,
    ) {
        let (mode, templates, threshold, timeout, poll_ms, region) = match action {
            Action::ImageClick {
                templates,
                threshold,
                timeout_ms,
                poll_ms,
                region,
                click,
            } => {
                click_options(ui, click);
                ui.small("点击会切换到目标窗口并使用真实鼠标，多个相似位置会跳过本轮。");
                (
                    MatchMode::Unique,
                    templates,
                    threshold,
                    Some(timeout_ms),
                    poll_ms,
                    region,
                )
            }
            Action::WaitImage {
                templates,
                threshold,
                poll_ms,
                region,
            } => {
                ui.colored_label(
                    Color32::from_rgb(12, 109, 100),
                    "一直等待任一图片出现，命中后继续下一步。可随时停止。",
                );
                ui.label("只检查绑定窗口，不点击、不切换前台。请保持目标区域可见。");
                ui.add_space(3.0);
                (
                    MatchMode::Presence,
                    templates,
                    threshold,
                    None,
                    poll_ms,
                    region,
                )
            }
            _ => return,
        };
        let presence = mode == MatchMode::Presence;
        let response = ui.add_sized(
            [ui.available_width(), 54.0],
            egui::Button::new("点击此空白区域，然后 Ctrl+V 粘贴图片\n也可按 V 或点击下方粘贴按钮"),
        );
        if response.clicked() {
            response.request_focus();
        }
        let focused = response.has_focus() && ui.is_enabled();
        PASTE_FOCUSED.store(focused, Ordering::Release);
        let epoch = PASTE_REQUEST.load(Ordering::Acquire);
        let paste = focused
            && (epoch != self.paste_epoch
                || ui.input(|i| {
                    i.key_pressed(egui::Key::V)
                        || i.events.iter().any(|e| matches!(e, egui::Event::Paste(_)))
                }));
        self.paste_epoch = epoch;
        let mut verify = false;
        let button = ui
            .horizontal(|ui| {
                let paste = ui
                    .add_enabled(templates.len() < 8, egui::Button::new("粘贴图片"))
                    .clicked();
                ui.label(format!("候选图  {}/8", templates.len()));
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
        if paste || button {
            if templates.len() >= 8 {
                self.message = "最多 8 张候选图，请先移除一张。".into();
            } else {
                self.paste(ctx, task, mode);
            }
        }
        let mut remove = None;
        for (i, picture) in templates.iter().enumerate() {
            ui.horizontal(|ui| {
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
                if let Some((_, texture)) = self
                    .thumbs
                    .iter()
                    .find(|(png, _)| Arc::ptr_eq(png, &picture.png))
                {
                    let size = texture.size_vec2();
                    ui.image((
                        texture.id(),
                        size * (100.0 / size.x).min(48.0 / size.y).min(1.0),
                    ));
                    let [w, h] = texture.size();
                    ui.label(format!("候选图 {} · {w} × {h} px", i + 1));
                } else {
                    ui.colored_label(
                        Color32::DARK_RED,
                        format!("候选图 {} 无法读取，请重新粘贴", i + 1),
                    );
                }
                if ui.small_button("移除图片").clicked() {
                    remove = Some(i);
                }
            });
        }
        if let Some(i) = remove {
            let removed = templates.remove(i);
            self.thumbs
                .retain(|(png, _)| !Arc::ptr_eq(png, &removed.png));
            self.message.clear();
        }
        ui.horizontal_wrapped(|ui| {
            ui.label("相似阈值");
            let mut percent = *threshold as f64 / 10.0;
            if crate::gui::normal_numeric_cursor(
                ui.add(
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
            if presence {
                ui.label("检测间隔")
                    .on_hover_text("等待期间检查画面的频率，整轮执行后的间隔在任务中设置");
                seconds(ui, poll_ms, 0.25..=60.0);
            }
        });
        let timeout_ms = if let Some(timeout) = timeout {
            ui.horizontal_wrapped(|ui| {
                ui.label("最多等待");
                seconds(ui, timeout, 0.0..=60.0);
                if *timeout == 0 {
                    ui.weak("0 = 只识别一帧");
                }
                ui.label("重试间隔");
                seconds(ui, poll_ms, 0.05..=5.0);
            });
            *timeout
        } else {
            0
        };
        ui.collapsing("限定搜索区域", |ui| {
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
                        let result = request.run(
                            || {
                                ensure!(!cancel.load(Ordering::Acquire), "已取消");
                                preview.check()?;
                                ensure!(binding.is_current(&snapshot), "绑定已改变");
                                Ok(())
                            },
                            |check| platform::capture(&binding, &snapshot, check),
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
