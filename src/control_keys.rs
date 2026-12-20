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

// Read the serial and its source together. A listening navigator can adopt
// its own queued resume, but never a user toggle with the same next serial.
#[derive(Default)]
struct StartState {
    epoch: u64,
    resumed_by: Option<u64>,
}
static START: parking_lot::Mutex<StartState> = parking_lot::Mutex::new(StartState {
    epoch: 0,
    resumed_by: None,
});
pub fn start_epoch() -> u64 {
    START.lock().epoch
}
impl StartState {
    fn advance(&mut self, run: Option<u64>) {
        self.epoch = self.epoch.wrapping_add(1);
        self.resumed_by = run;
    }
    fn resumed(&self, epoch: u64, run: u64) -> bool {
        self.epoch == epoch.wrapping_add(1) && self.resumed_by == Some(run)
    }
}
pub(crate) fn resumed_by(epoch: u64, run: u64) -> bool {
    START.lock().resumed(epoch, run)
}
fn invalidate_start() {
    START.lock().advance(None);
}
pub fn route_command(command: crate::AppCommand) -> Option<crate::AppCommand> {
    route_with_epoch(command, &mut START.lock())
}
fn route_with_epoch(
    command: crate::AppCommand,
    state: &mut StartState,
) -> Option<crate::AppCommand> {
    use crate::AppCommand;
    match command {
        AppCommand::StartAutomaticShortcut(epoch) | AppCommand::ResumeAutomatic { epoch, .. }
            if state.epoch != epoch =>
        {
            return None
        }
        AppCommand::ResumeAutomatic { run, .. } => state.advance(Some(run)),
        AppCommand::StartAutomaticShortcut(_) => {
            state.advance(None);
            return Some(AppCommand::Start);
        }
        AppCommand::Start
        | AppCommand::StopAutomatic
        | AppCommand::ToggleRunning
        | AppCommand::Stop
        | AppCommand::BindingChanged
        | AppCommand::Exit => state.advance(None),
        _ => {}
    }
    Some(command)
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
    fn only_the_exact_navigation_resume_is_not_a_manual_override() {
        use crate::AppCommand;
        let mut state = StartState::default();
        let resume = AppCommand::ResumeAutomatic {
            epoch: 0,
            generation: 3,
            run: 17,
        };
        assert_eq!(route_with_epoch(resume, &mut state), Some(resume));
        assert!(state.resumed(0, 17));
        assert!(!state.resumed(0, 18));
        assert_eq!(route_with_epoch(resume, &mut state), None);
        assert!(state.resumed(0, 17));
        route_with_epoch(AppCommand::StopAutomatic, &mut state);
        assert!(!state.resumed(0, 17));
        assert!(!state.resumed(1, 17));
    }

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
            let mut epoch = StartState {
                epoch: 7,
                resumed_by: None,
            };
            assert_eq!(route_with_epoch(command, &mut epoch), Some(command));
            let resume = AppCommand::ResumeAutomatic {
                epoch: 7,
                generation: 3,
                run: 256,
            };
            assert_eq!(route_with_epoch(resume, &mut epoch), None);
            assert_eq!(
                route_with_epoch(AppCommand::StartAutomaticShortcut(7), &mut epoch),
                None
            );
            assert_eq!(
                route_with_epoch(AppCommand::StartAutomaticShortcut(8), &mut epoch),
                Some(AppCommand::Start)
            );
            assert_eq!(
                route_with_epoch(AppCommand::StartAutomaticShortcut(8), &mut epoch),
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
