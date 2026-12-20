//! Local anonymous pipes isolate the native inference runtime from
//! hotkeys, automation and the UI. No profile files or desktop access.
use super::{Scanner, MAX_TARGETS};
use anyhow::{ensure, Context, Result};
use image::RgbaImage;
use parking_lot::Mutex;
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    os::windows::process::CommandExt,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{atomic::AtomicBool, Arc},
};

type Term = (u64, String, bool);

pub(super) type Pipe = Arc<Mutex<Option<ChildStdin>>>;

pub(super) struct Helper {
    child: Child,
    input: Pipe,
    output: BufReader<ChildStdout>,
}

impl Helper {
    fn start(terms: &[Term], pipe: &Pipe) -> Result<Self> {
        let mut cmd = Command::new(std::env::current_exe()?);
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
        let mut child = cmd
            .creation_flags(0x0800_0000)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .context("无法启动本地文字识别")?;
        *pipe.lock() = child.stdin.take();
        let output = BufReader::new(child.stdout.take().unwrap());
        let helper = Self {
            child,
            input: pipe.clone(),
            output,
        };
        let config = serde_json::to_vec(terms)?;
        let mut guard = helper.input.lock();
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
        let mut guard = self.input.lock();
        let input = guard.as_mut().context("本地文字识别已停止")?;
        input.write_all(&frame.width().to_le_bytes())?;
        input.write_all(&frame.height().to_le_bytes())?;
        input.write_all(frame.as_raw())?;
        drop(guard);
        let mut line = String::new();
        ensure!(
            self.output.read_line(&mut line)? > 0,
            "识别组件已退出，下轮重新启动"
        );
        let found: Result<Vec<u64>, String> = serde_json::from_str(&line)?;
        Ok(found.map_err(anyhow::Error::msg))
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        drop(self.input.lock().take());
        if let Ok(status) = self.child.wait() {
            if !status.success() {
                crate::logging::log_event("monitor_ocr_exit", &format!("status={status}"));
            }
            #[cfg(test)]
            assert!(status.success(), "OCR worker exited {status}");
        }
    }
}

pub(super) fn recognize(
    helper: &mut Option<Helper>,
    terms: &[Term],
    frame: &RgbaImage,
    pipe: &Pipe,
) -> Result<Vec<u64>> {
    if helper.is_none() {
        *helper = Some(Helper::start(terms, pipe)?);
    }
    match helper.as_mut().unwrap().scan(frame) {
        Ok(result) => result,
        Err(e) => {
            *helper = None;
            Err(e.context("文字识别进程通信失败"))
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
    let mut header = [0; 4];
    while !input.fill_buf()?.is_empty() {
        input.read_exact(&mut header)?;
        let w = u32::from_le_bytes(header);
        input.read_exact(&mut header)?;
        let h = u32::from_le_bytes(header);
        let n = u64::from(w) * u64::from(h);
        ensure!((1..=8_500_000).contains(&n), "截图尺寸异常");
        let mut pixels = vec![0u8; n as usize * 4];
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
        serve().unwrap();
    }
}

#[cfg(test)]
#[test]
fn closed_pipe_drops_old_session_and_recovers_next_request() {
    let terms = [(7, "网络连接已断开".to_owned(), false)];
    let pipe = Pipe::default();
    let mut child = Helper::start(&terms, &pipe).unwrap();
    drop(child.input.lock().take());
    assert!(child.child.wait().unwrap().success());
    let mut worker = Some(child);
    let frame = image::load_from_memory(include_bytes!("../../../tests/fixtures/text-notice.png"))
        .unwrap()
        .into_rgba8();
    assert!(recognize(&mut worker, &terms, &frame, &pipe).is_err());
    assert!(worker.is_none());
    assert_eq!(recognize(&mut worker, &terms, &frame, &pipe).unwrap(), [7]);
}
