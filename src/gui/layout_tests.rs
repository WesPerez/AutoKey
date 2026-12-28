use super::*;
use egui::{pos2, vec2, Rect};

const PROFILE: &str = "Test profile";

fn row_key(index: usize) -> u16 {
    u16::from(b'A') + index as u16
}

fn fixture() -> AutoKeyApp {
    let mut config = Config::default();
    for (index, key) in config.keys.iter_mut().enumerate() {
        key.vk_code = row_key(index);
        key.key_name = crate::hotkey::key_display_name(key.vk_code);
        key.base_delay = MAX_DELAY_MS;
        key.random_range = MAX_DELAY_MS;
        key.rapid_fire = index % 2 == 0;
    }

    let tasks = Arc::new(RwLock::new(Default::default()));
    let key_capture = WindowKeyCapture::default();
    let command_tx = std::sync::mpsc::channel().0;
    AutoKeyApp {
        tasks: tasks.clone(),
        page: Page::Automatic,
        navigation: crate::navigation::Panel::new(
            Default::default(),
            Default::default(),
            tasks,
            command_tx.clone(),
            key_capture.clone(),
        ),
        mushroom: crate::mushroom::Panel::new(Default::default(), Default::default()),
        workflow_editor: Default::default(),
        monitor_editor: Default::default(),
        control_editor: None,
        config: Arc::new(RwLock::new(config)),
        preferences: Arc::new(RwLock::new(AppPreferences {
            selected_config: PROFILE.to_owned(),
            ..AppPreferences::default()
        })),
        command_tx,
        is_running: Arc::new(AtomicBool::new(false)),
        key_running: Arc::new(RwLock::new(vec![false; KEY_SLOT_COUNT])),
        active_profile: Arc::new(RwLock::new(None)),
        workflow_running: Arc::new(AtomicBool::new(false)),
        workflow_status: Arc::new(RwLock::new("任务编排未运行".into())),
        workflow_profile: Arc::new(RwLock::new(None)),
        bound_window: Arc::new(WindowBinding::default()),
        status: Arc::new(RwLock::new("Ready".to_owned())),
        _activation_wake: ActivationWake {
            // The headless fixture has no native activation listener.
            stop: Arc::new(AtomicBool::new(true)),
            worker: None,
        },
        profile_name_edit: String::new(),
        show_window_selector: false,
        available_windows: Vec::new(),
        key_capture,
        combo_edit: None,
        close_save: None,
        close_confirmed: false,
        placement_checked: false,
        tray: None,
        last_icon_state: None,
        last_icon_attempt: None,
        profiles: ProfileHandle::for_layout_test(PROFILE),
        profile_revision: 0,
        taskbar: TaskbarDecoration::new(),
        autostart_hide_at: None,
        exit_requested: Arc::new(AtomicBool::new(false)),
        _tray_exit_watcher: TrayExitWatcher {
            stop: Arc::new(AtomicBool::new(false)),
            worker: None,
        },
    }
}

#[derive(Debug)]
struct PaintedText<'a> {
    contents: &'a str,
    rect: Rect,
    clip_rect: Rect,
    elided: bool,
}

fn collect_text<'a>(shape: &'a egui::Shape, clip_rect: Rect, texts: &mut Vec<PaintedText<'a>>) {
    match shape {
        egui::Shape::Vec(shapes) => {
            for shape in shapes {
                collect_text(shape, clip_rect, texts);
            }
        }
        egui::Shape::Text(text) => texts.push(PaintedText {
            contents: text.galley.text(),
            rect: shape.visual_bounding_rect(),
            clip_rect,
            elided: text.galley.elided,
        }),
        _ => {}
    }
}

fn assert_visible(text: &PaintedText<'_>, region: Rect, size: egui::Vec2) {
    let visible = region.intersect(text.clip_rect).expand(0.5);
    assert!(
        !text.elided && text.rect.is_positive() && visible.contains_rect(text.rect),
        "{size}: {:?} is not fully visible in {visible:?}",
        text
    );
}

struct Layout {
    ctx: egui::Context,
    app: AutoKeyApp,
    size: egui::Vec2,
    scale: f32,
    textures: BTreeMap<egui::TextureId, egui::ColorImage>,
    validate_accesskit: bool,
    accesskit_tree: Option<accesskit_consumer::Tree>,
}

impl Layout {
    fn new(size: egui::Vec2, scale: f32) -> Self {
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        install_ui_fonts(&ctx);
        setup_visuals(&ctx);
        Self {
            ctx,
            app: fixture(),
            size,
            scale,
            textures: BTreeMap::new(),
            validate_accesskit: false,
            accesskit_tree: None,
        }
    }

    fn frame(&mut self, events: Vec<egui::Event>) -> egui::FullOutput {
        let modifiers = events
            .iter()
            .find_map(|event| match event {
                egui::Event::Key { modifiers, .. } => Some(*modifiers),
                _ => None,
            })
            .unwrap_or_default();
        let mut input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), self.size)),
            modifiers,
            events,
            ..Default::default()
        };
        input
            .viewports
            .get_mut(&input.viewport_id)
            .unwrap()
            .native_pixels_per_point = Some(self.scale);
        let output = self.ctx.run(input, |ctx| {
            self.app.sync_background_profile(ctx);
            self.app.render_header(ctx);
            self.app.render_status_bar(ctx);
            self.app.render_settings(ctx);
            if self.app.page == Page::Navigation {
                self.app.render_navigation(ctx);
            } else if self.app.page == Page::Workflow {
                self.app.workflow_editor.show(
                    ctx,
                    &mut self.app.tasks.write(),
                    &self.app.bound_window,
                    self.app.workflow_running.load(Ordering::Acquire),
                    PROFILE,
                    &self.app.command_tx,
                    &self.app.key_capture,
                );
            } else {
                self.app.render_key_table(ctx);
            }
            self.app.render_control_settings(ctx);
        });
        if self.validate_accesskit {
            let update = output.platform_output.accesskit_update.clone().unwrap();
            if let Some(tree) = &mut self.accesskit_tree {
                tree.update(update);
            } else {
                self.accesskit_tree = Some(accesskit_consumer::Tree::new(update, true));
            }
        }
        for (id, delta) in &output.textures_delta.set {
            let image = match &delta.image {
                egui::ImageData::Color(image) => (**image).clone(),
                egui::ImageData::Font(image) => egui::ColorImage {
                    size: image.size,
                    pixels: image.srgba_pixels(None).collect(),
                },
            };
            if let Some([x, y]) = delta.pos {
                let target = self.textures.get_mut(id).unwrap();
                for row in 0..image.size[1] {
                    let start = (y + row) * target.size[0] + x;
                    target.pixels[start..start + image.size[0]].copy_from_slice(
                        &image.pixels[row * image.size[0]..(row + 1) * image.size[0]],
                    );
                }
            } else {
                self.textures.insert(*id, image);
            }
        }
        output
    }

    fn stable_frame(&mut self) -> egui::FullOutput {
        // egui needs an initial pass to estimate its grid and popup sizes.
        self.frame(Vec::new());
        self.frame(Vec::new());
        self.frame(Vec::new())
    }

    fn click(&mut self, pos: egui::Pos2) -> egui::FullOutput {
        // These events only reach the test's in-memory egui context.
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        self.frame(vec![egui::Event::PointerMoved(pos)]);
        self.frame(vec![button(true)]);
        self.frame(vec![button(false)]);
        self.stable_frame()
    }
}

fn painted_text(output: &egui::FullOutput) -> Vec<PaintedText<'_>> {
    let mut texts = Vec::new();
    for clipped in &output.shapes {
        collect_text(&clipped.shape, clipped.clip_rect, &mut texts);
    }
    texts
}

fn check_layout(size: egui::Vec2, scale: f32) -> bool {
    let output = Layout::new(size, scale).stable_frame();
    let texts = painted_text(&output);
    let find = |contents: &str| {
        let mut matches = texts.iter().filter(|text| text.contents == contents);
        let first = matches
            .next()
            .unwrap_or_else(|| panic!("{size}: missing text {contents:?}"));
        assert!(matches.next().is_none(), "{size}: duplicate {contents:?}");
        first
    };
    let screen = Rect::from_min_size(pos2(0.0, 0.0), size);
    let status = find("Ready");
    let content = Rect::from_min_max(screen.min, pos2(screen.right(), status.rect.top()));
    let header = find("#").rect;
    let find_row_number = |index: usize| {
        let contents = index.to_string();
        let mut matches = texts
            .iter()
            .filter(|text| text.contents == contents && text.rect.top() > header.bottom());
        let first = matches
            .next()
            .unwrap_or_else(|| panic!("{size}: missing row {index}"));
        assert!(matches.next().is_none(), "{size}: duplicate row {index}");
        first
    };
    let first = find_row_number(1).rect;
    let indicators = texts
        .iter()
        .filter(|text| text.contents == "○")
        .collect::<Vec<_>>();
    assert_eq!(indicators.len(), KEY_SLOT_COUNT, "{size}");

    let max_delay = MAX_DELAY_MS.to_string();
    let delays = texts
        .iter()
        .filter(|text| text.contents == max_delay)
        .collect::<Vec<_>>();
    assert_eq!(delays.len(), KEY_SLOT_COUNT * 2, "{size}");

    let nodes = &output
        .platform_output
        .accesskit_update
        .as_ref()
        .unwrap()
        .nodes;
    let mut boxes = nodes
        .iter()
        .map(|(_, node)| node)
        .filter(|node| node.role() == egui::accesskit::Role::CheckBox)
        .filter_map(|node| {
            let bounds = node.bounds()?;
            Some((
                Rect::from_min_max(
                    pos2(bounds.x0 as f32, bounds.y0 as f32),
                    pos2(bounds.x1 as f32, bounds.y1 as f32),
                ),
                node.toggled() == Some(egui::accesskit::Toggled::True),
            ))
        })
        .filter(|(rect, _)| {
            rect.center().y >= first.top() && rect.center().x < find("图片监控").rect.left()
        })
        .collect::<Vec<_>>();
    assert_eq!(boxes.len(), KEY_SLOT_COUNT * 3, "{size}");
    boxes.sort_by(|a, b| a.0.left().total_cmp(&b.0.left()));

    let mut row_bounds = Rect::NOTHING;
    let mut previous_bottom = f32::NEG_INFINITY;
    for index in 0..KEY_SLOT_COUNT {
        let number = find_row_number(index + 1);
        let key = find(&crate::hotkey::key_display_name(row_key(index)));
        assert!(
            (number.rect.center().x - first.center().x).abs() <= 8.0,
            "{size}: row {} is in a different column",
            index + 1
        );
        let in_row = |rect: Rect| {
            content.contains(rect.center()) && (rect.center().y - key.rect.center().y).abs() < 2.0
        };
        let mut row_delays = delays
            .iter()
            .copied()
            .filter(|value| in_row(value.rect))
            .collect::<Vec<_>>();
        assert_eq!(row_delays.len(), 2, "{size}: row {}", index + 1);
        row_delays.sort_by(|a, b| a.rect.left().total_cmp(&b.rect.left()));

        let [indicator] = indicators
            .iter()
            .copied()
            .filter(|text| in_row(text.rect))
            .collect::<Vec<_>>()[..]
        else {
            panic!("{size}: row {} state indicator", index + 1);
        };
        let mut previous_right = 0.0;
        let mut row = Rect::NOTHING;
        for text in [number, key, row_delays[0], row_delays[1]] {
            assert_visible(text, content, size);
            assert!(text.rect.left() > previous_right, "{size}: {text:?}");
            previous_right = text.rect.right();
            row = row.union(text.rect);
        }
        let mut row_boxes = boxes.iter().filter(|(rect, _)| in_row(*rect));
        for expected in [false, index % 2 == 0, index < 4] {
            let (rect, checked) = row_boxes.next().expect("missing row checkbox");
            assert_eq!(*checked, expected, "{size}: row {} checkbox", index + 1);
            assert!(
                content.contains_rect(*rect) && rect.left() > previous_right,
                "{size}: row {} checkbox {rect:?}",
                index + 1
            );
            previous_right = rect.right();
            row = row.union(*rect);
        }
        assert!(row_boxes.next().is_none(), "{size}: row {}", index + 1);
        assert_visible(indicator, content, size);
        assert!(
            indicator.rect.left() > previous_right,
            "{size}: {indicator:?}"
        );
        row = row.union(indicator.rect);
        assert!(
            row.top() > previous_bottom,
            "{size}: overlap in row {}",
            index + 1
        );
        previous_bottom = row.bottom();
        row_bounds = row_bounds.union(row);
    }

    assert!(
        row_bounds.left() < size.x * 0.08
            && row_bounds.right() > (find("图片监控").rect.left() - 20.0) * 0.9
            && row_bounds.right() < find("图片监控").rect.left(),
        "{size}: table should fill the width, got {row_bounds:?}"
    );
    let selector = find(PROFILE);
    let hint = texts
        .iter()
        .find(|text| text.contents.contains("Ctrl+Z") && text.contents.contains("Alt"));
    assert_eq!(hint.is_some(), size.x >= 1040. || size.y >= 590.);
    let hint = hint.unwrap_or(selector);
    let settings = Rect::from_min_max(screen.min, pos2(screen.right(), row_bounds.top()));
    let run_title = find("运行设置");
    let target_title = find("发送目标");
    let profile_title = find("配置档");
    let action = find("启动");
    let control_settings = find("设置");
    assert!(control_settings.rect.right() < action.rect.left());
    assert_visible(control_settings, settings, size);
    let repeat_hotkey = find("Ctrl+Shift+Z");
    assert!(
        run_title.rect.right() < target_title.rect.left()
            && target_title.rect.right() < profile_title.rect.left(),
        "{size}: settings groups should be side by side above the table"
    );
    for text in [
        selector,
        hint,
        run_title,
        target_title,
        profile_title,
        action,
        repeat_hotkey,
    ] {
        assert_visible(text, settings, size);
    }
    assert!(
        !action.rect.intersects(hint.rect) && !action.rect.intersects(selector.rect),
        "{size}: start button overlaps the profile controls"
    );

    let full_settings = texts.iter().any(|text| text.contents == "独立循环模式");
    if full_settings {
        for label in [
            "独立循环模式",
            "最大循环次数",
            "全局随机延迟",
            "连发间隔",
            "时序变化级别",
            "选择窗口…",
            "保存",
            "加载",
            "删除",
        ] {
            assert_visible(find(label), settings, size);
        }
    }
    println!(
        "{size}, scale {scale}: single column, rows {row_bounds:?}, full settings {full_settings}, selector {:?}, shortcut {:?}",
        selector.rect, hint.rect
    );
    full_settings
}

#[test]
fn all_slots_and_profile_controls_fit_without_scrolling() {
    let defaults = AppPreferences::default();
    assert!(!check_layout(
        vec2(defaults.window_width, defaults.window_height),
        1.0
    ));
    for size in [vec2(880., 840.), vec2(1260., 900.)] {
        let mut layout = Layout::new(size, 1.);
        let out = layout.stable_frame();
        save_layout_png(&layout, out, &format!("automatic-{}.png", size.x));
        assert!(check_layout(size, 1.));
    }
    let tall_height = 1000.0;
    assert!(check_layout(vec2(1440.0, tall_height), 1.0));
    let mut compact_height = MIN_WINDOW_HEIGHT;
    let mut regular_height = tall_height;
    assert!(!check_layout(vec2(1180.0, compact_height), 1.0));
    for height in [589.0, 590.0] {
        assert!(!check_layout(vec2(1180.0, height), 1.0));
    }
    assert!(check_layout(vec2(1180.0, regular_height), 1.0));
    while regular_height - compact_height > 1.0 {
        let height = ((compact_height + regular_height) / 2.0).floor();
        if check_layout(vec2(1180.0, height), 1.0) {
            regular_height = height;
        } else {
            compact_height = height;
        }
    }
}

#[test]
fn custom_shortcuts_keep_settings_and_run_on_one_line() {
    use crate::workflow::shortcut::Shortcut;
    for size in [
        vec2(880., 470.),
        vec2(1120., 470.),
        vec2(880., 590.),
        vec2(880., 840.),
    ] {
        let mut layout = Layout::new(size, 1.25);
        {
            let mut prefs = layout.app.preferences.write();
            prefs.automatic_shortcut = Some(Shortcut {
                modifiers: 7,
                key: 0x22,
            });
            prefs.profile_shortcut = Some(Shortcut {
                modifiers: 7,
                key: 0x08,
            });
            prefs.repeat_shortcut = Some(Shortcut {
                modifiers: 7,
                key: 0x2d,
            });
            prefs.selected_config = "带有很长名称的配置".repeat(5);
        }
        let out = layout.stable_frame();
        let texts = painted_text(&out);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, size);
        let find = |s: &str| {
            texts
                .iter()
                .find(|t| t.contents == s)
                .unwrap_or_else(|| panic!("{size}: missing {s}"))
        };
        if size.y >= 590. || size.x >= 1120. {
            for (name, icon) in [
                ("自动按键", Icon::Keyboard),
                ("设置", Icon::Settings),
                ("启动", Icon::Play),
            ] {
                let label = find(name).rect;
                let glyph = find(&char::from(icon).to_string()).rect;
                let gap = label.left() - glyph.right();
                assert!(
                    (3.0..=11.).contains(&gap),
                    "{size} {name}: {glyph:?} {label:?}"
                );
                assert!(
                    (label.center().y - glyph.center().y).abs() < 3.,
                    "{size} {name}: {glyph:?} {label:?}"
                );
            }
        }
        for name in ["启动", "设置", "全选", "反选", "图片监控", "状态", "20"] {
            assert_visible(find(name), screen, size);
        }
        assert!((find("设置").rect.center().y - find("启动").rect.center().y).abs() < 2.);
        for hint in texts.iter().filter(|t| t.contents.contains("启停")) {
            assert!(hint.rect.height() < 20., "{size}: {hint:?}");
            if size.y < 590. {
                assert!(
                    hint.rect.right() < find("设置").rect.left(),
                    "{size}: {hint:?}"
                );
            }
        }
    }
}

#[test]
fn minimum_window_fits_at_typical_windows_dpi_scales() {
    for scale in [1.0, 1.25, 1.5, 2.0] {
        assert!(!check_layout(
            vec2(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT),
            scale
        ));
        assert!(!check_layout(vec2(1180.0, MIN_WINDOW_HEIGHT), scale));
    }
}

fn workflow_click(layout: &mut Layout, label: &str) {
    let output = layout.stable_frame();
    let text = painted_text(&output)
        .into_iter()
        .find(|t| t.contents == label)
        .unwrap_or_else(|| {
            panic!(
                "missing {label}; visible={:?}",
                painted_text(&output)
                    .iter()
                    .map(|t| t.contents)
                    .collect::<Vec<_>>()
            )
        });
    assert_visible(
        &text,
        Rect::from_min_size(pos2(0.0, 0.0), layout.size),
        layout.size,
    );
    layout.click(text.rect.center());
}
fn enter_order(layout: &mut Layout, from: usize, value: &str, key: egui::Key) {
    workflow_click(layout, &format!("#{from}"));
    layout.frame(vec![egui::Event::Text(value.into())]);
    let event = |pressed| egui::Event::Key {
        key,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers: Default::default(),
    };
    layout.frame(vec![event(true)]);
    layout.frame(vec![event(false)]);
    layout.stable_frame();
}

fn add_keyboard_step(layout: &mut Layout, value: &str) {
    workflow_click(layout, "＋ 添加步骤");
    workflow_click(layout, "键盘事件\n录制实际按键，按顺序发送");
    for (index, key) in value.to_ascii_uppercase().bytes().enumerate() {
        layout.app.workflow_editor.inject_key(index, u16::from(key));
        layout.stable_frame();
    }
    workflow_click(layout, "确认步骤");
}
#[test]
fn workflow_dialogs_commit_in_order_and_cancel_without_leaving_empty_steps() {
    let mut layout = Layout::new(vec2(1000.0, 760.0), 1.25);
    let (tx, rx) = std::sync::mpsc::channel();
    layout.app.command_tx = tx;
    layout.app.page = Page::Workflow;
    workflow_click(&mut layout, "＋ 新建任务");
    assert!(
        layout.app.tasks.read().tasks.is_empty(),
        "new task remains a draft"
    );
    add_keyboard_step(&mut layout, "ABCDEFG");
    workflow_click(&mut layout, "＋ 添加步骤");
    workflow_click(&mut layout, "识图点击\n粘贴图片，匹配后点击中心");
    workflow_click(&mut layout, "取消");
    add_keyboard_step(&mut layout, "second");
    enter_order(&mut layout, 2, "1", egui::Key::Enter);
    for pressed in [true, false] {
        layout.frame(vec![egui::Event::Key {
            key: egui::Key::ArrowDown,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::CTRL,
        }]);
    }
    workflow_click(&mut layout, "保存任务");
    {
        let config = layout.app.tasks.read();
        let task = &config.tasks[0];
        assert_eq!(task.repeat_count, 1);
        assert_eq!(task.steps.len(), 2);
        assert!(
            matches!(&task.steps[0].action,crate::workflow::Action::KeySequence{keys,..} if keys==&[83,69,67,79,78,68])
        );
        assert!(
            matches!(&task.steps[1].action,crate::workflow::Action::KeySequence{keys,..} if keys==&[65,66,67,68,69,70,71])
        );
    }
    workflow_click(&mut layout, "运行任务");
    assert_eq!(
        rx.try_recv().unwrap(),
        AppCommand::StartTask(layout.app.tasks.read().tasks[0].id)
    );
    assert!(rx.try_recv().is_err());
    workflow_click(&mut layout, "查看步骤");
    workflow_click(&mut layout, "删除步骤");
    workflow_click(&mut layout, "取消");
    assert_eq!(
        layout.app.tasks.read().tasks[0].steps.len(),
        2,
        "cancel task is transactional"
    );
}

#[test]
fn task_repeat_count_can_change_from_two_to_one_and_survive_reopening() {
    use crate::workflow::{Action, KeyMode, Step, Task, TaskBook};
    let mut layout = Layout::new(vec2(1000.0, 760.0), 1.25);
    layout.app.page = Page::Workflow;
    layout.app.tasks.write().tasks.push(Task {
        repeat_count: 2,
        steps: vec![Step::new(Action::KeySequence {
            keys: vec![65],
            interval_ms: 10,
            mode: KeyMode::Tap,
            hold_ms: 1000,
        })],
        ..Default::default()
    });
    workflow_click(&mut layout, "查看步骤");
    let output = layout.stable_frame();
    let field = painted_text(&output)
        .into_iter()
        .find(|t| t.contents == "2 次")
        .expect("editable repeat count")
        .rect
        .center();
    layout.click(field);
    layout.frame(vec![egui::Event::Text("1".into())]);
    for pressed in [true, false] {
        layout.frame(vec![egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: Default::default(),
        }]);
    }
    let output = layout.stable_frame();
    assert!(painted_text(&output).iter().any(|t| t.contents == "1 次"));
    workflow_click(&mut layout, "保存任务");
    assert_eq!(layout.app.tasks.read().tasks[0].repeat_count, 1);
    let saved = serde_json::to_vec(&*layout.app.tasks.read()).unwrap();
    let restored: TaskBook = serde_json::from_slice(&saved).unwrap();
    *layout.app.tasks.write() = restored;
    workflow_click(&mut layout, "查看步骤");
    workflow_click(&mut layout, "保存任务");
    assert_eq!(layout.app.tasks.read().tasks[0].repeat_count, 1);
}

#[test]
fn workflow_image_dialog_pastes_original_pixels_only_after_confirmation() {
    let mut layout = Layout::new(vec2(1000.0, 900.0), 1.0);
    layout.app.page = Page::Workflow;
    workflow_click(&mut layout, "＋ 新建任务");
    add_keyboard_step(&mut layout, "ABCDEFG");
    workflow_click(&mut layout, "＋ 添加步骤");
    workflow_click(&mut layout, "识图点击\n粘贴图片，匹配后点击中心");
    let pixels = image::RgbaImage::from_fn(11, 7, |x, y| {
        image::Rgba([(x * 17) as u8, (y * 31) as u8, 0, 255])
    });
    let picture = crate::workflow::Picture::from_image("fixture".into(), &pixels).unwrap();
    layout.app.workflow_editor.inject_paste(picture.clone());
    workflow_click(&mut layout, "暂无候选图");
    layout.frame(vec![egui::Event::Key {
        key: egui::Key::V,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers {
            ctrl: true,
            command: true,
            ..Default::default()
        },
    }]);
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        let output = layout.stable_frame();
        if painted_text(&output)
            .iter()
            .any(|t| t.contents == "图片已粘贴，确认步骤后保存。")
        {
            break;
        }
        std::thread::yield_now();
    }
    workflow_click(&mut layout, "确认步骤");
    workflow_click(&mut layout, "保存任务");
    let config = layout.app.tasks.read();
    let steps = &config.tasks[0].steps;
    assert_eq!(steps.len(), 2);
    let crate::workflow::Action::ImageClick { templates, .. } = &steps[1].action else {
        panic!()
    };
    assert_eq!(templates, &[picture]);
    assert_eq!(templates[0].decode().unwrap(), pixels);
}

#[test]
fn workflow_full_gallery_previews_removes_and_preserves_the_draft() {
    use crate::workflow::{Action, Picture};
    let mut layout = Layout::new(vec2(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT), 1.5);
    layout.app.page = Page::Workflow;
    workflow_click(&mut layout, "＋ 识图循环");
    workflow_click(&mut layout, "暂无候选图");
    let mut expected = vec![];
    for n in 1..=8 {
        let data = image::RgbaImage::from_fn(75, 36, |x, y| {
            image::Rgba([(x * 3) as u8, (y * 7) as u8, n * 26, 255])
        });
        let picture = Picture::for_monitor(format!("图{n}"), &data).unwrap();
        expected.push(picture.clone());
        layout.app.workflow_editor.inject_paste(picture);
        // A slow clipboard read can span several disabled frames.
        layout.app.workflow_editor.defer_job_poll = true;
        layout.frame(vec![egui::Event::Paste(String::new())]);
        layout.stable_frame();
        layout.app.workflow_editor.defer_job_poll = false;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let output = layout.stable_frame();
            if painted_text(&output)
                .iter()
                .any(|t| t.contents == format!("候选图  {n}/8"))
            {
                break;
            }
            assert!(Instant::now() < deadline, "paste {n} failed");
            std::thread::yield_now();
        }
    }
    let output = layout.stable_frame();
    let texts = painted_text(&output);
    let nodes = &output
        .platform_output
        .accesskit_update
        .as_ref()
        .unwrap()
        .nodes;
    for name in ["移除候选图 8", "预览候选图 8"] {
        assert!(
            nodes.iter().any(|(_, node)| node.name() == Some(name)
                && node.role() == egui::accesskit::Role::Button),
            "{name}"
        );
    }
    let removes: Vec<_> = texts
        .iter()
        .filter(|t| t.contents == char::from(Icon::X).to_string())
        .collect();
    assert_eq!(removes.len(), 8);
    for t in &removes {
        assert_visible(
            t,
            Rect::from_min_size(egui::Pos2::ZERO, layout.size),
            layout.size,
        );
        assert!((t.rect.top() - removes[0].rect.top()).abs() < 1.);
    }
    let pos = removes[7].rect.center();
    save_layout_png(&layout, output, "workflow-gallery-full.png");
    layout.click(pos + egui::vec2(-22., 25.));
    let preview = layout.stable_frame();
    assert!(painted_text(&preview)
        .iter()
        .any(|t| t.contents == "候选图 8"));
    save_layout_png(&layout, preview, "workflow-gallery-preview.png");
    workflow_click(&mut layout, "返回编辑");
    layout.stable_frame();
    layout.click(pos);
    assert!(painted_text(&layout.stable_frame())
        .iter()
        .any(|t| t.contents == "候选图  7/8"));
    workflow_click(&mut layout, "确认步骤");
    assert!(layout.app.tasks.read().tasks.is_empty());
    workflow_click(&mut layout, "保存任务");
    expected.pop();
    assert!(
        matches!(&layout.app.tasks.read().tasks[0].steps[0].action, Action::WaitImage{templates,..} if *templates==expected)
    );
}

#[test]
fn workflow_delete_uses_the_clicked_row_and_saves_remaining_steps() {
    use crate::workflow::{Action, KeyMode, Step, Task};
    let mut layout = Layout::new(vec2(950., 620.), 1.25);
    layout.app.page = Page::Workflow;
    layout.app.tasks.write().tasks.push(Task {
        steps: (65..=68)
            .map(|key| {
                Step::new(Action::KeySequence {
                    keys: vec![key],
                    interval_ms: 10,
                    mode: KeyMode::Tap,
                    hold_ms: 1000,
                })
            })
            .collect(),
        ..Default::default()
    });
    workflow_click(&mut layout, "查看步骤");
    let frame = layout.stable_frame();
    let second = painted_text(&frame)
        .into_iter()
        .find(|t| t.contents == "#2")
        .unwrap()
        .rect
        .center();
    let frame = layout.click(pos2(layout.size.x / 2., second.y));
    assert!(painted_text(&frame)
        .iter()
        .any(|t| t.contents == "已选第 2 步"));
    workflow_click(&mut layout, "删除步骤");
    let frame = layout.stable_frame();
    assert!(painted_text(&frame)
        .iter()
        .any(|t| t.contents == "已选第 2 步"));
    workflow_click(&mut layout, "#3");
    let frame = layout.stable_frame();
    assert!(painted_text(&frame)
        .iter()
        .any(|t| t.contents == "已选第 3 步"));
    workflow_click(&mut layout, "删除步骤");
    workflow_click(&mut layout, "保存任务");
    {
        let tasks = layout.app.tasks.read();
        let steps = &tasks.tasks[0].steps;
        assert_eq!(steps.len(), 2);
        for (step, key) in steps.iter().zip([65, 67]) {
            assert!(matches!(&step.action, Action::KeySequence {keys, ..} if keys == &[key]));
        }
    }
    workflow_click(&mut layout, "查看步骤");
    let frame = layout.stable_frame();
    let delete = painted_text(&frame)
        .into_iter()
        .filter(|t| t.contents == "删除")
        .nth(1)
        .unwrap();
    layout.click(delete.rect.center());
    workflow_click(&mut layout, "保存任务");
    let tasks = layout.app.tasks.read();
    let steps = &tasks.tasks[0].steps;
    assert_eq!(steps.len(), 1);
    assert!(matches!(&steps[0].action, Action::KeySequence {keys, ..} if keys == &[65]));
}

#[test]
fn workflow_long_names_and_many_steps_leave_actions_visible() {
    use crate::workflow::{Action, KeyMode, Step, Task};
    let mut layout = Layout::new(vec2(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT), 1.25);
    layout.app.page = Page::Workflow;
    layout.app.tasks.write().tasks.push(Task {
        name: "长任务名".repeat(16),
        steps: vec![
            Step::new(Action::KeySequence {
                keys: vec![65; 30],
                interval_ms: 10,
                mode: KeyMode::Tap,
                hold_ms: 1000
            });
            100
        ],
        ..Default::default()
    });
    let out = layout.stable_frame();
    save_layout_png(&layout, out, "workflow-long-name.png");
    workflow_click(&mut layout, "查看步骤");
    let out = layout.stable_frame();
    for name in ["编辑", "保存任务", "取消", "删除步骤", "＋ 添加步骤"] {
        let label = painted_text(&out)
            .into_iter()
            .find(|t| t.contents == name)
            .unwrap();
        assert_visible(
            &label,
            Rect::from_min_size(egui::Pos2::ZERO, layout.size),
            layout.size,
        );
    }
    save_layout_png(&layout, out, "workflow-many-steps.png");
    enter_order(&mut layout, 1, "100", egui::Key::Enter);
    for _ in 0..16 {
        layout.frame(vec![]);
    }
    let final_frame = layout.stable_frame();
    for label in ["#100", "已选第 100 步", "保存任务"] {
        let t = painted_text(&final_frame)
            .into_iter()
            .find(|t| t.contents == label)
            .unwrap();
        assert_visible(
            &t,
            Rect::from_min_size(egui::Pos2::ZERO, layout.size),
            layout.size,
        );
    }
    workflow_click(&mut layout, "取消");
    workflow_click(&mut layout, &char::from(Icon::Ellipsis).to_string());
    workflow_click(&mut layout, "删除任务");
    workflow_click(&mut layout, "取消");
    assert_eq!(layout.app.tasks.read().tasks.len(), 1);
}

#[test]
fn workflow_wait_image_editor_shortcut_and_regular_step_fit() {
    use crate::workflow::{Action, Picture};
    for (size, scale) in [
        (vec2(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT), 1.0),
        (vec2(1000.0, 760.0), 1.0),
        (vec2(1000.0, 760.0), 1.5),
    ] {
        let mut layout = Layout::new(size, scale);
        let (tx, rx) = std::sync::mpsc::channel();
        layout.app.command_tx = tx;
        layout.app.page = Page::Workflow;
        workflow_click(&mut layout, "＋ 识图循环");
        workflow_click(&mut layout, "取消");
        assert!(!layout.app.workflow_editor.busy());
        workflow_click(&mut layout, "＋ 识图循环");
        let pixels = image::RgbaImage::from_fn(72, 32, |x, y| {
            if (6..66).contains(&x) && (6..26).contains(&y) {
                image::Rgba([23, 135, 132, 255])
            } else {
                image::Rgba([200, 232, 226, 255])
            }
        });
        let picture = Picture::for_monitor("目标".into(), &pixels).unwrap();
        layout.app.workflow_editor.inject_paste(picture.clone());
        workflow_click(&mut layout, "粘贴图片");
        let until = Instant::now() + Duration::from_secs(2);
        loop {
            let output = layout.stable_frame();
            if painted_text(&output)
                .iter()
                .any(|t| t.contents.contains("图片已粘贴"))
            {
                break;
            }
            assert!(Instant::now() < until);
            std::thread::yield_now();
        }
        let output = layout.stable_frame();
        for label in ["检测间隔", "相似阈值", "确认步骤", "验证匹配（不点击）"]
        {
            let texts = painted_text(&output);
            let t = texts.iter().find(|t| t.contents == label).unwrap();
            assert_visible(t, Rect::from_min_size(pos2(0.0, 0.0), size), size);
        }
        assert!(!painted_text(&output)
            .iter()
            .any(|t| matches!(t.contents, "最多等待" | "移动后等待")));
        if scale == 1.0 {
            save_layout_png(&layout, output, &format!("wait-{}.png", size.x));
        }
        workflow_click(&mut layout, "确认步骤");
        assert!(layout.app.tasks.read().tasks.is_empty());
        workflow_click(&mut layout, "随绑定开启");
        add_keyboard_step(&mut layout, "AB");
        let output = layout.stable_frame();
        if scale == 1.0 {
            save_layout_png(&layout, output, &format!("wait-steps-{}.png", size.x));
        }
        workflow_click(&mut layout, "保存任务");
        let saved = layout.app.tasks.read().tasks[0].clone();
        assert_eq!(
            (saved.repeat_count, saved.interval_ms, saved.steps.len()),
            (0, 10_000, 2)
        );
        assert!(saved.auto_start());
        assert_eq!(saved.steps[0].delay_ms, 0);
        assert!(
            matches!(&saved.steps[0].action,Action::WaitImage{templates,threshold:900,poll_ms:250,region:None} if templates==&[picture])
        );
        workflow_click(&mut layout, "开始循环");
        assert_eq!(rx.try_recv().unwrap(), AppCommand::StartTask(saved.id));
        workflow_click(&mut layout, "查看步骤");
        workflow_click(&mut layout, "＋ 添加步骤");
        let output = layout.stable_frame();
        if scale == 1.0 {
            save_layout_png(&layout, output, &format!("wait-types-{}.png", size.x));
        }
        workflow_click(&mut layout, "等待图片\n任一图片出现就继续，不点击");
        workflow_click(&mut layout, "取消");
        workflow_click(&mut layout, "保存任务");
        assert_eq!(layout.app.tasks.read().tasks[0], saved);
    }
}

#[test]
fn recorded_key_order_is_stable_across_rows_and_keeps_repeated_keys() {
    use crate::workflow::{Action, KeyMode, Step, Task};
    let mut layout = Layout::new(vec2(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT), 1.25);
    layout.validate_accesskit = true;
    layout.app.page = Page::Workflow;
    layout.app.tasks.write().tasks.push(Task {
        name: "顺序测试".into(),
        steps: vec![Step::new(Action::KeySequence {
            keys: vec![65, 66, 65, 67, 68, 69, 70],
            interval_ms: 20,
            mode: KeyMode::Tap,
            hold_ms: 1000,
        })],
        ..Default::default()
    });
    workflow_click(&mut layout, "查看步骤");
    workflow_click(&mut layout, "编辑");
    enter_order(&mut layout, 3, "7", egui::Key::Escape);
    enter_order(&mut layout, 2, "abc", egui::Key::Enter);
    enter_order(&mut layout, 2, "7x", egui::Key::Enter);
    workflow_click(&mut layout, "#5");
    layout.frame(vec![egui::Event::Text("0".into())]);
    workflow_click(&mut layout, "按键顺序");
    workflow_click(&mut layout, "确认步骤");
    workflow_click(&mut layout, "保存任务");
    let book = layout.app.tasks.read();
    assert!(
        matches!(&book.tasks[0].steps[0].action, Action::KeySequence { keys, interval_ms:20, .. }
        if keys == &[69,65,65,67,68,70,66])
    );
}

#[test]
fn long_key_sequence_accepts_three_digits_and_reveals_destination() {
    use crate::workflow::{Action, KeyMode, Step, Task};
    let mut layout = Layout::new(vec2(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT), 1.);
    layout.app.page = Page::Workflow;
    let mut keys = vec![65; 256];
    keys[0] = 66;
    layout.app.tasks.write().tasks.push(Task {
        name: "长序列测试".into(),
        steps: vec![Step::new(Action::KeySequence {
            keys,
            interval_ms: 10,
            mode: KeyMode::Tap,
            hold_ms: 1000,
        })],
        ..Default::default()
    });
    workflow_click(&mut layout, "查看步骤");
    workflow_click(&mut layout, "编辑");
    enter_order(&mut layout, 1, "256", egui::Key::Enter);
    for _ in 0..16 {
        layout.frame(vec![]);
    }
    let out = layout.stable_frame();
    save_layout_png(&layout, out, "keyboard-256.png");
    let out = layout.stable_frame();
    let text = painted_text(&out);
    for label in ["#256", "B键", "＋ 添加按键", "按键间隔", "确认步骤"] {
        let t = text
            .iter()
            .find(|t| t.contents == label)
            .unwrap_or_else(|| panic!("missing {label}"));
        assert_visible(
            t,
            Rect::from_min_size(egui::Pos2::ZERO, layout.size),
            layout.size,
        );
    }
    workflow_click(&mut layout, "确认步骤");
    workflow_click(&mut layout, "保存任务");
    let book = layout.app.tasks.read();
    assert!(
        matches!(&book.tasks[0].steps[0].action, Action::KeySequence { keys, .. } if keys.len()==256 && keys[255]==66)
    );
}

#[test]
fn workflow_key_duration_and_release_modes_survive_the_dialog() {
    use crate::workflow::{Action, KeyMode};
    let mut layout = Layout::new(vec2(1000.0, 760.0), 1.0);
    layout.app.page = Page::Workflow;
    workflow_click(&mut layout, "＋ 新建任务");
    for mode in [KeyMode::Tap, KeyMode::Hold, KeyMode::Down, KeyMode::Up] {
        workflow_click(&mut layout, "＋ 添加步骤");
        workflow_click(&mut layout, "键盘事件\n录制实际按键，按顺序发送");
        layout.app.workflow_editor.inject_key(0, 0x11);
        let output = layout.stable_frame();
        assert!(painted_text(&output)
            .iter()
            .all(|t| t.contents != "按住时间"));
        workflow_click(
            &mut layout,
            match mode {
                KeyMode::Tap => "按一下",
                KeyMode::Hold => "按住后松开",
                KeyMode::Down => "按下不松开",
                KeyMode::Up => "松开",
            },
        );
        let output = layout.stable_frame();
        assert_eq!(
            painted_text(&output)
                .iter()
                .any(|t| t.contents == "按住时间"),
            mode == KeyMode::Hold
        );
        if mode == KeyMode::Hold {
            let label = painted_text(&output)
                .into_iter()
                .find(|t| t.contents == "按住时间")
                .unwrap()
                .rect;
            let field = painted_text(&output)
                .into_iter()
                .find(|t| {
                    t.contents == "1.0 秒" && (t.rect.center().y - label.center().y).abs() < 3.0
                })
                .expect("default one-second hold control")
                .rect
                .center();
            layout.click(field);
            layout.frame(vec![egui::Event::Text("2.5".into())]);
            layout.frame(vec![egui::Event::Key {
                key: egui::Key::Enter,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]);
        }
        workflow_click(&mut layout, "确认步骤");
    }
    workflow_click(&mut layout, "保存任务");
    let config = layout.app.tasks.read();
    let task = &config.tasks[0];
    task.workflow().validate_key_flow().unwrap();
    let steps = &task.steps;
    assert_eq!(steps.len(), 4);
    for (step, expected) in
        steps
            .iter()
            .zip([KeyMode::Tap, KeyMode::Hold, KeyMode::Down, KeyMode::Up])
    {
        let Action::KeySequence {
            keys,
            mode,
            hold_ms,
            ..
        } = &step.action
        else {
            panic!("recorded action")
        };
        assert_eq!(*mode, expected);
        assert_eq!(keys, &[0x11]);
        assert_eq!(
            *hold_ms,
            if expected == KeyMode::Hold {
                2500
            } else {
                1000
            }
        );
    }
}

#[test]
fn workflow_drafts_survive_tab_switches_and_allow_starting_automatic_keys() {
    use crate::workflow::Action;
    let mut layout = Layout::new(vec2(1000.0, 760.0), 1.0);
    let (tx, rx) = std::sync::mpsc::channel();
    layout.app.command_tx = tx;
    layout.app.page = Page::Workflow;
    workflow_click(&mut layout, "＋ 新建任务");
    add_keyboard_step(&mut layout, "ABC");
    workflow_click(&mut layout, "＋ 添加步骤");
    workflow_click(&mut layout, "键盘事件\n录制实际按键，按顺序发送");
    layout.app.workflow_editor.inject_key(0, 0x87);
    layout.stable_frame();

    workflow_click(&mut layout, "自动按键");
    assert!(layout.app.page == Page::Automatic);
    assert!(layout.app.workflow_editor.busy(), "draft remains pending");
    workflow_click(&mut layout, "启动");
    assert_eq!(rx.try_recv().unwrap(), AppCommand::Start);
    assert!(rx.try_recv().is_err());
    workflow_click(&mut layout, "任务编排");
    assert!(painted_text(&layout.stable_frame())
        .iter()
        .any(|text| text.contents == "F24键"));
    workflow_click(&mut layout, "确认步骤");
    workflow_click(&mut layout, "保存任务");
    let config = layout.app.tasks.read();
    let steps = &config.tasks[0].steps;
    assert_eq!(steps.len(), 2);
    assert!(matches!(&steps[0].action, Action::KeySequence { keys, .. } if keys==&[65,66,67]));
    assert!(matches!(&steps[1].action, Action::KeySequence { keys, .. } if keys==&[0x87]));
}

#[test]
fn workflow_mouse_and_image_dialogs_share_click_options() {
    use crate::workflow::{Action, ClickMethod, MouseTarget};
    fn edit_wait(layout: &mut Layout) {
        let output = layout.stable_frame();
        let texts = painted_text(&output);
        for label in [
            "点击方式",
            "自动兼容",
            "窗口消息",
            "同步消息",
            "无障碍控件",
            "接收位置",
            "子控件",
            "绑定窗口",
            "按住时间",
        ] {
            assert!(
                texts.iter().all(|text| text.contents != label),
                "{label} must be chosen internally"
            );
        }
        let label = texts
            .iter()
            .find(|text| text.contents == "移动后等待")
            .unwrap()
            .rect;
        let field = texts
            .iter()
            .find(|text| {
                text.contents == "100 毫秒" && (text.rect.center().y - label.center().y).abs() < 3.0
            })
            .expect("default 100 ms move wait")
            .rect
            .center();
        layout.click(field);
        layout.frame(vec![egui::Event::Text("250".into())]);
        layout.frame(vec![egui::Event::Key {
            key: egui::Key::Enter,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }]);
        assert!(painted_text(&layout.stable_frame())
            .iter()
            .any(|text| text.contents == "250 毫秒"));
    }
    let mut layout = Layout::new(vec2(1000.0, 900.0), 1.0);
    layout.app.page = Page::Workflow;
    workflow_click(&mut layout, "＋ 新建任务");
    workflow_click(&mut layout, "＋ 添加步骤");
    workflow_click(&mut layout, "鼠标事件\n点击坐标或移动到指定位置");
    edit_wait(&mut layout);
    workflow_click(&mut layout, "移动到此处");
    assert!(painted_text(&layout.stable_frame())
        .iter()
        .all(|t| t.contents != "移动后等待"));
    workflow_click(&mut layout, "左键点击");
    workflow_click(&mut layout, "确认步骤");
    workflow_click(&mut layout, "＋ 添加步骤");
    workflow_click(&mut layout, "识图点击\n粘贴图片，匹配后点击中心");
    edit_wait(&mut layout);
    workflow_click(&mut layout, "未命中时继续下一步");
    let pixels = image::RgbaImage::from_fn(11, 7, |x, y| {
        image::Rgba([(x * 17) as u8, (y * 31) as u8, 0, 255])
    });
    layout
        .app
        .workflow_editor
        .inject_paste(crate::workflow::Picture::from_image("fixture".into(), &pixels).unwrap());
    workflow_click(&mut layout, "粘贴图片");
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if painted_text(&layout.stable_frame())
            .iter()
            .any(|t| t.contents == "图片已粘贴，确认步骤后保存。")
        {
            break;
        }
        std::thread::yield_now();
    }
    workflow_click(&mut layout, "确认步骤");
    workflow_click(&mut layout, "保存任务");
    let config = layout.app.tasks.read();
    let steps = &config.tasks[0].steps;
    assert!(
        matches!(&steps[0].action, Action::Mouse { click, .. } if click.method==ClickMethod::Auto && click.target==MouseTarget::Child && click.hold_ms==40 && click.move_wait_ms==250)
    );
    assert!(
        matches!(&steps[1].action, Action::ImageClick { click, continue_on_miss: true, .. } if click.method==ClickMethod::Auto && click.target==MouseTarget::Child && click.hold_ms==40 && click.move_wait_ms==250)
    );
}

#[test]
fn compact_click_options_fit_and_preview_without_desktop() {
    let size = vec2(880.0, 470.0);
    let mut layout = Layout::new(size, 1.0);
    layout.app.page = Page::Workflow;
    workflow_click(&mut layout, "＋ 新建任务");
    for (kind, file) in [
        (
            "鼠标事件\n点击坐标或移动到指定位置",
            "mouse-options-880.png",
        ),
        (
            "识图点击\n粘贴图片，匹配后点击中心",
            "image-options-880.png",
        ),
    ] {
        workflow_click(&mut layout, "＋ 添加步骤");
        workflow_click(&mut layout, kind);
        let output = layout.stable_frame();
        for label in ["移动后等待", "100 毫秒", "确认步骤", "取消"] {
            let text = painted_text(&output)
                .into_iter()
                .find(|text| text.contents == label)
                .unwrap_or_else(|| panic!("missing {label} in {kind}"));
            assert_visible(&text, Rect::from_min_size(pos2(0.0, 0.0), size), size);
        }
        save_layout_png(&layout, output, file);
        workflow_click(&mut layout, "取消");
    }
}

#[test]
fn shared_chinese_font_keeps_glyphs_when_dpi_changes() {
    if !CHINESE_FONT_CANDIDATES
        .iter()
        .any(|path| std::path::Path::new(path).is_file())
    {
        return;
    }
    let mut layout = Layout::new(vec2(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT), 1.0);
    for scale in [1.0, 1.25, 1.5, 2.0, 1.0] {
        layout.scale = scale;
        layout.stable_frame();
        layout.ctx.fonts(|fonts| {
            assert!(fonts.has_glyphs(
                &egui::FontId::proportional(14.0),
                "调度器组合按键开始停止配置"
            ));
        });
    }
}

#[test]
fn navigation_many_samples_keep_map_and_settings_in_place() {
    let mut layout = Layout::new(vec2(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT), 1.);
    layout.app.page = Page::Navigation;
    layout.app.navigation.sample_fixture();
    let out = layout.stable_frame();
    let screen = Rect::from_min_size(egui::Pos2::ZERO, layout.size);
    let text = painted_text(&out);
    let second = text.iter().filter(|t| t.contents == "地图").nth(1).unwrap();
    assert_visible(second, screen, layout.size);
    let position = second.rect.center();
    layout.click(position);
    let out = layout.stable_frame();
    let text = painted_text(&out);
    for label in ["样图 02", "保存设置", "预览方向", "粘贴样图"] {
        let t = text.iter().find(|t| t.contents.contains(label)).unwrap();
        assert_visible(t, screen, layout.size);
    }
    let top = text
        .iter()
        .find(|t| t.contents.contains("样图 02"))
        .unwrap()
        .rect;
    save_layout_png(&layout, out, "navigation-32.png");
    layout.frame(vec![
        egui::Event::PointerMoved(position),
        egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0., -180.),
            modifiers: egui::Modifiers::NONE,
        },
    ]);
    let out = layout.stable_frame();
    let text = painted_text(&out);
    assert_eq!(
        text.iter()
            .find(|t| t.contents.contains("样图 02"))
            .unwrap()
            .rect,
        top
    );
    assert!(!text
        .iter()
        .any(|t| t.contents == "01" && t.clip_rect.contains(t.rect.center())));
}

#[test]
fn navigation_tab_in_memory() {
    for size in [vec2(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT), vec2(950., 620.)] {
        let mut l = Layout::new(size, 1.);
        let frame = l.stable_frame();
        let tab = painted_text(&frame)
            .into_iter()
            .find(|t| t.contents == "识图寻路")
            .unwrap()
            .rect
            .center();
        l.click(tab);
        assert!(l.app.page == Page::Navigation);
        let empty = l.stable_frame();
        let texts = painted_text(&empty);
        assert!(texts.iter().any(|t| t.contents == "未设置"));
        assert!(texts.iter().any(|t| t.contents == "C键"));
        save_layout_png(&l, empty, &format!("navigation-default-{}.png", size.x));
        if let Some(file) = std::env::var_os("NAV_SECOND") {
            l.app
                .navigation
                .fixture(image::open(file).unwrap().into_rgba8());
        }
        if let Some(file) = std::env::var_os("ARROW_1") {
            l.app
                .navigation
                .prompt_fixture(image::open(file).unwrap().into_rgba8());
        }
        let frame = l.stable_frame();
        for name in [
            "预览识别",
            "跳跃键",
            "绳索",
            "采集键",
            "预览方向",
            "粘贴样图",
            "后续任务",
            "保存设置",
        ] {
            assert!(
                painted_text(&frame)
                    .iter()
                    .any(|t| t.contents == name && t.rect.max.y < size.y - 20.),
                "missing or clipped {name}"
            );
        }
        if std::env::var_os("ARROW_1").is_some() {
            assert!(painted_text(&frame)
                .iter()
                .any(|t| t.contents == "→  ↑  ↑  →"));
        }
        save_layout_png(&l, frame, &format!("navigation-{}.png", size.x));
    }
}

#[test]
#[ignore = "sample preview and optional task selection using supplied PNGs, no clipboard or desktop"]
fn navigation_samples_and_task_in_memory() {
    let mut l = Layout::new(vec2(950., 660.), 1.);
    l.app.page = Page::Navigation;
    let paths = ["MAP_3", "MAP_7", "ARROW_9", "ARROW_10", "ARROW_11"]
        .map(|n| std::env::var_os(n).unwrap().into());
    l.app.navigation.samples(paths.into());
    let deadline = Instant::now() + Duration::from_secs(10);
    while l.app.navigation.running() {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = l.stable_frame();
    let texts = painted_text(&output);
    assert!(texts.iter().any(|t| t.contents.contains("等待紫点")));
    assert!(texts.iter().any(|t| t.contents.contains("样图 01")));
    let map = texts
        .iter()
        .filter(|t| t.contents == "地图")
        .nth(1)
        .unwrap();
    l.click(map.rect.center());
    let output = l.stable_frame();
    let texts = painted_text(&output);
    for term in [
        "样图 02",
        "→  ←  ←  ↓",
        "←  →  ↑  ←",
        "→  ←  ↓  →",
        "已找到路线",
    ] {
        assert!(
            texts.iter().any(|t| t.contents.contains(term)),
            "missing {term}"
        );
    }
    save_layout_png(&l, output, "navigation-samples.png");
    let mut task = crate::workflow::Task {
        name: "采集完成后".into(),
        ..Default::default()
    };
    task.steps
        .push(crate::workflow::Step::new(crate::workflow::Action::Keys {
            text: false,
            value: "K".into(),
            interval_ms: 0,
        }));
    l.app.tasks.write().tasks.push(task);
    let settings = std::env::temp_dir().join(format!("nav-ui-{}.json", fastrand::u64(..)));
    l.app.navigation.test_settings_file(settings.clone());
    l.app.navigation.prompt_fixture(
        image::open(std::env::var_os("ARROW_10").unwrap())
            .unwrap()
            .into_rgba8(),
    );
    workflow_click(&mut l, "无 · 继续等待紫点");
    workflow_click(&mut l, "采集完成后 · 1 步");
    let mut reopened = Layout::new(vec2(950., 660.), 1.);
    reopened.app.page = Page::Navigation;
    reopened
        .app
        .tasks
        .write()
        .tasks
        .clone_from(&l.app.tasks.read().tasks);
    reopened.app.navigation.test_settings_file(settings.clone());
    assert!(painted_text(&reopened.stable_frame())
        .iter()
        .any(|t| t.contents == "采集完成后 · 1 步"));
    workflow_click(&mut reopened, "采集完成后 · 1 步");
    workflow_click(&mut reopened, "无 · 继续等待紫点");
    let saved: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&settings).unwrap()).unwrap();
    assert!(saved["follow"].is_null());
    workflow_click(&mut l, "任务编排");
    workflow_click(&mut l, "识图寻路");
    let output = l.stable_frame();
    assert!(painted_text(&output)
        .iter()
        .any(|t| t.contents == "采集完成后 · 1 步"));
    l.app.tasks.write().tasks.clear();
    let output = l.stable_frame();
    assert!(painted_text(&output)
        .iter()
        .any(|t| t.contents.contains("原后续任务已删除")));
    workflow_click(&mut l, "恢复默认");
    std::fs::remove_file(settings).unwrap();
    assert!(!l.app.navigation.running());
    let output = l.stable_frame();
    assert!(painted_text(&output).iter().any(|t| t.contents == "未设置"));
}

#[test]
fn header_has_one_button_with_the_current_run_action() {
    let defaults = AppPreferences::default();
    for size in [
        vec2(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT),
        vec2(defaults.window_width, defaults.window_height),
    ] {
        let mut layout = Layout::new(size, 1.0);
        let (commands, received) = std::sync::mpsc::channel();
        layout.app.command_tx = commands;
        let screen = Rect::from_min_size(pos2(0.0, 0.0), size);
        for (selected_workflow, automatic, workflow) in [
            (false, false, false),
            (true, false, false),
            (false, true, false),
            (true, true, false),
            (false, false, true),
            (true, false, true),
            (false, true, true),
            (true, true, true),
        ] {
            layout.app.page = if selected_workflow {
                Page::Workflow
            } else {
                Page::Automatic
            };
            layout.app.is_running.store(automatic, Ordering::Release);
            layout
                .app
                .workflow_running
                .store(workflow, Ordering::Release);
            let running = if selected_workflow {
                workflow
            } else {
                automatic
            };
            let label = if running { "停止" } else { "启动" };
            let expected = match (selected_workflow, running) {
                (false, false) => AppCommand::Start,
                (false, true) => AppCommand::StopAutomatic,
                (true, false) => AppCommand::StartWorkflow,
                (true, true) => AppCommand::StopWorkflow,
            };
            let output = layout.stable_frame();
            let texts = painted_text(&output);
            for (tab, running) in [("自动按键", automatic), ("任务编排", workflow)] {
                let center = texts
                    .iter()
                    .find(|text| text.contents == tab)
                    .unwrap()
                    .rect
                    .center();
                fn fills_at(
                    shape: &egui::Shape,
                    point: egui::Pos2,
                    fills: &mut Vec<(f32, egui::Color32)>,
                ) {
                    match shape {
                        egui::Shape::Vec(shapes) => {
                            for shape in shapes {
                                fills_at(shape, point, fills);
                            }
                        }
                        egui::Shape::Rect(rect)
                            if rect.rect.contains(point)
                                && rect.fill != egui::Color32::TRANSPARENT =>
                        {
                            fills.push((rect.rect.area(), rect.fill))
                        }
                        _ => {}
                    }
                }
                let mut fills = Vec::new();
                for clipped in &output.shapes {
                    fills_at(&clipped.shape, center, &mut fills);
                }
                fills.sort_by(|a, b| a.0.total_cmp(&b.0));
                assert_eq!(
                    fills.first().map(|(_, fill)| *fill),
                    Some(if running {
                        ACCENT_BLUE_SOFT
                    } else {
                        egui::Color32::WHITE
                    }),
                    "{tab} must show its own run state regardless of selected tab"
                );
            }
            let run_labels = texts
                .iter()
                .filter(|text| {
                    matches!(
                        text.contents,
                        "启动" | "停止" | "启动自动" | "停止自动" | "自动运行中" | "自动已停止"
                    )
                })
                .collect::<Vec<_>>();
            assert_eq!(
                run_labels.len(),
                1,
                "{size}, running={running}: {run_labels:?}"
            );
            let button = run_labels[0];
            assert_eq!(button.contents, label);
            assert_visible(button, screen, size);
            assert!(button.rect.center().x > size.x * 0.8);

            layout.click(button.rect.center());
            assert_eq!(received.try_recv().ok(), Some(expected));
            assert!(received.try_recv().is_err(), "duplicate action for {label}");
        }
    }
}

#[test]
fn compact_settings_open_and_close_in_place() {
    let defaults = AppPreferences::default();
    for size in [
        vec2(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT),
        vec2(defaults.window_width, defaults.window_height),
    ] {
        let mut layout = Layout::new(size, 1.0);
        let screen = Rect::from_min_size(pos2(0.0, 0.0), size);
        let output = layout.stable_frame();
        let closed = painted_text(&output);
        for (trigger, field) in [
            ("运行设置", "连发间隔"),
            ("发送目标", "选择窗口…"),
            ("配置档", "保存"),
        ] {
            assert!(closed.iter().all(|text| text.contents != field));
            let button = closed.iter().find(|text| text.contents == trigger).unwrap();
            let output = layout.click(button.rect.center());
            let open = painted_text(&output);
            let field = open
                .iter()
                .find(|text| text.contents == field)
                .unwrap_or_else(|| panic!("{size}: {trigger:?} popup did not show {field:?}"));
            assert_visible(field, screen, size);

            let output = layout.click(pos2(size.x - 3.0, size.y - 3.0));
            assert!(
                painted_text(&output)
                    .iter()
                    .all(|text| text.contents != field.contents),
                "{size}: {trigger:?} popup stayed open after clicking outside"
            );
        }
    }
}

#[test]
fn full_combo_keeps_actions_visible_at_minimum_size() {
    let mut layout = Layout::new(vec2(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT), 1.5);
    layout.app.combo_edit = Some(ComboEdit {
        row: 18,
        trigger: 83,
        keys: (65..73).collect(),
        capture_index: None,
        error: String::new(),
        min_intervals_ms: BTreeMap::new(),
        order: Default::default(),
    });
    for _ in 0..10 {
        layout.frame(vec![]);
    }
    let out = layout.stable_frame();
    save_layout_png(&layout, out, "combo-full.png");
    let out = layout.stable_frame();
    let text = painted_text(&out);
    for label in [
        "保存组合",
        "取消",
        "清空",
        "最短间隔（秒）",
        "＋ 添加按键",
        "#8",
        "主键",
    ] {
        let t = text.iter().find(|t| t.contents == label).unwrap();
        assert_visible(
            t,
            Rect::from_min_size(egui::Pos2::ZERO, layout.size),
            layout.size,
        );
    }
}

#[test]
fn saves_and_removes_an_ordered_combo_from_its_trigger_row() {
    let size = vec2(1180.0, MIN_WINDOW_HEIGHT);
    let mut layout = Layout::new(size, 1.0);
    let row = 18;
    let trigger = row_key(row);
    assert_eq!(trigger, u16::from(b'S'));
    layout.app.config.write().keys[row].rapid_fire = false;

    let find = |output: &egui::FullOutput, label: &str| {
        painted_text(output)
            .iter()
            .find(|text| text.contents == label)
            .unwrap_or_else(|| panic!("missing {label}"))
            .rect
            .center()
    };
    let output = layout.stable_frame();
    let trigger_y = find(&output, "S键").y;
    let settings = painted_text(&output)
        .into_iter()
        .find(|text| text.contents == "设置…" && (text.rect.center().y - trigger_y).abs() < 2.0)
        .unwrap()
        .rect
        .center();
    let opened = layout.click(settings);
    find(&opened, "＋ 添加按键");
    for key in [65, 68, 71] {
        let edit = layout.app.combo_edit.as_mut().unwrap();
        edit.capture_index = Some(edit.keys.len());
        let tag = edit.capture_tag();
        layout.app.key_capture.inject_external_result(tag, key);
        layout.stable_frame();
    }
    enter_order(&mut layout, 3, "1", egui::Key::Escape);
    assert_eq!(layout.app.combo_edit.as_ref().unwrap().keys, [65, 68, 71]);
    enter_order(&mut layout, 1, "9", egui::Key::Enter);
    assert_eq!(layout.app.combo_edit.as_ref().unwrap().keys, [68, 71, 65]);
    enter_order(&mut layout, 3, "1", egui::Key::Enter);
    let preview = layout.stable_frame();
    find(&preview, "A → D → G → S");
    find(&preview, "最短间隔（秒）");
    let g = find(&preview, "G");
    let interval = painted_text(&preview)
        .into_iter()
        .find(|text| text.contents == "0" && (text.rect.center().y - g.y).abs() < 3.0)
        .expect("G has its own default interval")
        .rect
        .center();
    layout.click(interval);
    layout.frame(vec![egui::Event::Text("20".to_owned())]);
    let edited = layout.stable_frame();
    enter_order(&mut layout, 3, "1", egui::Key::Enter);
    let changed = layout.stable_frame();
    find(&changed, "G → A → D → S");
    let g = find(&changed, "G");
    assert!(painted_text(&changed).iter().any(|t| t.contents == "20"
        && t.rect.left() > g.x
        && (t.rect.center().y - g.y).abs() < 2.));
    assert_eq!(
        layout.app.combo_edit.as_ref().unwrap().min_intervals_ms[&71],
        20_000
    );
    save_layout_png(&layout, changed, "combo-order.png");
    enter_order(&mut layout, 1, "3", egui::Key::Enter);
    layout.click(find(&edited, "保存组合"));
    assert_eq!(
        layout.app.config.read().keys[row].combo_prefix,
        [65, 68, 71]
    );
    assert_eq!(
        layout.app.config.read().keys[row].combo_min_interval_ms,
        BTreeMap::from([(u16::from(b'G'), 20_000)])
    );
    assert!(layout.app.config.read().keys[row].rapid_fire);

    let saved = layout.stable_frame();
    let nodes = &saved
        .platform_output
        .accesskit_update
        .as_ref()
        .unwrap()
        .nodes;
    let toggle = nodes
        .iter()
        .filter_map(|(_, node)| {
            if node.role() != egui::accesskit::Role::CheckBox {
                return None;
            }
            let rect = node.bounds()?;
            let center = pos2(
                (rect.x0 + rect.x1) as f32 / 2.0,
                (rect.y0 + rect.y1) as f32 / 2.0,
            );
            ((center.y - trigger_y).abs() < 2.0).then_some(center)
        })
        .min_by(|a, b| a.x.total_cmp(&b.x))
        .unwrap();
    for enabled in [false, true] {
        layout.click(toggle);
        let config = layout.app.config.read();
        assert_eq!(config.keys[row].combo_enabled, enabled);
        assert_eq!(config.keys[row].combo_prefix, [65, 68, 71]);
        assert_eq!(
            config.keys[row].combo_min_interval_ms.get(&71),
            Some(&20_000)
        );
        assert!(config.keys[row].rapid_fire);
    }
    let reopened = layout.click(find(&saved, "A → D → G → S"));
    find(&reopened, "20");
    let cleared = layout.click(find(&reopened, "清空"));
    layout.click(find(&cleared, "保存组合"));
    assert!(layout.app.config.read().keys[row].combo_prefix.is_empty());
    assert!(layout.app.config.read().keys[row]
        .combo_min_interval_ms
        .is_empty());
    assert!(layout.app.config.read().keys[row].rapid_fire);
}

// CPU-only rendering of actual egui triangles: no window, GPU or desktop input.
fn save_layout_png(layout: &Layout, output: egui::FullOutput, name: &str) {
    let width = layout.size.x as u32;
    let height = layout.size.y as u32;
    let mut rgba = image::RgbaImage::from_pixel(width, height, image::Rgba([246, 248, 251, 255]));
    for primitive in layout.ctx.tessellate(output.shapes, 1.0) {
        let egui::epaint::Primitive::Mesh(mesh) = primitive.primitive else {
            continue;
        };
        let Some(texture) = layout.textures.get(&mesh.texture_id) else {
            continue;
        };
        for tri in mesh.indices.chunks_exact(3) {
            let v = [
                mesh.vertices[tri[0] as usize],
                mesh.vertices[tri[1] as usize],
                mesh.vertices[tri[2] as usize],
            ];
            let minx = v
                .iter()
                .map(|v| v.pos.x)
                .fold(f32::INFINITY, f32::min)
                .max(primitive.clip_rect.min.x)
                .max(0.0)
                .floor() as u32;
            let maxx = v
                .iter()
                .map(|v| v.pos.x)
                .fold(f32::NEG_INFINITY, f32::max)
                .min(primitive.clip_rect.max.x)
                .min(width as f32)
                .ceil() as u32;
            let miny = v
                .iter()
                .map(|v| v.pos.y)
                .fold(f32::INFINITY, f32::min)
                .max(primitive.clip_rect.min.y)
                .max(0.0)
                .floor() as u32;
            let maxy = v
                .iter()
                .map(|v| v.pos.y)
                .fold(f32::NEG_INFINITY, f32::max)
                .min(primitive.clip_rect.max.y)
                .min(height as f32)
                .ceil() as u32;
            let cross = |a: egui::Pos2, b: egui::Pos2, c: egui::Pos2| {
                (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
            };
            let area = cross(v[0].pos, v[1].pos, v[2].pos);
            if area.abs() < 0.0001 {
                continue;
            }
            for y in miny..maxy {
                for x in minx..maxx {
                    let p = pos2(x as f32 + 0.5, y as f32 + 0.5);
                    let weights = [
                        cross(v[1].pos, v[2].pos, p) / area,
                        cross(v[2].pos, v[0].pos, p) / area,
                        cross(v[0].pos, v[1].pos, p) / area,
                    ];
                    if weights.iter().any(|w| *w < -0.00001) {
                        continue;
                    }
                    let u = (0..3).map(|i| weights[i] * v[i].uv.x).sum::<f32>();
                    let t = (0..3).map(|i| weights[i] * v[i].uv.y).sum::<f32>();
                    let tx = (u * texture.size[0] as f32)
                        .floor()
                        .clamp(0.0, (texture.size[0] - 1) as f32)
                        as usize;
                    let ty = (t * texture.size[1] as f32)
                        .floor()
                        .clamp(0.0, (texture.size[1] - 1) as f32)
                        as usize;
                    let tex = texture.pixels[ty * texture.size[0] + tx].to_array();
                    let mut color = [0.0; 4];
                    for c in 0..4 {
                        color[c] = (0..3)
                            .map(|i| weights[i] * v[i].color.to_array()[c] as f32)
                            .sum::<f32>()
                            * tex[c] as f32
                            / 255.0;
                    }
                    let pixel = rgba.get_pixel_mut(x, y);
                    let alpha = color[3] / 255.0;
                    for c in 0..3 {
                        pixel[c] =
                            (color[c] + pixel[c] as f32 * (1.0 - alpha)).clamp(0.0, 255.0) as u8;
                    }
                }
            }
        }
    }
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target/workflow-preview");
    std::fs::create_dir_all(&path).unwrap();
    rgba.save(path.join(name)).unwrap();
}
#[test]
fn workflow_preview_and_compact_dialogs_fit_without_desktop() {
    use crate::workflow::{Action, Step, Task};
    for size in [
        vec2(1000.0, 760.0),
        vec2(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT),
    ] {
        let mut layout = Layout::new(size, 1.0);
        layout.app.page = Page::Workflow;
        layout.app.tasks.write().tasks = (0..10)
            .map(|i| Task {
                name: format!("示例任务 {}", i + 1),
                steps: vec![Step::new(Action::KeySequence {
                    keys: vec![65, 66, 67, 68, 69, 70, 71],
                    interval_ms: 10,
                    mode: crate::workflow::KeyMode::Tap,
                    hold_ms: 1000,
                })],
                ..Default::default()
            })
            .collect();
        let out = layout.stable_frame();
        save_layout_png(&layout, out, &format!("tasks-{}.png", size.x));
        workflow_click(&mut layout, "查看步骤");
        let out = layout.stable_frame();
        for label in ["保存任务", "取消", "＋ 添加步骤"] {
            let text = painted_text(&out)
                .into_iter()
                .find(|t| t.contents == label)
                .unwrap();
            assert_visible(&text, Rect::from_min_size(pos2(0.0, 0.0), size), size);
        }
        save_layout_png(&layout, out, &format!("steps-{}.png", size.x));
        workflow_click(&mut layout, "编辑");
        let out = layout.stable_frame();
        for label in ["确认步骤", "取消"] {
            let text = painted_text(&out)
                .into_iter()
                .find(|t| t.contents == label)
                .unwrap();
            assert_visible(&text, Rect::from_min_size(pos2(0.0, 0.0), size), size);
        }
        save_layout_png(&layout, out, &format!("keyboard-{}.png", size.x));
    }
}

#[test]
fn switching_automatic_profile_preserves_task_draft_and_library() {
    let mut layout = Layout::new(vec2(1000.0, 760.0), 1.0);
    layout.app.page = Page::Workflow;
    workflow_click(&mut layout, "＋ 新建任务");
    layout.app.profile_revision = u64::MAX;
    layout.app.preferences.write().selected_config = "第二套".into();
    let output = layout.frame(vec![]);
    let viewport = &output.viewport_output[&egui::ViewportId::ROOT];
    assert!(viewport.commands.iter().any(
        |cmd| matches!(cmd, egui::ViewportCommand::Title(title) if title == "AutoKey - 第二套")
    ));
    assert!(layout.app.workflow_editor.busy());
    workflow_click(&mut layout, "＋ 添加步骤");
    workflow_click(&mut layout, "键盘事件\n录制实际按键，按顺序发送");
    for (index, key) in b"AB".iter().enumerate() {
        layout
            .app
            .workflow_editor
            .inject_key(index, u16::from(*key));
        layout.stable_frame();
    }
    workflow_click(&mut layout, "确认步骤");
    workflow_click(&mut layout, "保存任务");
    assert_eq!(layout.app.tasks.read().tasks.len(), 1);
    assert!(layout.app.config.read().workflow.tasks.is_empty());
}

#[test]
fn reopening_a_tall_window_keeps_expanded_settings_and_title() {
    let preferences = AppPreferences {
        window_width: 1180.,
        window_height: 900.,
        selected_config: "第二套".into(),
        ..Default::default()
    };
    let viewport = main_viewport(&preferences);
    assert_eq!(viewport.title.as_deref(), Some("AutoKey - 第二套"));
    let size = viewport.inner_size.unwrap();
    assert_eq!(size, vec2(1180., 900.));
    assert!(check_layout(size, 1.25));
}

#[test]
fn empty_gallery_explains_that_images_are_profile_specific() {
    let mut layout = Layout::new(vec2(880., 470.), 1.25);
    let output = layout.stable_frame();
    let label = painted_text(&output)
        .into_iter()
        .find(|text| text.contents.contains("当前配置暂无图片"))
        .unwrap();
    assert_visible(
        &label,
        Rect::from_min_size(egui::Pos2::ZERO, layout.size),
        layout.size,
    );
}

#[test]
fn monitor_gallery_pastes_reorders_previews_and_deletes_without_desktop() {
    let mut layout = Layout::new(vec2(1260.0, 700.0), 1.0);
    let make = |seed| {
        crate::workflow::Picture::from_image(
            format!("监控模板 {seed}"),
            &image::RgbaImage::from_fn(30, 20, |x, y| {
                image::Rgba([
                    ((x * seed + y * 37) % 256) as u8,
                    (x * 7) as u8,
                    (y * 11) as u8,
                    255,
                ])
            }),
        )
        .unwrap()
    };
    layout.app.monitor_editor.fixture = Some(Ok(vec![make(13), make(41)]));
    layout.frame(vec![egui::Event::Paste(String::new())]);
    let output = layout.stable_frame();
    assert_eq!(layout.app.config.read().image_monitor.targets.len(), 2);
    let first = layout.app.config.read().image_monitor.targets[0].id;
    let second = layout.app.config.read().image_monitor.targets[1].id;
    save_layout_png(&layout, output, "monitor-gallery-1260.png");
    crate::monitor::counts::record(PROFILE, &[first, second]);
    crate::monitor::counts::record(PROFILE, &[first]);
    let output = layout.stable_frame();
    assert!(painted_text(&output)
        .iter()
        .any(|text| text.contents == "2 次"));
    workflow_click(&mut layout, &char::from(Icon::RotateCcw).to_string());
    assert!(!crate::monitor::counts::snapshot(PROFILE).contains_key(&first));
    assert_eq!(crate::monitor::counts::snapshot(PROFILE)[&second], 1);
    workflow_click(&mut layout, "#1");
    layout.frame(vec![egui::Event::Text("2x".into())]);
    layout.frame(vec![egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Default::default(),
    }]);
    layout.stable_frame();
    assert_eq!(layout.app.config.read().image_monitor.targets[1].id, first);
    workflow_click(&mut layout, "全部停用");
    assert!(layout
        .app
        .config
        .read()
        .image_monitor
        .targets
        .iter()
        .all(|t| !t.enabled));
    workflow_click(&mut layout, "全部启用");
    workflow_click(&mut layout, "×");
    assert_eq!(layout.app.config.read().image_monitor.targets[0].id, first);
    assert!(!layout
        .app
        .config
        .read()
        .image_monitor
        .targets
        .iter()
        .any(|t| t.id == second));
    // Ctrl+V still works after clicking a button, but not inside a text field.
    layout.app.monitor_editor.fixture = Some(Ok(vec![make(67)]));
    layout.frame(vec![egui::Event::Paste(String::new())]);
    layout.stable_frame();
    assert_eq!(layout.app.config.read().image_monitor.targets.len(), 2);
    let editing = egui::Id::new("monitor-test-edit");
    egui::text_edit::TextEditState::default().store(&layout.ctx, editing);
    layout.ctx.memory_mut(|m| m.request_focus(editing));
    layout.app.monitor_editor.fixture = Some(Ok(vec![make(99)]));
    layout.frame(vec![egui::Event::Paste(String::new())]);
    layout.stable_frame();
    assert_eq!(layout.app.config.read().image_monitor.targets.len(), 2);
    layout.app.monitor_editor.fixture = None;
    layout.ctx.memory_mut(|m| m.surrender_focus(editing));
    for scale in [1.0, 1.25, 1.5, 2.0] {
        layout.size = vec2(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT);
        layout.scale = scale;
        let output = layout.stable_frame();
        for label in ["图片监控", "检测间隔", "声音", "标准", "音量", "更多设置"]
        {
            let texts = painted_text(&output);
            let text = texts.iter().find(|t| t.contents == label).unwrap();
            assert_visible(
                text,
                Rect::from_min_size(pos2(0.0, 0.0), layout.size),
                layout.size,
            );
        }
        save_layout_png(
            &layout,
            output,
            &format!("monitor-gallery-small-{scale}.png"),
        );
    }
    workflow_click(&mut layout, "更多设置");
    let output = layout.stable_frame();
    for label in ["提示间隔", "声音时长", "匹配阈值"] {
        let texts = painted_text(&output);
        let text = texts.iter().find(|t| t.contents == label).unwrap();
        assert_visible(
            text,
            Rect::from_min_size(pos2(0.0, 0.0), layout.size),
            layout.size,
        );
    }
    save_layout_png(&layout, output, "monitor-settings-small.png");
}

#[test]
fn monitor_text_targets_add_edit_toggle_delete_and_keep_paste_separate() {
    let mut layout = Layout::new(vec2(1080., 650.), 1.);
    workflow_click(&mut layout, "文字监控");
    workflow_click(&mut layout, "输入或粘贴一段文字，可跨行");
    layout.frame(vec![egui::Event::Paste(
        "將下方圖片中的文字\n輸入顯示的內容後".into(),
    )]);
    workflow_click(&mut layout, "添加文字");
    let id = layout.app.config.read().image_monitor.texts[0].id;
    layout.stable_frame();
    layout.frame(vec![egui::Event::Paste(
        "网络连接已断开，请稍后再试".into(),
    )]);
    workflow_click(&mut layout, "长句容错");
    workflow_click(&mut layout, "添加文字");
    {
        let cfg = layout.app.config.read();
        assert!(cfg.image_monitor.targets.is_empty());
        assert_eq!(cfg.image_monitor.texts.len(), 2);
        assert!(cfg.image_monitor.texts[1].tolerant);
    }
    let output = layout.stable_frame();
    save_layout_png(&layout, output, "monitor-text.png");
    workflow_click(&mut layout, "全部停用");
    assert!(!layout.app.config.read().image_monitor.has_targets());
    workflow_click(&mut layout, "全部启用");
    workflow_click(&mut layout, &char::from(Icon::Pencil).to_string());
    layout.stable_frame();
    layout.frame(vec![egui::Event::Text("测试".into())]);
    workflow_click(&mut layout, "保存修改");
    let cfg = layout.app.config.read().image_monitor.clone();
    assert_eq!(cfg.texts[0].id, id);
    assert!(cfg.texts[0].value.contains("测试"));
    workflow_click(&mut layout, "图片监控");
    workflow_click(&mut layout, "文字监控");
    workflow_click(&mut layout, &char::from(Icon::Trash2).to_string());
    assert_eq!(layout.app.config.read().image_monitor.texts.len(), 1);
    workflow_click(&mut layout, "更多设置");
    for scale in [1., 1.25, 1.5, 2.] {
        layout.size = vec2(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT);
        layout.scale = scale;
        let out = layout.stable_frame();
        let texts = painted_text(&out);
        for label in ["添加文字", "文字监控", "检测间隔", "声音时长", "图片阈值"]
        {
            assert_visible(
                texts.iter().find(|t| t.contents == label).unwrap(),
                Rect::from_min_size(egui::Pos2::ZERO, layout.size),
                layout.size,
            );
        }
        save_layout_png(&layout, out, &format!("monitor-text-small-{scale}.png"));
    }
}

#[test]
fn monitor_sound_choice_updates_config_without_playing_audio() {
    let mut layout = Layout::new(vec2(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT), 1.5);
    workflow_click(&mut layout, "标准");
    workflow_click(&mut layout, "低音");
    assert_eq!(
        layout.app.config.read().image_monitor.sound_kind,
        crate::monitor::AlertSound::Low
    );
    workflow_click(&mut layout, "低音");
    workflow_click(&mut layout, "高音");
    assert_eq!(
        layout.app.config.read().image_monitor.sound_kind,
        crate::monitor::AlertSound::High
    );
}

#[test]
fn control_shortcuts_record_save_and_cancel_without_desktop_input() {
    let mut layout = Layout::new(vec2(1000.0, 760.0), 1.0);
    workflow_click(&mut layout, "设置");
    let output = layout.stable_frame();
    let texts = painted_text(&output);
    let mut previous = 0.0;
    for action in crate::control_keys::Action::ALL {
        let row = texts.iter().find(|t| t.contents == action.label()).unwrap();
        assert!(row.rect.top() > previous);
        previous = row.rect.top();
    }
    layout
        .app
        .control_editor
        .as_mut()
        .unwrap()
        .inject_key(crate::control_keys::Action::Monitor, 0x86);
    let output = layout.stable_frame();
    assert!(painted_text(&output).iter().any(|t| t.contents == "F23"));
    assert!(layout
        .app
        .preferences
        .read()
        .image_monitor_shortcut
        .is_none());
    save_layout_png(&layout, output, "control-settings.png");
    workflow_click(&mut layout, "取消");
    assert!(layout
        .app
        .preferences
        .read()
        .image_monitor_shortcut
        .is_none());
    workflow_click(&mut layout, "设置");
    layout
        .app
        .control_editor
        .as_mut()
        .unwrap()
        .inject_key(crate::control_keys::Action::Monitor, 0x86);
    layout.stable_frame();
    workflow_click(&mut layout, "保存设置");
    assert_eq!(
        layout.app.preferences.read().image_monitor_shortcut,
        Some(crate::workflow::shortcut::Shortcut {
            key: 0x86,
            modifiers: 0
        })
    );
    // Restore global registration data so other fixtures retain their defaults.
    crate::control_keys::publish(&AppPreferences::default());
}

#[test]
fn monitor_long_list_reveals_new_position_and_keeps_controls_visible() {
    let mut layout = Layout::new(vec2(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT), 1.25);
    let source = image::load_from_memory(include_bytes!("../../tests/fixtures/paste-icon.png"))
        .unwrap()
        .to_rgba8();
    let picture = crate::workflow::Picture::for_monitor("原图".into(), &source).unwrap();
    layout.app.config.write().image_monitor.targets = (1..=32)
        .map(|id| crate::monitor::Target {
            id,
            enabled: true,
            picture: picture.clone(),
        })
        .collect();
    layout.stable_frame();
    workflow_click(&mut layout, "更多设置");
    layout.app.monitor_editor.fixture = Some(Err("无法读取图片文件".repeat(60)));
    layout.frame(vec![egui::Event::Paste(String::new())]);
    let out = layout.stable_frame();
    let texts = painted_text(&out);
    let screen = Rect::from_min_size(egui::Pos2::ZERO, layout.size);
    for name in ["匹配阈值", "检测间隔", "#1"] {
        let t = texts
            .iter()
            .find(|t| t.contents == name)
            .unwrap_or_else(|| panic!("missing {name}"));
        assert_visible(t, screen, layout.size);
    }
    enter_order(&mut layout, 1, "32", egui::Key::Enter);
    for _ in 0..16 {
        layout.frame(vec![]);
    }
    let out = layout.stable_frame();
    let texts = painted_text(&out);
    assert_eq!(layout.app.config.read().image_monitor.targets[31].id, 1);
    for name in ["#32", "匹配阈值"] {
        assert_visible(
            texts.iter().find(|t| t.contents == name).unwrap(),
            screen,
            layout.size,
        );
    }
    workflow_click(&mut layout, &char::from(Icon::ZoomIn).to_string());
    assert!(painted_text(&layout.stable_frame())
        .iter()
        .any(|t| t.contents == "监控图片预览"));
}

#[test]
fn monitor_paste_errors_are_visible_after_ctrl_v_at_minimum_size() {
    let mut layout = Layout::new(vec2(MIN_WINDOW_WIDTH, MIN_WINDOW_HEIGHT), 1.5);
    layout.stable_frame();
    let error = "剪贴板没有图片，请先用截图工具复制图片";
    layout.app.monitor_editor.fixture = Some(Err(error.into()));
    layout.frame(vec![egui::Event::Paste(String::new())]);
    let output = layout.stable_frame();
    let texts = painted_text(&output);
    let message = texts.iter().find(|t| t.contents == error).unwrap();
    let title = texts.iter().find(|t| t.contents == "图片监控").unwrap();
    assert_visible(
        message,
        Rect::from_min_size(pos2(0.0, 0.0), layout.size),
        layout.size,
    );
    assert!(message.rect.top() > title.rect.top());
    assert!(message.rect.top() - title.rect.bottom() < 30.0);
    assert!(layout.app.config.read().image_monitor.targets.is_empty());
    save_layout_png(&layout, output, "monitor-paste-error.png");
}

#[test]
fn monitor_grid_has_fixed_four_columns_editable_order_and_unshifted_icon() {
    let mut layout = Layout::new(vec2(1260.0, 700.0), 1.0);
    layout.validate_accesskit = true;
    let original = image::load_from_memory(include_bytes!("../../tests/fixtures/paste-icon.png"))
        .unwrap()
        .to_rgba8();
    let mut pictures =
        vec![crate::workflow::Picture::for_monitor("原图".into(), &original).unwrap()];
    for seed in 1..=5 {
        pictures.push(
            crate::workflow::Picture::for_monitor(
                format!("图{seed}"),
                &image::RgbaImage::from_fn(30 + seed * 9, 20 + seed * 5, |x, y| {
                    image::Rgba([
                        ((x * 31 + y * seed) % 256) as u8,
                        ((x * seed + y * 9) % 256) as u8,
                        100,
                        255,
                    ])
                }),
            )
            .unwrap(),
        );
    }
    layout.app.monitor_editor.fixture = Some(Ok(pictures));
    layout.frame(vec![egui::Event::Paste(String::new())]);
    let output = layout.stable_frame();
    let texts = painted_text(&output);
    let nums: Vec<_> = (1..=6)
        .map(|i| {
            texts
                .iter()
                .find(|t| t.contents == format!("#{i}"))
                .unwrap()
                .rect
        })
        .collect();
    assert!((nums[0].top() - nums[3].top()).abs() < 1.0);
    assert!(nums[4].top() > nums[0].bottom());
    assert!((nums[1].left() - nums[0].left() - (nums[2].left() - nums[1].left())).abs() < 1.0);
    let ids: Vec<_> = layout
        .app
        .config
        .read()
        .image_monitor
        .targets
        .iter()
        .map(|t| t.id)
        .collect();
    assert_eq!(
        layout.app.config.read().image_monitor.targets[0]
            .picture
            .decode_monitor()
            .unwrap(),
        original
    );
    save_layout_png(&layout, output, "monitor-grid-six.png");
    workflow_click(&mut layout, "#4");
    layout.frame(vec![egui::Event::Text("2".into())]);
    layout.frame(vec![egui::Event::Key {
        key: egui::Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Default::default(),
    }]);
    layout.stable_frame();
    assert_eq!(
        layout
            .app
            .config
            .read()
            .image_monitor
            .targets
            .iter()
            .map(|t| t.id)
            .collect::<Vec<_>>(),
        vec![ids[0], ids[3], ids[1], ids[2], ids[4], ids[5]]
    );
    // The gallery keeps four fixed-width columns as the outer window changes.
    for width in [MIN_WINDOW_WIDTH, 1260.0, 1600.0] {
        layout.size = vec2(width, MIN_WINDOW_HEIGHT);
        let output = layout.stable_frame();
        let texts = painted_text(&output);
        let one = texts.iter().find(|t| t.contents == "#1").unwrap();
        let four = texts.iter().find(|t| t.contents == "#4").unwrap();
        let five = texts.iter().find(|t| t.contents == "#5").unwrap();
        assert!((one.rect.top() - four.rect.top()).abs() < 1.0);
        assert!((four.rect.left() - one.rect.left() - 246.0).abs() < 1.0);
        assert!(five.rect.top() > one.rect.bottom());
        assert!((width - one.rect.left() - (1260.0 - nums[0].left())).abs() < 1.0);
        assert_visible(
            four,
            Rect::from_min_size(pos2(0.0, 0.0), layout.size),
            layout.size,
        );
    }
    // Trying to drag the fixed panel boundary cannot change its width.
    let grab = pos2(layout.size.x - 344.0, 250.0);
    let button = |pos, pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    layout.frame(vec![egui::Event::PointerMoved(grab), button(grab, true)]);
    layout.frame(vec![egui::Event::PointerMoved(grab - vec2(90.0, 0.0))]);
    layout.frame(vec![button(grab - vec2(90.0, 0.0), false)]);
    let output = layout.stable_frame();
    let texts = painted_text(&output);
    let one = texts.iter().find(|t| t.contents == "#1").unwrap();
    let four = texts.iter().find(|t| t.contents == "#4").unwrap();
    assert!((one.rect.top() - four.rect.top()).abs() < 1.0);
    save_layout_png(&layout, output, "monitor-grid-wide.png");
    layout.ctx.style_mut(|style| {
        style.interaction.tooltip_delay = 0.0;
        style.interaction.show_tooltips_only_when_still = false;
    });
    let output = layout.stable_frame();
    let delete = painted_text(&output)
        .into_iter()
        .find(|t| t.contents == "×")
        .unwrap()
        .rect
        .center();
    layout.frame(vec![egui::Event::PointerMoved(delete)]);
    let output = layout.stable_frame();
    let texts = painted_text(&output);
    assert!(texts.iter().any(|t| t.contents == "删除这张图片"));
    assert!(!texts.iter().any(|t| t.contents.contains("双击预览")));
    assert_eq!(texts.iter().filter(|t| t.contents == "粘贴图片").count(), 0);

    // Validate focus through cancel, deleting the edited card and tab changes.
    workflow_click(&mut layout, "#2");
    layout.frame(vec![egui::Event::Key {
        key: egui::Key::Escape,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Default::default(),
    }]);
    layout.stable_frame();
    workflow_click(&mut layout, "#1");
    workflow_click(&mut layout, "×");
    layout.stable_frame();
    workflow_click(&mut layout, "#1");
    layout.app.page = Page::Workflow;
    layout.stable_frame();
    layout.app.page = Page::Automatic;
    layout.stable_frame();
}

#[test]
#[ignore = "offline four-page UI timing"]
fn independent_headless_frame_audit() {
    for (page, label) in [
        (Page::Automatic, "automatic"),
        (Page::Workflow, "workflow"),
        (Page::Navigation, "navigation"),
        (Page::Mushroom, "mushroom"),
    ] {
        let mut layout = Layout::new(vec2(1366., 768.), 1.0);
        layout.app.placement_checked = true;
        layout.app.last_icon_state = Some((
            IconStatus {
                running: false,
                repeat_enabled: crate::resident::master_enabled(),
            },
            layout.app.displayed_profile(),
        ));
        layout.app.page = page;
        let mut samples = Vec::new();
        let mut delay = Duration::ZERO;
        for i in 0..170 {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0., 0.), layout.size)),
                time: Some(i as f64 / 60.),
                ..Default::default()
            };
            let start = Instant::now();
            let out = layout.ctx.run(input, |ctx| layout.app.update_ui(ctx));
            let us = start.elapsed().as_secs_f64() * 1e6;
            if i >= 20 {
                samples.push(us);
            }
            delay = out.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
            std::hint::black_box(out);
        }
        assert_eq!(delay, Duration::MAX, "idle {label} requested repaint");
        samples.sort_by(f64::total_cmp);
        eprintln!(
            "ui {label} p50={:.1}us p95={:.1}us repaint={delay:?}",
            samples[75], samples[142]
        );
    }
}

#[test]
fn missing_activation_worker_keeps_a_fallback_repaint() {
    let mut layout = Layout::new(vec2(1366., 768.), 1.0);
    layout.app.placement_checked = true;
    layout
        .app
        ._activation_wake
        .stop
        .store(false, Ordering::Release);
    let output = layout.stable_frame();
    assert!(
        output.viewport_output[&egui::ViewportId::ROOT].repaint_delay <= Duration::from_secs(1)
    );
}
