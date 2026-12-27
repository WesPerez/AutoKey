pub mod clipboard;
mod execution;
#[cfg(test)]
use execution::{execute, execute_task, execute_with_capture};
#[cfg(test)]
use execution::execute_slice;
use execution::{execute_slice_with_wait_capture, Outcome, Progress, Round};
mod recognition;
mod search;
use recognition::{locate, MatchMode};
pub mod platform;
pub mod scheduler;
pub mod shortcut;
pub mod store;
#[cfg(test)]
mod tests;
pub mod ui;
mod verify;
pub mod vision;

use crate::{
    output_gate::OutputGate,
    window::{BindingSnapshot, WindowBinding},
    AppCommand,
};
use anyhow::{bail, ensure, Context, Result};
use image::RgbaImage;
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::{
    sync::{
        mpsc::{Receiver, TryRecvError},
        Arc,
    },
    time::{Duration, Instant},
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct Workflow {
    pub steps: Vec<Step>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
pub struct TaskBook {
    pub tasks: Vec<Task>,
}
impl TaskBook {
    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Task {
    pub id: u64,
    pub name: String,
    pub enabled: bool,
    pub start_with_app: bool,
    pub shortcut: Option<shortcut::Shortcut>,
    /// 0 repeats until stopped; new and legacy tasks run once by default.
    pub repeat_count: u32,
    pub start_delay_ms: u32,
    pub interval_ms: u32,
    pub steps: Vec<Step>,
}
impl Default for Task {
    fn default() -> Self {
        Self {
            id: fastrand::u64(1..),
            name: "新任务".into(),
            enabled: true,
            start_with_app: false,
            shortcut: None,
            repeat_count: 1,
            start_delay_ms: 0,
            interval_ms: 5000,
            steps: vec![],
        }
    }
}
impl Task {
    pub fn starts_with_image_wait(&self) -> bool {
        self.steps
            .first()
            .is_some_and(|s| s.enabled && matches!(s.action, Action::WaitImage { .. }))
    }

    pub fn auto_start(&self) -> bool {
        self.enabled && self.start_with_app && self.starts_with_image_wait()
    }

    pub fn has_image_wait(&self) -> bool {
        self.steps
            .iter()
            .any(|s| s.enabled && matches!(s.action, Action::WaitImage { .. }))
    }
    pub fn validate_schedule(&self) -> Result<()> {
        ensure!(
            (100..=86_400_000).contains(&self.interval_ms),
            "轮次间隔须在 0.1 秒到 24 小时之间"
        );
        ensure!(
            self.repeat_count <= 1_000_000,
            "运行次数最多为 1000000 次，0 表示持续循环"
        );
        ensure!(self.start_delay_ms <= 86_400_000, "启动延迟最多为 24 小时");
        Ok(())
    }
    pub fn workflow(&self) -> Workflow {
        Workflow {
            steps: self.steps.clone(),
        }
    }
}
impl<'de> Deserialize<'de> for TaskBook {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Saved {
            tasks: Vec<Task>,
            steps: Vec<Step>,
        }
        let saved = Saved::deserialize(deserializer)?;
        let mut tasks = saved.tasks;
        if !saved.steps.is_empty() {
            tasks.push(Task {
                name: "迁移的任务".into(),
                steps: saved.steps,
                ..Default::default()
            });
        }
        let mut ids = std::collections::BTreeSet::new();
        for task in &mut tasks {
            if task.id == 0 || !ids.insert(task.id) {
                loop {
                    task.id = fastrand::u64(1..);
                    if ids.insert(task.id) {
                        break;
                    }
                }
            }
            let mut old = std::mem::take(&mut task.steps).into_iter().peekable();
            while let Some(mut step) = old.next() {
                match &step.action {
                    Action::Find {
                        templates,
                        threshold,
                        timeout_ms,
                        poll_ms,
                        region,
                    } if step.enabled
                        && step.delay_ms == 0
                        && old.peek().is_some_and(|next| {
                            next.enabled
                                && matches!(
                                    next.action,
                                    Action::Click {
                                        matched: true,
                                        right: false,
                                        ..
                                    }
                                )
                        }) =>
                    {
                        // Only merge an explicitly enabled left click. Legacy recognition-only,
                        // disabled and right-click events retain their original semantics.
                        step.action = Action::ImageClick {
                            continue_on_miss: false,
                            click: ClickOptions::default(),
                            templates: templates.clone(),
                            threshold: *threshold,
                            timeout_ms: *timeout_ms,
                            poll_ms: *poll_ms,
                            region: *region,
                        };
                        step.delay_ms = old.next().unwrap().delay_ms;
                    }
                    Action::Click {
                        matched: false,
                        x,
                        y,
                        right,
                    } => {
                        step.action = Action::Mouse {
                            click: ClickOptions::default(),
                            x: *x,
                            y: *y,
                            kind: if *right {
                                MouseKind::RightClick
                            } else {
                                MouseKind::LeftClick
                            },
                        };
                    }
                    _ => {}
                }
                task.steps.push(step);
            }
            task.start_with_app &= task.starts_with_image_wait();
        }
        Ok(Self { tasks })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseKind {
    LeftClick,
    RightClick,
    Move,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Step {
    pub enabled: bool,
    pub delay_ms: u32,
    pub action: Action,
}
impl Step {
    pub fn new(action: Action) -> Self {
        Self {
            enabled: true,
            delay_ms: if matches!(action, Action::WaitImage { .. }) {
                0
            } else {
                100
            },
            action,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Action {
    KeySequence {
        keys: Vec<u16>,
        interval_ms: u32,
        #[serde(default)]
        mode: KeyMode,
        #[serde(default = "default_key_hold_ms")]
        hold_ms: u32,
    },
    Keys {
        value: String,
        text: bool,
        interval_ms: u32,
    },
    Find {
        templates: Vec<Picture>,
        threshold: u16,
        timeout_ms: u32,
        poll_ms: u32,
        region: Option<Region>,
    },
    /// An unbounded, read-only condition. Never a source of click coordinates.
    WaitImage {
        templates: Vec<Picture>,
        threshold: u16,
        poll_ms: u32,
        region: Option<Region>,
    },
    ImageClick {
        #[serde(default)]
        continue_on_miss: bool,
        templates: Vec<Picture>,
        threshold: u16,
        timeout_ms: u32,
        poll_ms: u32,
        region: Option<Region>,
        #[serde(default)]
        click: ClickOptions,
    },
    Mouse {
        x: i32,
        y: i32,
        kind: MouseKind,
        #[serde(default)]
        click: ClickOptions,
    },
    Click {
        matched: bool,
        x: i32,
        y: i32,
        right: bool,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeyMode {
    #[default]
    Tap,
    Hold,
    Down,
    Up,
}

pub fn default_key_hold_ms() -> u32 {
    1000
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClickMethod {
    #[default]
    Auto,
    Message,
    Synchronous,
    Accessibility,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum MouseTarget {
    #[default]
    Child,
    Root,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClickOptions {
    // Delivery details are chosen internally. Ignore legacy selector fields on load.
    #[serde(skip)]
    pub method: ClickMethod,
    #[serde(skip)]
    pub target: MouseTarget,
    pub hold_ms: u32,
    pub move_wait_ms: u32,
}

impl Default for ClickOptions {
    fn default() -> Self {
        Self {
            method: ClickMethod::Auto,
            target: MouseTarget::Child,
            hold_ms: 40,
            move_wait_ms: 100,
        }
    }
}

#[cfg(test)]
impl ClickOptions {
    fn background_test() -> Self {
        Self {
            method: ClickMethod::Message,
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Region {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Picture {
    pub name: String,
    pub png: Arc<Vec<u8>>,
}
impl Picture {
    pub fn from_image(name: String, image: &RgbaImage) -> Result<Self> {
        vision::Template::new(image)?;
        Self::encode(name, image)
    }
    pub fn for_monitor(name: String, image: &RgbaImage) -> Result<Self> {
        ensure!(
            image.width() >= 1
                && image.height() >= 1
                && image.width() <= 4096
                && image.height() <= 4096
                && image.width() as u64 * image.height() as u64 <= 2_000_000,
            "监控图片每边最多 4096 像素，总像素最多 200 万"
        );
        Self::encode(name, image)
    }
    fn encode(name: String, image: &RgbaImage) -> Result<Self> {
        let mut bytes = std::io::Cursor::new(Vec::new());
        image.write_to(&mut bytes, image::ImageFormat::Png)?;
        Ok(Self {
            name,
            png: Arc::new(bytes.into_inner()),
        })
    }
    pub fn decode(&self) -> Result<RgbaImage> {
        self.decode_with_limit(512, 4 * 1024 * 1024)
    }
    pub fn decode_monitor(&self) -> Result<RgbaImage> {
        let image = self.decode_with_limit(4096, 16 * 1024 * 1024)?;
        ensure!(
            image.width() as u64 * image.height() as u64 <= 2_000_000,
            "监控图片总像素最多 200 万"
        );
        Ok(image)
    }
    fn decode_with_limit(&self, side: u32, allocation: u64) -> Result<RgbaImage> {
        let max_bytes = if side > 512 {
            8 * 1024 * 1024
        } else {
            2 * 1024 * 1024
        };
        ensure!(self.png.len() <= max_bytes, "模板文件超过大小限制");
        let mut reader = image::ImageReader::with_format(
            std::io::Cursor::new(self.png.as_slice()),
            image::ImageFormat::Png,
        );
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(side);
        limits.max_image_height = Some(side);
        limits.max_alloc = Some(allocation);
        reader.limits(limits);
        Ok(reader.decode()?.into_rgba8())
    }
}

pub fn parse_keys(value: &str) -> Result<Vec<u16>> {
    let mut keys = Vec::new();
    for token in value.split_whitespace() {
        let token = token.to_ascii_uppercase();
        let vk = match token.as_str() {
            "ENTER" => 0x0D,
            "TAB" => 0x09,
            "SPACE" => 0x20,
            "ESC" => 0x1B,
            "BACKSPACE" => 0x08,
            "DELETE" => 0x2E,
            "LEFT" => 0x25,
            "UP" => 0x26,
            "RIGHT" => 0x27,
            "DOWN" => 0x28,
            "HOME" => 0x24,
            "END" => 0x23,
            _ if token.len() == 1 && token.as_bytes()[0].is_ascii_alphanumeric() => {
                u16::from(token.as_bytes()[0])
            }
            _ => token
                .strip_prefix('F')
                .and_then(|n| n.parse::<u16>().ok())
                .filter(|n| (1..=24).contains(n))
                .map(|n| 0x6F + n)
                .with_context(|| format!("不支持的按键 {token}；请用空格分隔，例如 A B ENTER"))?,
        };
        keys.push(vk);
    }
    ensure!(
        !keys.is_empty() && keys.len() <= 1024,
        "按键数量必须为 1 到 1024"
    );
    Ok(keys)
}

impl Workflow {
    pub fn validate_run(&self) -> Result<()> {
        self.validate()?;
        self.validate_key_flow()
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.steps.is_empty() && self.steps.len() <= 100,
            "任务需要 1 到 100 个步骤"
        );
        ensure!(self.steps.iter().any(|s| s.enabled), "没有启用的步骤");
        let mut has_match = false;
        let mut encoded_bytes = 0usize;
        for (index, step) in self.steps.iter().enumerate().filter(|(_, s)| s.enabled) {
            ensure!(step.delay_ms <= 60_000, "第 {} 步延迟超过 60 秒", index + 1);
            if let Action::ImageClick { click, .. } | Action::Mouse { click, .. } = &step.action {
                ensure!(click.hold_ms <= 5000, "鼠标按住时间不能超过 5 秒");
                ensure!(click.move_wait_ms <= 5000, "移动后等待不能超过 5 秒");
            }
            match &step.action {
                Action::KeySequence {
                    keys,
                    interval_ms,
                    hold_ms,
                    mode,
                } => {
                    ensure!(
                        !keys.is_empty()
                            && keys.len() <= 1024
                            && keys.iter().all(|k| crate::config::supported_combo_key(*k)
                                || crate::hotkey::is_modifier(*k)),
                        "第 {} 步需要有效的录入按键",
                        index + 1
                    );
                    ensure!(
                        *interval_ms <= 5000 && *hold_ms <= 60_000,
                        "按键间隔或按住时间超出范围"
                    );
                    if *mode != KeyMode::Tap {
                        let mut unique = std::collections::HashSet::new();
                        ensure!(
                            keys.iter().all(|k| unique.insert(*k)),
                            "按住、按下和松开事件不能重复录入同一个键"
                        );
                    }
                    has_match = false;
                }
                Action::Keys {
                    value,
                    text,
                    interval_ms,
                } => {
                    ensure!(
                        !value.is_empty() && value.len() <= 4096 && *interval_ms <= 5000,
                        "第 {} 步输入或间隔无效",
                        index + 1
                    );
                    if !text {
                        parse_keys(value)?;
                    }
                    has_match = false;
                }
                Action::WaitImage { .. } | Action::Find { .. } | Action::ImageClick { .. } => {
                    let spec = step.action.recognition().context("步骤缺少识图参数")?;
                    spec.validate()
                        .map_err(|e| anyhow::anyhow!("第 {} 步：{e}", index + 1))?;
                    for picture in spec.pictures {
                        encoded_bytes = encoded_bytes.saturating_add(picture.png.len());
                    }
                    ensure!(
                        encoded_bytes <= 8 * 1024 * 1024,
                        "任务模板总量超过 8 MiB，请减少模板"
                    );
                    has_match = matches!(step.action, Action::Find { .. });
                }
                Action::Click { matched, .. } => {
                    ensure!(
                        !matched || has_match,
                        "第 {} 步点击匹配中心前需要识图，且中间不能有输入或点击",
                        index + 1
                    );
                    has_match = false;
                }
                Action::Mouse { x, y, .. } => {
                    ensure!(
                        (0..=32767).contains(x) && (0..=32767).contains(y),
                        "鼠标坐标超出范围"
                    );
                    has_match = false;
                }
            }
        }
        Ok(())
    }

    pub fn validate_key_flow(&self) -> Result<()> {
        let mut held = std::collections::HashSet::new();
        for (index, step) in self.steps.iter().enumerate().filter(|(_, s)| s.enabled) {
            match &step.action {
                Action::KeySequence { keys, mode, .. } => {
                    for key in keys {
                        if *mode == KeyMode::Up {
                            ensure!(
                                held.remove(key),
                                "第 {} 步松开的键没有在前面按下",
                                index + 1
                            );
                        } else {
                            ensure!(
                                !held.contains(key),
                                "第 {} 步的键仍被前面步骤按住，请先松开",
                                index + 1
                            );
                            if *mode == KeyMode::Down {
                                held.insert(*key);
                            }
                        }
                    }
                }
                Action::WaitImage { .. } => {
                    ensure!(
                        held.is_empty(),
                        "第 {} 步等待图片前，请先松开前面按下的键",
                        index + 1
                    );
                }
                Action::Keys {
                    value, text: false, ..
                } => {
                    ensure!(
                        parse_keys(value)?.iter().all(|k| !held.contains(k)),
                        "第 {} 步与前面按住的键冲突，请先松开",
                        index + 1
                    );
                }
                _ => {}
            }
        }
        Ok(())
    }
}
