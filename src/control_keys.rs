//! User-configurable global controls, shared by the settings editor and hook.
pub mod ui;
use crate::{config::AppPreferences, workflow::shortcut::Shortcut};
use anyhow::{ensure, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Action {
    Automatic,
    Repeat,
    Profile,
    Monitor,
}
impl Action {
    pub const ALL: [Self; 4] = [Self::Automatic, Self::Profile, Self::Repeat, Self::Monitor];
    pub fn label(self) -> &'static str {
        match self {
            Self::Automatic => "启动／停止",
            Self::Repeat => "组合／连发",
            Self::Profile => "切换配置",
            Self::Monitor => "后台识图",
        }
    }
    pub fn key(self, prefs: &AppPreferences) -> Option<Shortcut> {
        match self {
            Self::Automatic => prefs.automatic_shortcut,
            Self::Repeat => prefs.repeat_shortcut,
            Self::Profile => prefs.profile_shortcut,
            Self::Monitor => prefs.image_monitor_shortcut,
        }
    }
    pub fn set(self, prefs: &mut AppPreferences, key: Option<Shortcut>) {
        match self {
            Self::Automatic => prefs.automatic_shortcut = key,
            Self::Repeat => prefs.repeat_shortcut = key,
            Self::Profile => prefs.profile_shortcut = key,
            Self::Monitor => prefs.image_monitor_shortcut = key,
        }
    }
}
pub const LEFT_ALT: Shortcut = Shortcut {
    key: 0xA4,
    modifiers: 0,
};
static KEYS: once_cell::sync::Lazy<parking_lot::RwLock<Vec<(Action, Shortcut)>>> =
    once_cell::sync::Lazy::new(|| parking_lot::RwLock::new(entries(&AppPreferences::default())));
fn entries(prefs: &AppPreferences) -> Vec<(Action, Shortcut)> {
    Action::ALL
        .into_iter()
        .filter_map(|action| action.key(prefs).map(|key| (action, key)))
        .collect()
}
pub fn publish(prefs: &AppPreferences) {
    let next = entries(prefs);
    let mut current = KEYS.write();
    if *current != next {
        invalidate_start();
        *current = next;
        drop(current);
        crate::hook::refresh_task_keys();
    }
}
pub fn snapshot() -> Vec<(Action, Shortcut)> {
    KEYS.read().clone()
}
pub fn left_alt_action() -> Option<Action> {
    KEYS.read()
        .iter()
        .find(|(_, key)| *key == LEFT_ALT)
        .map(|(a, _)| *a)
}
pub fn validate_key(key: Shortcut) -> Result<()> {
    if key == LEFT_ALT {
        return Ok(());
    }
    key.validate()
}
pub fn validate(prefs: &AppPreferences, tasks: &crate::workflow::TaskBook) -> Result<()> {
    let mut used = Vec::new();
    for (action, key) in entries(prefs) {
        validate_key(key)?;
        ensure!(
            !used.contains(&key),
            "{} 与其他控制快捷键重复",
            action.label()
        );
        ensure!(
            !tasks.tasks.iter().any(|t| t.shortcut == Some(key)),
            "{} 已被任务编排使用",
            key.label()
        );
        used.push(key);
    }
    Ok(())
}

static START_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub fn start_epoch() -> u64 {
    START_EPOCH.load(std::sync::atomic::Ordering::Acquire)
}
fn invalidate_start() {
    START_EPOCH.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
}
pub fn route_command(command: crate::AppCommand) -> Option<crate::AppCommand> {
    route_with_epoch(command, &START_EPOCH)
}
fn route_with_epoch(
    command: crate::AppCommand,
    state: &std::sync::atomic::AtomicU64,
) -> Option<crate::AppCommand> {
    use crate::AppCommand;
    match command {
        AppCommand::StartAutomaticShortcut(epoch) | AppCommand::ResumeAutomatic { epoch, .. } => {
            (state
                .compare_exchange(
                    epoch,
                    epoch.wrapping_add(1),
                    std::sync::atomic::Ordering::AcqRel,
                    std::sync::atomic::Ordering::Acquire,
                )
                .is_ok())
            .then_some(match command {
                AppCommand::ResumeAutomatic { .. } => command,
                _ => AppCommand::Start,
            })
        }
        AppCommand::Start
        | AppCommand::StopAutomatic
        | AppCommand::ToggleRunning
        | AppCommand::Stop
        | AppCommand::BindingChanged
        | AppCommand::Exit => {
            state.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            Some(command)
        }
        _ => Some(command),
    }
}

// A configurable start chord must release its modifiers before the engine can
// send the first key. This is polled by the existing hook timer, never a worker.
pub(crate) struct StartRelease {
    pub registration: i32,
    pub key: Shortcut,
    pub epoch: u64,
    started: std::time::Instant,
    released: Option<std::time::Instant>,
}
impl StartRelease {
    pub fn new(registration: i32, key: Shortcut, now: std::time::Instant) -> Self {
        Self {
            registration,
            key,
            epoch: start_epoch(),
            started: now,
            released: None,
        }
    }
    // None keeps waiting; Some(false) expires without firing.
    pub fn poll(
        &mut self,
        now: std::time::Instant,
        mut down: impl FnMut(u16) -> bool,
    ) -> Option<bool> {
        if down(self.key.key)
            || [0xA0, 0xA1, 0xA2, 0xA3, 0xA4, 0xA5, 0x5B, 0x5C]
                .into_iter()
                .any(&mut down)
        {
            self.released = None;
        } else {
            self.released.get_or_insert(now);
        }
        if self.released.is_some_and(|at| {
            now.saturating_duration_since(at) >= std::time::Duration::from_millis(30)
        }) {
            Some(true)
        } else if now.saturating_duration_since(self.started) >= std::time::Duration::from_secs(5) {
            Some(false)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn late_automatic_shortcut_cannot_restart_after_ui_stop_or_binding_change() {
        use crate::AppCommand;
        for command in [
            AppCommand::Start,
            AppCommand::StopAutomatic,
            AppCommand::ToggleRunning,
            AppCommand::Stop,
            AppCommand::BindingChanged,
            AppCommand::Exit,
        ] {
            let epoch = std::sync::atomic::AtomicU64::new(7);
            assert_eq!(route_with_epoch(command, &epoch), Some(command));
            let resume = AppCommand::ResumeAutomatic {
                epoch: 7,
                generation: 3,
                run: 256,
            };
            assert_eq!(route_with_epoch(resume, &epoch), None);
            assert_eq!(
                route_with_epoch(AppCommand::StartAutomaticShortcut(7), &epoch),
                None
            );
            assert_eq!(
                route_with_epoch(AppCommand::StartAutomaticShortcut(8), &epoch),
                Some(AppCommand::Start)
            );
            assert_eq!(
                route_with_epoch(AppCommand::StartAutomaticShortcut(8), &epoch),
                None
            );
        }
    }

    #[test]
    fn defaults_migrate_and_all_four_custom_or_cleared_keys_round_trip() {
        let old: AppPreferences =
            serde_json::from_str(r#"{"image_monitor_shortcut":{"key":134,"modifiers":0}}"#)
                .unwrap();
        assert_eq!(old.automatic_shortcut, Some(LEFT_ALT));
        assert_eq!(
            old.profile_shortcut,
            Some(Shortcut {
                key: 0x5A,
                modifiers: 2
            })
        );
        assert_eq!(
            old.repeat_shortcut,
            Some(Shortcut {
                key: 0x5A,
                modifiers: 6
            })
        );
        assert_eq!(
            old.image_monitor_shortcut,
            Some(Shortcut {
                key: 134,
                modifiers: 0
            })
        );
        let mut custom = old;
        for (index, action) in Action::ALL.into_iter().enumerate() {
            action.set(
                &mut custom,
                Some(Shortcut {
                    key: 0x70 + index as u16,
                    modifiers: 2,
                }),
            );
        }
        let mut roundtrip: AppPreferences =
            serde_json::from_str(&serde_json::to_string(&custom).unwrap()).unwrap();
        roundtrip.sanitize();
        assert_eq!(roundtrip, custom);
        for action in Action::ALL {
            action.set(&mut custom, None);
        }
        let mut cleared: AppPreferences =
            serde_json::from_str(&serde_json::to_string(&custom).unwrap()).unwrap();
        cleared.sanitize();
        assert!(entries(&cleared).is_empty());
    }
    #[test]
    fn validates_cross_control_task_and_system_conflicts() {
        let mut prefs = AppPreferences::default();
        let mut book = crate::workflow::TaskBook::default();
        assert!(validate(&prefs, &book).is_ok());
        prefs.image_monitor_shortcut = prefs.profile_shortcut;
        assert!(validate(&prefs, &book).is_err());
        prefs.image_monitor_shortcut = Some(Shortcut {
            key: 0x70,
            modifiers: 0,
        });
        book.tasks.push(crate::workflow::Task {
            shortcut: prefs.image_monitor_shortcut,
            ..Default::default()
        });
        assert!(validate(&prefs, &book).is_err());
        for (key, modifiers) in [
            (0x20, 3),
            (0x73, 1),
            (0x09, 1),
            (0x20, 1),
            (0x51, 8),
            (0x51, 0),
            (0x1b, 2),
        ] {
            assert!(validate_key(Shortcut { key, modifiers }).is_err());
        }
        // Reassigning default controls makes their old chords ordinary usable keys.
        prefs.profile_shortcut = None;
        prefs.repeat_shortcut = None;
        assert!(!entries(&prefs).iter().any(|(_, key)| key.key == 0x5A));
        assert!(Shortcut {
            key: 0x5A,
            modifiers: 2
        }
        .validate()
        .is_ok());
    }
    #[test]
    fn automatic_chord_waits_for_release_and_expires_without_firing() {
        let now = std::time::Instant::now();
        let key = Shortcut {
            key: 0x51,
            modifiers: 1,
        };
        let mut gate = StartRelease::new(1001, key, now);
        assert_eq!(gate.poll(now, |k| k == 0xA4), None);
        assert_eq!(
            gate.poll(now + std::time::Duration::from_millis(100), |_| false),
            None
        );
        assert_eq!(
            gate.poll(now + std::time::Duration::from_millis(130), |_| false),
            Some(true)
        );
        let mut gate = StartRelease::new(1001, key, now);
        assert_eq!(
            gate.poll(now + std::time::Duration::from_secs(5), |k| k == 0xA4),
            Some(false)
        );
    }
}
