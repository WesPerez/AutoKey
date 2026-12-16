//! Independent image monitoring, including while the main window is in the tray.
use super::*;
use crate::{config::AppPreferences, profiles::ProfileHandle};
use std::sync::mpsc::{self, Sender};

enum Command {
    Toggle(&'static str),
    Exit,
}
static COMMANDS: once_cell::sync::Lazy<Mutex<Option<Sender<Command>>>> =
    once_cell::sync::Lazy::new(Default::default);
static ENABLED: AtomicBool = AtomicBool::new(false);

pub fn enabled() -> bool {
    ENABLED.load(Ordering::Acquire)
}
pub fn toggle(source: &'static str) {
    if let Some(sender) = COMMANDS.lock().as_ref() {
        let _ = sender.send(Command::Toggle(source));
    }
}

pub struct Controller {
    sender: Sender<Command>,
    worker: Option<JoinHandle<()>>,
}
impl Controller {
    pub fn start(
        config: Arc<RwLock<Config>>,
        preferences: Arc<RwLock<AppPreferences>>,
        profiles: ProfileHandle,
        binding: Arc<WindowBinding>,
    ) -> Result<Self> {
        Self::start_with(
            config,
            preferences,
            profiles,
            binding,
            Session::start,
            Session::is_finished,
        )
    }

    fn start_with<S: Send + 'static>(
        config: Arc<RwLock<Config>>,
        preferences: Arc<RwLock<AppPreferences>>,
        profiles: ProfileHandle,
        binding: Arc<WindowBinding>,
        mut start: impl FnMut(
                String,
                Arc<RwLock<Config>>,
                Arc<RwLock<AppPreferences>>,
                Arc<Mutex<()>>,
                Arc<WindowBinding>,
                BindingSnapshot,
            ) -> Result<S>
            + Send
            + 'static,
        finished: impl Fn(&S) -> bool + Send + 'static,
    ) -> Result<Self> {
        let (sender, receiver) = mpsc::channel();
        ENABLED.store(
            preferences.read().image_monitor_background,
            Ordering::Release,
        );
        let worker = thread::Builder::new()
            .name("image-monitor-control".into())
            .spawn(move || {
                let mut session = None;
                let mut identity = None;
                loop {
                    let (enabled, profile) = {
                        let _edit = profiles.edit_gate.lock();
                        let prefs = preferences.read();
                        (
                            prefs.image_monitor_background,
                            prefs.selected_config.clone(),
                        )
                    };
                    ENABLED.store(enabled, Ordering::Release);
                    let snapshot = binding.snapshot().filter(|s| binding.is_current(s));
                    let desired = enabled
                        .then(|| snapshot.as_ref().map(|s| (profile.clone(), s.generation())))
                        .flatten();
                    if identity != desired || session.as_ref().is_some_and(&finished) {
                        drop(session.take());
                        identity = None;
                    }
                    if let Some(desired) = desired {
                        if session.is_none() {
                            match start(
                                profile.clone(),
                                config.clone(),
                                preferences.clone(),
                                profiles.edit_gate.clone(),
                                binding.clone(),
                                snapshot.unwrap(),
                            ) {
                                Ok(active) => {
                                    session = Some(active);
                                    identity = Some(desired);
                                }
                                Err(error) => {
                                    STATUS.write().message = format!("识图启动失败：{error}");
                                    crate::logging::log_error("image_monitor_start", &error);
                                }
                            }
                        }
                    } else {
                        let mut status = STATUS.write();
                        status.profile = profile;
                        status.active = false;
                        status.message = if enabled {
                            "后台识图已开启 · 等待绑定应用"
                        } else {
                            "后台识图已关闭"
                        }
                        .into();
                    }
                    match receiver.recv_timeout(Duration::from_millis(500)) {
                        Ok(Command::Exit) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Ok(Command::Toggle(source)) => {
                            {
                                let _edit = profiles.edit_gate.lock();
                                let mut prefs = preferences.write();
                                prefs.image_monitor_background = !prefs.image_monitor_background;
                                ENABLED.store(prefs.image_monitor_background, Ordering::Release);
                            }
                            crate::logging::log_event(
                                "background_monitor",
                                &format!(
                                    "event=toggle source={source} enabled={}",
                                    self::enabled()
                                ),
                            );
                            profiles.request_autosave();
                            crate::window::wake_own_main_window();
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                    }
                }
                drop(session);
            })?;
        *COMMANDS.lock() = Some(sender.clone());
        Ok(Self {
            sender,
            worker: Some(worker),
        })
    }
}
impl Drop for Controller {
    fn drop(&mut self) {
        *COMMANDS.lock() = None;
        let _ = self.sender.send(Command::Exit);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::tests::HiddenWindow;
    use windows::Win32::Foundation::HWND;

    #[test]
    fn restored_background_waits_for_binding_and_toggles_without_duplicate_sessions() {
        struct Active(Sender<String>);
        impl Drop for Active {
            fn drop(&mut self) {
                self.0.send("stopped".into()).unwrap();
            }
        }
        let root = HiddenWindow::create(HWND::default());
        let binding = Arc::new(WindowBinding::default());
        let original = AppPreferences {
            image_monitor_background: true,
            image_monitor_shortcut: Some(crate::workflow::shortcut::Shortcut {
                key: 0x51,
                modifiers: 6,
            }),
            ..Default::default()
        };
        let restored = serde_json::from_str(&serde_json::to_string(&original).unwrap()).unwrap();
        let preferences = Arc::new(RwLock::new(restored));
        let profiles = ProfileHandle::for_layout_test("默认");
        let config = Arc::new(RwLock::new(Config::default()));
        let (events, observed) = mpsc::channel();
        let ended = Arc::new(AtomicBool::new(false));
        let check_ended = ended.clone();
        let controller = Controller::start_with(
            config,
            preferences.clone(),
            profiles.clone(),
            binding.clone(),
            move |profile, _, _, _, _, _| {
                events.send(format!("started:{profile}")).unwrap();
                Ok(Active(events.clone()))
            },
            move |_| check_ended.swap(false, Ordering::AcqRel),
        )
        .unwrap();
        let next = || observed.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(observed.recv_timeout(Duration::from_millis(600)).is_err());
        assert!(enabled());
        binding.bind_hidden_for_test(root.0);
        assert_eq!(next(), "started:默认");
        assert!(observed.recv_timeout(Duration::from_millis(600)).is_err());
        // A worker can end during a rapid A -> B -> A switch without the
        // controller ever observing B. Reap and restart at the same identity.
        ended.store(true, Ordering::Release);
        assert_eq!(next(), "stopped");
        assert_eq!(next(), "started:默认");
        // The tray and keyboard both call this exact toggle entrypoint.
        toggle("test");
        assert_eq!(next(), "stopped");
        assert!(!preferences.read().image_monitor_background);
        assert!(!enabled());
        toggle("test");
        assert_eq!(next(), "started:默认");
        {
            let _edit = profiles.edit_gate.lock();
            preferences.write().selected_config = "第二套".into();
        }
        assert_eq!(next(), "stopped");
        assert_eq!(next(), "started:第二套");
        binding.clear();
        assert_eq!(next(), "stopped");
        assert!(enabled());
        binding.bind_hidden_for_test(root.0);
        assert_eq!(next(), "started:第二套");
        drop(controller);
        assert_eq!(next(), "stopped");
        let saved: AppPreferences =
            serde_json::from_str(&serde_json::to_string(&*preferences.read()).unwrap()).unwrap();
        assert!(saved.image_monitor_background);
        assert_eq!(
            saved.image_monitor_shortcut,
            original.image_monitor_shortcut
        );
        assert!(root.key_message().is_none());
    }
}
