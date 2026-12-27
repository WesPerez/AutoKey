//! Local anonymous pipes isolate inference from hotkeys, automation and the UI.
//! Only the read-only recognition request can be replayed, never an alert.
use super::{
    model::{self, Backend},
    Scanner, MAX_TARGETS,
};
use anyhow::{ensure, Context, Result};
use image::RgbaImage;
use parking_lot::Mutex;
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    os::windows::{
        io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{HANDLE, WAIT_TIMEOUT},
    System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        },
        Threading::{TerminateProcess, WaitForSingleObject},
    },
};

type Term = (u64, String, bool);

// Private, non-inheritable job. The worker is still waiting for its config
// when attached. A parent crash closes the sole job handle even if an inference
// call never returns to the pipe reader.
fn child_job(child: &Child) -> windows::core::Result<OwnedHandle> {
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    unsafe {
        let job = CreateJobObjectW(None, None)?;
        let owner = OwnedHandle::from_raw_handle(job.0);
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            std::mem::size_of_val(&limits) as u32,
        )?;
        AssignProcessToJobObject(job, HANDLE(child.as_raw_handle()))?;
        Ok(owner)
    }
}

// A duplicate of our own child's process handle remains valid even if the
// PID is reused. Never look up or stop another process by name.
fn finish_child(handle: &OwnedHandle) {
    let process = HANDLE(handle.as_raw_handle());
    unsafe {
        if WaitForSingleObject(process, 1500) == WAIT_TIMEOUT {
            match TerminateProcess(process, 1) {
                Ok(()) => crate::logging::log_event(
                    "monitor_ocr_stop",
                    "timeout_ms=1500 terminated_stalled_worker",
                ),
                Err(error) => crate::logging::log_error("monitor_ocr_stop", &error),
            }
        }
    }
}

fn frame_bytes(w: u32, h: u32) -> Result<usize> {
    let n = u64::from(w) * u64::from(h);
    ensure!((1..=8_500_000).contains(&n), "截图尺寸异常");
    Ok(n as usize * 4)
}

#[derive(Default)]
pub(super) struct Pipe {
    input: Mutex<Option<ChildStdin>>,
    process: Mutex<Option<OwnedHandle>>,
    stopped: AtomicBool,
}

impl Pipe {
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        // A blocked write owns the input lock. In that case the process
        // handle lets us break the write without waiting for the lock.
        if let Some(mut input) = self
            .input
            .try_lock_for(std::time::Duration::from_millis(20))
        {
            drop(input.take());
        }
        if let Some(process) = self.process.lock().take() {
            finish_child(&process);
        }
    }

    fn check(&self, cancelled: &AtomicBool) -> Result<()> {
        ensure!(
            !self.stopped.load(Ordering::Acquire) && !cancelled.load(Ordering::Acquire),
            "文字检测已取消"
        );
        Ok(())
    }
}

struct Helper {
    child: Child,
    _job: Option<OwnedHandle>,
    pipe: Arc<Pipe>,
    output: BufReader<ChildStdout>,
    backend: Backend,
    completed: u64,
}

impl Helper {
    fn spawn(terms: &[Term], pipe: &Arc<Pipe>, backend: Backend, mut cmd: Command) -> Result<Self> {
        #[cfg(not(test))]
        cmd.arg("--monitor-ocr");
        #[cfg(test)]
        cmd.args([
            "--exact",
            "monitor::text::process::test_helper",
            "--ignored",
            "--nocapture",
            "--quiet",
        ])
        .env("AUTOKEY_PIPE_TEST", "1");
        if backend == Backend::Rten {
            cmd.env("AUTOKEY_OCR_BACKEND", "rten")
                .env("RTEN_NUM_THREADS", model::threads().to_string());
        }
        let config = serde_json::to_vec(terms)?;
        let mut owner = pipe.process.lock();
        ensure!(!pipe.stopped.load(Ordering::Acquire), "文字监控已停止");
        let mut child = cmd
            .creation_flags(0x0800_0000)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("无法启动本地文字识别")?;
        let job = child_job(&child)
            .map_err(|error| {
                // Some launchers prohibit nested jobs. Keep EOF and the
                // explicit stop timeout available even in those environments.
                crate::logging::log_error("monitor_ocr_job", &error);
            })
            .ok();
        let handle = match child.as_handle().try_clone_to_owned() {
            Ok(handle) => handle,
            Err(error) => {
                drop(child.stdin.take());
                let _ = child.wait();
                return Err(error.into());
            }
        };
        *owner = Some(handle);
        *pipe.input.lock() = child.stdin.take();
        drop(owner);
        let output = BufReader::new(child.stdout.take().unwrap());
        let helper = Self {
            child,
            _job: job,
            pipe: pipe.clone(),
            output,
            backend,
            completed: 0,
        };
        let mut guard = helper.pipe.input.lock();
        let input = guard.as_mut().context("文字监控已停止")?;
        input.write_all(&(config.len() as u32).to_le_bytes())?;
        input.write_all(&config)?;
        drop(guard);
        #[cfg(test)]
        let mut helper = helper;
        #[cfg(test)]
        loop {
            let mut line = String::new();
            ensure!(helper.output.read_line(&mut line)? > 0, "测试子进程未就绪");
            if line.trim_end().ends_with("OCR_READY") {
                break;
            }
        }
        Ok(helper)
    }

    fn scan(&mut self, frame: &RgbaImage) -> Result<Result<Vec<u64>>> {
        let payload_len = frame_bytes(frame.width(), frame.height())?;
        let mut header = [0u8; 8];
        header[..4].copy_from_slice(&frame.width().to_le_bytes());
        header[4..8].copy_from_slice(&frame.height().to_le_bytes());
        let mut guard = self.pipe.input.lock();
        let input = guard.as_mut().context("本地文字识别已停止")?;
        input.write_all(&header)?;
        input.write_all(&frame.as_raw()[..payload_len])?;
        drop(guard);
        let mut line = String::new();
        ensure!(self.output.read_line(&mut line)? > 0, "识别组件已退出");
        let found: Result<Vec<u64>, String> = serde_json::from_str(&line)?;
        self.completed += u64::from(found.is_ok());
        Ok(found.map_err(anyhow::Error::msg))
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        drop(self.pipe.input.lock().take());
        if let Some(process) = self.pipe.process.lock().take() {
            finish_child(&process);
        }
        if let Ok(status) = self.child.wait() {
            if !status.success() {
                crate::logging::log_event(
                    "monitor_ocr_exit",
                    &format!(
                        "backend={:?} child_pid={} completed_frames={} status={status}",
                        self.backend,
                        self.child.id(),
                        self.completed
                    ),
                );
            }
        }
    }
}

pub(super) struct Session {
    pipe: Arc<Pipe>,
    build: Option<u32>,
    backend: Backend,
    helper: Option<Helper>,
    failures: u8,
    retry_at: Option<Instant>,
}

impl Session {
    pub fn new(pipe: Arc<Pipe>, build: Option<u32>) -> Self {
        Self {
            pipe,
            build,
            backend: Backend::selected(build),
            helper: None,
            failures: 0,
            retry_at: None,
        }
    }

    fn attempt(&mut self, terms: &[Term], frame: &RgbaImage) -> Result<Vec<u64>> {
        if self.helper.is_none() {
            let child = Helper::spawn(
                terms,
                &self.pipe,
                self.backend,
                Command::new(std::env::current_exe()?),
            )?;
            crate::logging::log_event(
                "monitor_ocr_start",
                &format!(
                    "backend={:?} windows_build={} child_pid={}",
                    self.backend,
                    self.build.unwrap_or_default(),
                    child.child.id()
                ),
            );
            self.helper = Some(child);
        }
        self.helper
            .as_mut()
            .unwrap()
            .scan(frame)
            .context("文字识别进程通信失败")?
    }

    pub fn recognize(
        &mut self,
        terms: &[Term],
        frame: &RgbaImage,
        cancelled: &AtomicBool,
    ) -> Result<Vec<u64>> {
        // Reject invalid input before starting or retiring a healthy worker.
        frame_bytes(frame.width(), frame.height())?;
        self.pipe.check(cancelled)?;
        if let Some(at) = self.retry_at {
            let remaining = at.saturating_duration_since(Instant::now());
            ensure!(
                remaining.is_zero(),
                "文字识别将在 {} 秒后重试",
                remaining.as_secs() + 1
            );
        }
        // A failing native runtime must not be launched on every frame.
        // Switch once for this session and retry only the original pixels.
        loop {
            self.pipe.check(cancelled)?;
            match self.attempt(terms, frame) {
                Ok(ids) => {
                    if self.helper.as_ref().unwrap().completed == 1 {
                        crate::logging::log_event(
                            "monitor_ocr_ready",
                            &format!(
                                "backend={:?} prior_failures={}",
                                self.backend, self.failures
                            ),
                        );
                    }
                    self.failures = 0;
                    self.retry_at = None;
                    self.pipe.check(cancelled)?;
                    return Ok(ids);
                }
                Err(error) => {
                    self.helper = None;
                    self.pipe.check(cancelled)?;
                    if self.backend == Backend::WinMl {
                        self.backend = Backend::Rten;
                        crate::logging::log_event(
                            "monitor_ocr_fallback",
                            &format!("from=WinMl to=Rten error={error:#}"),
                        );
                        continue;
                    }
                    let delay = Duration::from_secs((1u64 << self.failures.min(5)).min(30));
                    self.failures = self.failures.saturating_add(1);
                    self.retry_at = Some(Instant::now() + delay);
                    crate::logging::log_event(
                        "monitor_ocr_retry",
                        &format!(
                            "backend={:?} failures={} retry_ms={} error={error:#}",
                            self.backend,
                            self.failures,
                            delay.as_millis()
                        ),
                    );
                    return Err(
                        error.context(format!("文字识别失败，{} 秒后重试", delay.as_secs()))
                    );
                }
            }
        }
    }
}

pub(crate) fn serve() -> Result<()> {
    use screen_watch_detector::detect::enter_background_work_mode;
    enter_background_work_mode();
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut header = [0; 4];
    input.read_exact(&mut header)?;
    let len = u32::from_le_bytes(header) as usize;
    ensure!(len <= 256 * 1024, "文字配置过大");
    let mut config = vec![0; len];
    input.read_exact(&mut config)?;
    let terms: Vec<Term> = serde_json::from_slice(&config)?;
    ensure!(
        !terms.is_empty()
            && terms.len() <= MAX_TARGETS
            && terms
                .iter()
                .all(|(_, s, _)| !s.is_empty() && s.len() <= 8192),
        "无效的文字配置"
    );
    let mut scanner = Scanner {
        terms,
        engine: None,
    };
    drop(input);
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = std::sync::mpsc::sync_channel(0);
    let signal = cancel.clone();
    let reader = std::thread::Builder::new()
        .name("ocr-input".into())
        .spawn(move || {
            let result = read_frames(tx);
            signal.store(true, std::sync::atomic::Ordering::Release);
            result
        })?;
    let mut previous = None;
    for frame in rx {
        #[cfg(test)]
        match std::env::var("AUTOKEY_TEST_OCR_FAULT").as_deref() {
            Ok("access_violation") => std::process::exit(0xc0000005u32 as i32),
            Ok("model_error") => {
                serde_json::to_writer(&mut output, &Result::<Vec<u64>, _>::Err("模型加载失败"))?;
                output.write_all(b"\n")?;
                output.flush()?;
                continue;
            }
            _ => (),
        }
        let result = scanner
            .scan(&frame, &cancel)
            .map_err(|error| format!("{error:#}"));
        drop(previous.take());
        if result.is_ok() && frame.len() <= 32 * 1024 * 1024 {
            previous = Some(frame);
        }
        serde_json::to_writer(&mut output, &result)?;
        output.write_all(b"\n")?;
        output.flush()?;
    }
    reader
        .join()
        .map_err(|_| anyhow::anyhow!("截图读取线程已退出"))?
}

fn read_frames(tx: std::sync::mpsc::SyncSender<Arc<RgbaImage>>) -> Result<()> {
    let mut input = io::stdin().lock();
    let mut header = [0u8; 8];
    while !input.fill_buf()?.is_empty() {
        input.read_exact(&mut header)?;
        let w = u32::from_le_bytes(header[..4].try_into().unwrap());
        let h = u32::from_le_bytes(header[4..8].try_into().unwrap());
        let mut pixels = vec![0u8; frame_bytes(w, h)?];
        input.read_exact(&mut pixels)?;
        let frame = Arc::new(RgbaImage::from_raw(w, h, pixels).unwrap());
        if tx.send(frame).is_err() {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
#[test]
#[ignore = "child of the monitor pipe tests"]
fn test_helper() {
    if std::env::var_os("AUTOKEY_PIPE_TEST").is_some() {
        println!("OCR_READY");
        if std::env::var("AUTOKEY_TEST_OCR_FAULT").as_deref() == Ok("stalled") {
            // A native call that does not read the pipe, even on EOF.
            std::thread::sleep(Duration::from_secs(12));
            return;
        }
        serve().unwrap();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> ([Term; 1], RgbaImage) {
        let terms = [(7, "网络连接已断开".to_owned(), false)];
        let frame =
            image::load_from_memory(include_bytes!("../../../tests/fixtures/text-notice.png"))
                .unwrap()
                .into_rgba8();
        (terms, frame)
    }

    fn faulty(terms: &[Term], session: &Session, fault: &str) -> Helper {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.env("AUTOKEY_TEST_OCR_FAULT", fault);
        Helper::spawn(terms, &session.pipe, session.backend, cmd).unwrap()
    }

    #[test]
    fn closing_parent_job_releases_stalled_child_but_not_other_sessions() {
        let (terms, frame) = fixture();
        let session = Session::new(Arc::default(), Some(18363));
        let other = Session::new(Arc::default(), Some(18363));
        let mut helper = faulty(&terms, &session, "stalled");
        let mut other_child = faulty(&terms, &other, "none");
        // Dropping the sole job handle simulates abrupt parent exit.
        drop(helper._job.take().expect("worker assigned to job"));
        assert_eq!(
            unsafe { WaitForSingleObject(HANDLE(helper.child.as_raw_handle()), 3000) },
            windows::Win32::Foundation::WAIT_OBJECT_0
        );
        assert_eq!(other_child.scan(&frame).unwrap().unwrap(), [7]);
    }

    #[test]
    fn stop_breaks_a_stalled_pipe_write_before_job_drop() {
        let (terms, _) = fixture();
        let session = Session::new(Arc::default(), Some(18363));
        let mut child = faulty(&terms, &session, "stalled");
        let (tx, rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            let frame = RgbaImage::new(1366, 768);
            tx.send(()).unwrap();
            assert!(child.scan(&frame).is_err());
            assert!(!child.child.wait().unwrap().success());
        });
        rx.recv_timeout(Duration::from_secs(3)).unwrap();
        let start = Instant::now();
        while !session.pipe.input.is_locked() && start.elapsed() < Duration::from_secs(1) {
            std::thread::yield_now();
        }
        session.pipe.stop();
        thread.join().unwrap();
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn downlevel_system_uses_isolated_cpu_engine() {
        let (terms, frame) = fixture();
        let mut session = Session::new(Arc::default(), Some(18363));
        assert_eq!(session.backend, Backend::Rten);
        for width in [frame.width(), frame.width() + 127] {
            let mut page =
                RgbaImage::from_pixel(width, frame.height(), image::Rgba([30, 30, 30, 255]));
            image::imageops::replace(&mut page, &frame, 0, 0);
            assert_eq!(
                session
                    .recognize(&terms, &page, &AtomicBool::new(false))
                    .unwrap(),
                [7]
            );
        }
        let helper = session.helper.as_mut().unwrap();
        assert_eq!(helper.completed, 2);
        session.pipe.stop();
        assert!(helper.child.wait().unwrap().success());
    }

    #[test]
    fn native_exit_or_model_error_retries_same_frame_then_keeps_cpu_worker() {
        let (terms, frame) = fixture();
        let active = AtomicBool::new(false);
        for fault in ["access_violation", "model_error"] {
            let mut session = Session::new(Arc::default(), Some(26100));
            session.backend = Backend::WinMl;
            session.helper = Some(faulty(&terms, &session, fault));
            assert_eq!(session.recognize(&terms, &frame, &active).unwrap(), [7]);
            assert_eq!(session.backend, Backend::Rten);
            let pid = session.helper.as_ref().unwrap().child.id();
            let blank = RgbaImage::new(300, 150);
            assert!(session
                .recognize(&terms, &blank, &active)
                .unwrap()
                .is_empty());
            assert_eq!(session.helper.as_ref().unwrap().child.id(), pid);
            assert_eq!(session.helper.as_ref().unwrap().completed, 2);
        }
    }

    #[test]
    fn closed_pipe_backs_off_then_recovers_without_reusing_hits() {
        let (terms, frame) = fixture();
        let active = AtomicBool::new(false);
        let mut session = Session::new(Arc::default(), Some(18363));
        assert_eq!(session.recognize(&terms, &frame, &active).unwrap(), [7]);
        drop(session.pipe.input.lock().take());
        assert!(session
            .helper
            .as_mut()
            .unwrap()
            .child
            .wait()
            .unwrap()
            .success());
        assert!(session.recognize(&terms, &frame, &active).is_err());
        assert!(session.helper.is_none());
        assert_eq!(session.failures, 1);
        assert!(session.recognize(&terms, &frame, &active).is_err());
        assert!(session.helper.is_none());
        session.retry_at = Some(Instant::now());
        session.failures = u8::MAX;
        session.helper = Some(faulty(&terms, &session, "access_violation"));
        assert!(session.recognize(&terms, &frame, &active).is_err());
        assert!(session.helper.is_none());
        assert!(
            session
                .retry_at
                .unwrap()
                .duration_since(Instant::now())
                .as_secs()
                <= 30
        );
        session.retry_at = Some(Instant::now());
        assert_eq!(session.recognize(&terms, &frame, &active).unwrap(), [7]);
        assert_eq!(session.failures, 0);
        assert!(session.retry_at.is_none());
    }

    #[test]
    fn cancelled_or_stopped_request_never_starts_an_engine() {
        let (terms, frame) = fixture();
        let mut session = Session::new(Arc::default(), Some(26100));
        assert!(session
            .recognize(&terms, &RgbaImage::new(0, 1), &AtomicBool::new(false))
            .is_err());
        assert!(frame_bytes(u32::MAX, u32::MAX).is_err());
        assert_eq!(frame_bytes(3840, 2160).unwrap(), 3840 * 2160 * 4);
        assert!(session
            .recognize(&terms, &frame, &AtomicBool::new(true))
            .is_err());
        session.pipe.stop();
        assert!(session
            .recognize(&terms, &frame, &AtomicBool::new(false))
            .is_err());
        assert!(session.helper.is_none());
        assert_eq!(session.failures, 0);
    }
}
