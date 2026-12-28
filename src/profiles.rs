use crate::config::{self, AppPreferences, Config};
use anyhow::{bail, Context, Result};
use parking_lot::{Mutex, RwLock};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

enum ProfileCommand {
    Next,
    Load(String),
    SaveAs(String),
    Delete(String),
    Autosave,
    ScheduleSave,
    Flush(Sender<std::result::Result<(), String>>),
    Shutdown,
}

#[derive(Clone)]
pub struct ProfileHandle {
    sender: Sender<ProfileCommand>,
    // A GUI frame and a background switch must not mix two profiles' edits/saves.
    pub edit_gate: Arc<Mutex<()>>,
    revision: Arc<AtomicU64>,
    names: Arc<RwLock<Vec<String>>>,
    autosave_pending: Arc<AtomicBool>,
    context: Arc<OnceLock<egui::Context>>,
}

impl ProfileHandle {
    #[cfg(test)]
    pub(crate) fn for_layout_test(name: &str) -> Self {
        let (sender, _) = mpsc::channel();
        Self {
            sender,
            edit_gate: Arc::new(Mutex::new(())),
            revision: Arc::new(AtomicU64::new(0)),
            names: Arc::new(RwLock::new(vec![name.to_owned()])),
            autosave_pending: Arc::new(AtomicBool::new(false)),
            context: Arc::new(OnceLock::new()),
        }
    }

    pub fn request_next(&self) -> bool {
        self.sender.send(ProfileCommand::Next).is_ok()
    }

    pub fn load(&self, name: String) {
        let _ = self.sender.send(ProfileCommand::Load(name));
    }

    pub fn save_as(&self, name: String) {
        let _ = self.sender.send(ProfileCommand::SaveAs(name));
    }

    pub fn delete(&self, name: String) {
        let _ = self.sender.send(ProfileCommand::Delete(name));
    }

    // Schedule at most one follow-up snapshot. The worker owns the deadline,
    // so a final edit is saved even if no further UI frame is requested.
    pub fn schedule_save(&self) {
        if !self.autosave_pending.swap(true, Ordering::AcqRel)
            && self.sender.send(ProfileCommand::ScheduleSave).is_err()
        {
            self.autosave_pending.store(false, Ordering::Release);
        }
    }

    pub fn request_autosave(&self) {
        if !self.autosave_pending.swap(true, Ordering::AcqRel)
            && self.sender.send(ProfileCommand::Autosave).is_err()
        {
            self.autosave_pending.store(false, Ordering::Release);
        }
    }

    pub fn flush(&self) -> Receiver<std::result::Result<(), String>> {
        let (reply, reply_rx) = mpsc::channel();
        let _ = self.sender.send(ProfileCommand::Flush(reply));
        reply_rx
    }

    pub fn names(&self) -> Vec<String> {
        self.names.read().clone()
    }

    pub fn revision(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }

    pub fn attach_context(&self, context: egui::Context) {
        let _ = self.context.set(context);
    }
}

pub struct ProfileSwitcher {
    handle: ProfileHandle,
    worker: Option<JoinHandle<()>>,
}

impl ProfileSwitcher {
    pub fn spawn(
        config: Arc<RwLock<Config>>,
        tasks: Arc<RwLock<crate::workflow::TaskBook>>,
        preferences: Arc<RwLock<AppPreferences>>,
        status: Arc<RwLock<String>>,
    ) -> Result<Self> {
        let (sender, receiver) = mpsc::channel();
        let handle = ProfileHandle {
            sender,
            edit_gate: Arc::new(Mutex::new(())),
            revision: Arc::new(AtomicU64::new(0)),
            names: Arc::new(RwLock::new(config::list_config_names().unwrap_or_default())),
            autosave_pending: Arc::new(AtomicBool::new(false)),
            context: Arc::new(OnceLock::new()),
        };
        let shared = handle.clone();
        let saved_config = config.read().clone();
        let saved_preferences = preferences.read().clone();
        let saved_tasks = tasks.read().clone();
        let worker = thread::Builder::new()
            .name("profile-switcher".to_owned())
            .spawn(move || {
                let mut store = Store {
                    tasks,
                    saved_tasks,
                    saved_config,
                    saved_preferences,
                    config,
                    preferences,
                };
                let mut save_at: Option<Instant> = None;
                loop {
                    crate::workflow::platform::expire_shared_frame();
                    // A hidden viewport may never ask for autosave. Flush just
                    // the small count file on this existing worker, without
                    // saving PNGs or spawning another background thread.
                    if let Err(error) = crate::monitor::counts::flush(false) {
                        crate::logging::log_error("image_monitor_counts", &error);
                        *status.write() = format!("识图次数保存失败：{error:#}");
                    }
                    let wait = save_at.map_or(Duration::from_secs(5), |at| {
                        at.saturating_duration_since(Instant::now())
                    });
                    let command = match receiver.recv_timeout(wait) {
                        Ok(command) => command,
                        Err(mpsc::RecvTimeoutError::Timeout) if save_at.is_some() => {
                            ProfileCommand::Autosave
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    };
                    let started = Instant::now();
                    let (operation, result) = match command {
                        ProfileCommand::Shutdown => {
                            if let Err(error) = crate::monitor::counts::flush(true) {
                                crate::logging::log_error("image_monitor_counts", &error);
                            }
                            if let Err(error) = store.flush(&shared) {
                                crate::logging::log_error("profile_shutdown_save", &error);
                            }
                            break;
                        }
                        ProfileCommand::ScheduleSave => {
                            save_at = Some(Instant::now() + Duration::from_millis(750));
                            continue;
                        }
                        ProfileCommand::Autosave => {
                            save_at = None;
                            // Clear before the snapshot: edits arriving during disk I/O
                            // must enqueue another save instead of being lost.
                            shared.autosave_pending.store(false, Ordering::Release);
                            let result = store.flush(&shared);
                            if result.is_ok() {
                                continue;
                            }
                            ("保存配置", result.map(|_| None))
                        }
                        ProfileCommand::Flush(reply) => {
                            let counts = crate::monitor::counts::flush(true);
                            let _ = reply.send(
                                store
                                    .flush(&shared)
                                    .and(counts)
                                    .map_err(|error| format!("{error:#}")),
                            );
                            crate::window::wake_own_main_window();
                            if let Some(context) = shared.context.get() {
                                context.request_repaint();
                            }
                            continue;
                        }
                        ProfileCommand::Next => ("切换配置", store.switch_next(&shared)),
                        ProfileCommand::Load(name) => ("加载配置", store.load(&shared, &name)),
                        ProfileCommand::SaveAs(name) => ("保存配置", store.save_as(&shared, &name)),
                        ProfileCommand::Delete(name) => ("删除配置", store.delete(&shared, &name)),
                    };
                    match result {
                        Ok(Some((message, changed_profile))) => {
                            *status.write() = message;
                            if let Some(name) = changed_profile {
                                crate::logging::log_event(
                                    "profile_switch",
                                    &format!(
                                        "selected={name} elapsed_ms={}",
                                        started.elapsed().as_millis()
                                    ),
                                );
                            }
                        }
                        Ok(None) => {}
                        Err(error) => {
                            crate::logging::log_error("profile_store", &error);
                            let message = format!("{operation}失败: {error:#}");
                            let mut status = status.write();
                            if *status == message {
                                continue;
                            }
                            *status = message;
                        }
                    }
                    // Waking the UI is only for presentation; switching and persistence
                    // above work even if a hidden viewport never renders another frame.
                    if let Some(context) = shared.context.get() {
                        context.request_repaint();
                    }
                }
                crate::logging::log_event("profile_switcher", "stopped");
            })
            .context("无法启动配置切换线程")?;
        Ok(Self {
            handle,
            worker: Some(worker),
        })
    }

    pub fn handle(&self) -> ProfileHandle {
        self.handle.clone()
    }
}

impl Drop for ProfileSwitcher {
    fn drop(&mut self) {
        let _ = self.handle.sender.send(ProfileCommand::Shutdown);
        if let Some(worker) = self.worker.take() {
            if worker.join().is_err() {
                crate::logging::log_error("profile_switcher", &"worker panicked");
            }
        }
    }
}

type OperationResult = Result<Option<(String, Option<String>)>>;

struct Store {
    tasks: Arc<RwLock<crate::workflow::TaskBook>>,
    saved_tasks: crate::workflow::TaskBook,
    config: Arc<RwLock<Config>>,
    preferences: Arc<RwLock<AppPreferences>>,
    saved_config: Config,
    saved_preferences: AppPreferences,
}

impl Store {
    fn snapshot(&self, shared: &ProfileHandle) -> (Config, AppPreferences) {
        let _edit = shared.edit_gate.lock();
        (self.config.read().clone(), self.preferences.read().clone())
    }

    fn save_edits(&mut self, current: &Config, name: &str) -> Result<()> {
        if current != &self.saved_config {
            config::save_config_snapshot(name, current, false)?;
            self.saved_config = current.clone();
        }
        Ok(())
    }

    fn save_preferences(&mut self, value: &AppPreferences) -> Result<()> {
        if value != &self.saved_preferences {
            config::save_preferences(value)?;
            self.saved_preferences = value.clone();
        }
        Ok(())
    }

    fn flush(&mut self, shared: &ProfileHandle) -> Result<()> {
        // Do not clone templates and task lists on unchanged autosave ticks.
        // Release the editor and read locks before any disk access.
        let (current, preferences, tasks) = {
            let _edit = shared.edit_gate.lock();
            let current = {
                let config = self.config.read();
                (*config != self.saved_config).then(|| config.clone())
            };
            let preferences = self.preferences.read().clone();
            let tasks = self.tasks.read();
            (
                current,
                preferences,
                (*tasks != self.saved_tasks).then(|| tasks.clone()),
            )
        };
        let mut errors = Vec::new();
        if let Some(current) = current {
            if let Err(error) = self.save_edits(&current, &preferences.selected_config) {
                errors.push(format!("按键配置：{error:#}"));
            }
        }
        if let Some(tasks) = tasks {
            match crate::workflow::store::save(&tasks) {
                Ok(()) => self.saved_tasks = tasks,
                Err(error) => errors.push(format!("任务：{error:#}")),
            }
        }
        if let Err(error) = self.save_preferences(&preferences) {
            errors.push(format!("设置：{error:#}"));
        }
        if !errors.is_empty() {
            bail!(errors.join("；"));
        }
        Ok(())
    }

    fn select(
        &mut self,
        shared: &ProfileHandle,
        before: &(Config, AppPreferences),
        name: &str,
        mut next: Config,
    ) -> Result<AppPreferences> {
        let _edit = shared.edit_gate.lock();
        let mut configuration = self.config.write();
        let mut preferences = self.preferences.write();
        if *configuration != before.0 || preferences.selected_config != before.1.selected_config {
            bail!("处理期间按键配置已编辑，未覆盖，请重试");
        }
        next.workflow = Default::default();
        self.saved_config = next.clone();
        *configuration = next;
        preferences.selected_config = name.to_owned();
        shared.revision.fetch_add(1, Ordering::Release);
        crate::resident::profile_changed();
        Ok(preferences.clone())
    }

    fn switch_next(&mut self, shared: &ProfileHandle) -> OperationResult {
        let names = config::list_config_names()?;
        *shared.names.write() = names.clone();
        if names.len() < 2 {
            return Ok(None);
        }
        let before = self.snapshot(shared);
        let index = names
            .iter()
            .position(|name| name.eq_ignore_ascii_case(&before.1.selected_config))
            .map_or(0, |index| (index + 1) % names.len());
        self.load_snapshot(shared, before, &names[index])
    }

    fn load(&mut self, shared: &ProfileHandle, name: &str) -> OperationResult {
        self.load_snapshot(shared, self.snapshot(shared), name)
    }

    fn load_snapshot(
        &mut self,
        shared: &ProfileHandle,
        before: (Config, AppPreferences),
        name: &str,
    ) -> OperationResult {
        let name = config::existing_config_name(name)?;
        self.save_edits(&before.0, &before.1.selected_config)?;
        let next = config::load_named_config(&name)?;
        let preferences = self.select(shared, &before, &name, next)?;
        self.save_preferences(&preferences)
            .context("已加载按键，无法保存上次选中的配置")?;
        Ok(Some((format!("已加载配置 [{name}]"), Some(name))))
    }

    fn save_as(&mut self, shared: &ProfileHandle, name: &str) -> OperationResult {
        let before = self.snapshot(shared);
        let mut sanitized = before.0.clone();
        sanitized.sanitize();
        let name = config::save_config_snapshot(name, &sanitized, true)?;
        *shared.names.write() = config::list_config_names()?;
        let preferences = self
            .select(shared, &before, &name, sanitized)
            .context("快照已写入，但未替换刚编辑的内容")?;
        self.save_preferences(&preferences)
            .context("配置已保存，无法保存上次选中的配置")?;
        Ok(Some((format!("配置已保存 [{name}]"), None)))
    }

    fn delete(&mut self, shared: &ProfileHandle, name: &str) -> OperationResult {
        let name = config::existing_config_name(name)?;
        if name == config::DEFAULT_CONFIG_NAME {
            bail!("默认配置不能删除");
        }
        let before = self.snapshot(shared);
        let active = config::existing_config_name(&before.1.selected_config).ok();
        if active.as_deref() == Some(name.as_str()) {
            // Verify the fallback and save edits before changing selection or deleting anything.
            let next = config::load_named_config(config::DEFAULT_CONFIG_NAME)?;
            self.save_edits(&before.0, &before.1.selected_config)?;
            let preferences = self.select(shared, &before, config::DEFAULT_CONFIG_NAME, next)?;
            self.save_preferences(&preferences)?;
        }
        config::delete_named_config(&name)?;
        *shared.names.write() = config::list_config_names()?;
        Ok(Some((format!("已删除配置 [{name}]"), None)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn queued_switches_preserve_edits_without_gui_and_reject_invalid_destination() {
        let root = std::env::temp_dir().join(format!("AutoKeyProfiles{}", fastrand::u64(..)));
        let previous = std::env::var_os("AUTOKEY_APPDATA_ROOT");
        std::env::set_var("AUTOKEY_APPDATA_ROOT", &root);
        struct Cleanup(std::path::PathBuf, Option<std::ffi::OsString>);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                match &self.1 {
                    Some(value) => std::env::set_var("AUTOKEY_APPDATA_ROOT", value),
                    None => std::env::remove_var("AUTOKEY_APPDATA_ROOT"),
                }
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let store = root.join("AutoKey");
        let unrelated = root.join("other").join("configs");
        let _cleanup = Cleanup(root, previous);
        assert_eq!(config::app_directory(), store);
        std::fs::create_dir_all(&unrelated).unwrap();
        std::fs::write(unrelated.join("outside.json"), "{}").unwrap();
        std::fs::create_dir_all(&store).unwrap();
        std::fs::write(store.join("config.json"), r#"{"max_loops":17}"#).unwrap();
        config::initialize_store().unwrap();
        assert_eq!(
            config::list_config_names().unwrap(),
            [config::DEFAULT_CONFIG_NAME]
        );
        assert_eq!(
            config::load_named_config(config::DEFAULT_CONFIG_NAME).unwrap(),
            Config::default()
        );
        let corrupt = config::config_directory().join("待修复.json");
        std::fs::write(&corrupt, "invalid").unwrap();
        let migrated = crate::workflow::store::load().unwrap();
        assert!(migrated.tasks.is_empty());
        assert!(crate::workflow::store::migration_note().contains("待修复"));
        let repaired = Config {
            workflow: crate::workflow::TaskBook {
                tasks: vec![crate::workflow::Task {
                    name: "保留的旧任务".into(),
                    ..Default::default()
                }],
            },
            ..Default::default()
        };
        std::fs::write(&corrupt, serde_json::to_vec(&repaired).unwrap()).unwrap();
        assert_eq!(
            crate::workflow::store::load().unwrap().tasks[0].name,
            "保留的旧任务"
        );
        assert!(crate::workflow::store::migration_note().is_empty());
        std::fs::remove_file(corrupt).unwrap();
        let config = Arc::new(RwLock::new(Config::default()));
        for name in ["a", "b"] {
            config::save_named_config(name, &config).unwrap();
        }
        let preferences = Arc::new(RwLock::new(AppPreferences::default()));
        let status = Arc::new(RwLock::new(String::new()));
        let tasks = Arc::new(RwLock::new(crate::workflow::TaskBook::default()));
        let worker = ProfileSwitcher::spawn(
            config.clone(),
            tasks.clone(),
            preferences.clone(),
            status.clone(),
        )
        .unwrap();
        tasks.write().tasks.push(crate::workflow::Task {
            name: "独立任务".into(),
            repeat_count: 2,
            ..Default::default()
        });
        let handle = worker.handle();
        // The last edit must persist even if the viewport never repaints.
        handle.schedule_save();
        tasks.write().tasks[0].repeat_count = 3;
        handle.schedule_save();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let saved = std::fs::read(config::app_directory().join("tasks.json"))
                .ok()
                .and_then(|data| serde_json::from_slice::<crate::workflow::TaskBook>(&data).ok());
            if saved.as_ref() == Some(&*tasks.read()) {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "scheduled save did not persist the last edit"
            );
            thread::sleep(Duration::from_millis(20));
        }
        tasks.write().tasks[0].repeat_count = 2;
        let edit = handle.edit_gate.lock();
        for _ in 0..20 {
            assert!(handle.request_next());
        }
        assert_eq!(handle.revision(), 0);
        drop(edit);
        let deadline = Instant::now() + Duration::from_secs(5);
        while handle.revision() < 20 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(handle.revision(), 20, "each queued press must be processed");
        assert_eq!(tasks.read().tasks[0].name, "独立任务");
        handle
            .flush()
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        {
            let _edit = handle.edit_gate.lock();
            let persisted: crate::workflow::TaskBook = serde_json::from_slice(
                &std::fs::read(config::app_directory().join("tasks.json")).unwrap(),
            )
            .unwrap();
            assert_eq!(persisted, *tasks.read());
            assert_eq!(preferences.read().selected_config, "b");
            assert_eq!(config::load_preferences().selected_config, "b");
            config.write().keys[0].base_delay = 777;
        }
        assert!(handle.request_next());
        let deadline = Instant::now() + Duration::from_secs(5);
        while handle.revision() < 21 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(handle.revision(), 21);
        handle
            .flush()
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(
            config::load_named_config("b").unwrap().keys[0].base_delay,
            777
        );
        assert_eq!(
            config::load_preferences().selected_config,
            config::DEFAULT_CONFIG_NAME
        );
        let before = config.read().clone();
        std::fs::write(config::config_directory().join("a.json"), "invalid JSON").unwrap();
        assert!(handle.request_next());
        // Drain the failed switch before corrupting its source. Otherwise its
        // pending save can race with the fixture and overwrite the corruption.
        handle
            .flush()
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        // Even a failed automatic-profile save must not suppress task persistence.
        config.write().keys[0].base_delay = 888;
        std::fs::write(
            config::config_directory().join(format!("{}.json", config::DEFAULT_CONFIG_NAME)),
            "invalid JSON",
        )
        .unwrap();
        tasks.write().tasks[0].name = "独立保存成功".into();
        tasks.write().tasks[0].repeat_count = 1;
        assert!(handle
            .flush()
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .is_err());
        let saved: crate::workflow::TaskBook = serde_json::from_slice(
            &std::fs::read(config::app_directory().join("tasks.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(saved.tasks[0].name, "独立保存成功");
        assert_eq!(saved.tasks[0].repeat_count, 1);
        // Restore the automatic snapshot so the remaining assertions test switching.
        *config.write() = before.clone();
        drop(worker); // drains all prior requests before shutting down
        assert_eq!(handle.revision(), 21);
        assert_eq!(*config.read(), before);
        assert_eq!(
            preferences.read().selected_config,
            config::DEFAULT_CONFIG_NAME
        );
        assert!(status.read().contains("切换配置失败"));

        // Simulate an unwritable source profile: replacing a directory with a
        // JSON file cannot succeed. Failed save must not apply or delete anything.
        let default_path =
            config::config_directory().join(format!("{}.json", config::DEFAULT_CONFIG_NAME));
        std::fs::remove_file(&default_path).unwrap();
        std::fs::create_dir(&default_path).unwrap();
        let worker = ProfileSwitcher::spawn(
            config.clone(),
            Arc::new(RwLock::new(Default::default())),
            preferences.clone(),
            status.clone(),
        )
        .unwrap();
        let handle = worker.handle();
        config.write().keys[0].base_delay = 888;
        handle.load("b".into());
        assert!(handle
            .flush()
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .is_err());
        assert_eq!(config.read().keys[0].base_delay, 888);
        assert_eq!(
            preferences.read().selected_config,
            config::DEFAULT_CONFIG_NAME
        );
        assert_eq!(handle.revision(), 0);
        assert!(default_path.is_dir());
        assert!(status.read().contains("加载配置失败"));
        drop(worker);

        std::fs::remove_dir(&default_path).unwrap();
        std::fs::write(&default_path, "damaged default").unwrap();
        config::initialize_store().unwrap();
        assert_eq!(
            std::fs::read_to_string(&default_path).unwrap(),
            "damaged default"
        );

        let worker = ProfileSwitcher::spawn(
            config.clone(),
            Arc::new(RwLock::new(Default::default())),
            preferences.clone(),
            status.clone(),
        )
        .unwrap();
        let handle = worker.handle();
        handle
            .flush()
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(
            std::fs::read_to_string(&default_path).unwrap(),
            "damaged default"
        );
        handle.load("B.".into());
        handle
            .flush()
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(preferences.read().selected_config, "b");
        handle.delete("B.".into());
        handle
            .flush()
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(preferences.read().selected_config, "b");
        assert!(config::config_directory().join("b.json").exists());
        assert!(status.read().contains("删除配置失败"));
        // Overlay shutdown comes after the GUI's last flush. Final preference
        // changes still persist, including a hidden overlay on a left monitor.
        {
            let mut preferences = preferences.write();
            preferences.overlay_visible = false;
            preferences.overlay_position = Some([-1250, 200]);
        }
        drop(worker);
        let restored = config::load_preferences();
        assert!(!restored.overlay_visible);
        assert_eq!(restored.overlay_position, Some([-1250, 200]));
        let worker = ProfileSwitcher::spawn(
            config.clone(),
            Arc::new(RwLock::new(Default::default())),
            preferences.clone(),
            status.clone(),
        )
        .unwrap();
        preferences.write().overlay_visible = true;
        drop(worker);
        assert!(config::load_preferences().overlay_visible);
        assert_eq!(
            config::load_preferences().overlay_position,
            Some([-1250, 200])
        );
    }
}
