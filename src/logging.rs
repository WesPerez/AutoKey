#[cfg(not(test))]
use crate::config;
use std::{
    cell::Cell,
    collections::HashMap,
    fs,
    io::{self, Read, Seek, SeekFrom, Write},
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use windows::{
    core::PCWSTR,
    Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_REPLACE_EXISTING},
};

const LOG_FILE: &str = "diagnostic.log";
const LOG_FILE_LIMIT: u64 = 4 * 1024 * 1024;
const LOG_LINE_LIMIT: usize = 8192;
const RETENTION_MS: u64 = 24 * 60 * 60 * 1000;
const RATE_WINDOW: Duration = Duration::from_secs(10);
const MAX_BUCKETS: usize = 256;
thread_local! { static CONTEXT: Cell<Option<(u64, usize)>> = const { Cell::new(None) }; }
pub struct TaskContext(Option<(u64, usize)>, std::marker::PhantomData<*mut ()>);
impl Drop for TaskContext {
    fn drop(&mut self) {
        CONTEXT.set(self.0);
    }
}
pub fn task_step(task_id: u64, step: usize) -> TaskContext {
    TaskContext(
        CONTEXT.replace(Some((task_id, step))),
        std::marker::PhantomData,
    )
}
pub fn current_task_step() -> Option<(u64, usize)> {
    CONTEXT.get()
}
fn directory() -> PathBuf {
    #[cfg(test)]
    {
        std::env::temp_dir().join(format!("AutoKeyUnitLogs{}", std::process::id()))
    }
    #[cfg(not(test))]
    {
        config::app_directory().join("logs")
    }
}
pub struct SessionLog;
impl SessionLog {
    pub fn start() -> Self {
        let path = directory().join("active-session.txt");
        if let Ok(previous) = fs::read_to_string(&path) {
            log_event(
                "previous_session",
                &format!("no clean shutdown recorded: {}", previous.trim()),
            );
        }
        let _ = fs::create_dir_all(directory());
        if let Err(e) = fs::write(
            path,
            format!(
                "pid={} version={} unix_ms={}",
                std::process::id(),
                env!("CARGO_PKG_VERSION"),
                unix_ms()
            ),
        ) {
            log_error("session_marker", &e);
        }
        Self
    }
    pub fn finish(self) {
        flush_navigation();
        flush_summaries();
        if let Err(e) = fs::remove_file(directory().join("active-session.txt")) {
            if e.kind() != io::ErrorKind::NotFound {
                log_error("session_marker", &e);
            }
        }
    }
}
pub fn install_panic_hook() {
    std::panic::set_hook(Box::new(|info| {
        log_error(
            "panic",
            &format!(
                "thread={} {info}\n{}",
                std::thread::current().name().unwrap_or("unnamed"),
                std::backtrace::Backtrace::force_capture()
            ),
        );
    }));
}
pub fn log_startup(started_by_autostart: bool) {
    let executable = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    let arguments = std::env::args_os()
        .skip(1)
        .map(|a| a.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(" ");
    log_event("startup",&format!("schema=1 version={} commit={} build_epoch={} autostart={} exe={} args={} log={} retention_hours=24 max_bytes={} details_per_10s=20 errors_per_10s=5 ordinary_per_press_logging=false direction_details=limited",env!("CARGO_PKG_VERSION"),env!("AUTOKEY_BUILD_GIT_HASH"),env!("AUTOKEY_BUILD_EPOCH"),started_by_autostart,executable,arguments,directory().join(LOG_FILE).display(),LOG_FILE_LIMIT));
}
// Navigation, press and release diagnostics must never block movement on
// disk I/O. Keep the original timestamps and workflow context at enqueue time.
// Other sources retain their original synchronous durability and rate limits.
struct InputEvent {
    source: &'static str,
    message: String,
    task: Option<(u64, usize)>,
    instant: Instant,
    epoch: u64,
}
enum Entry {
    Event(InputEvent),
    Flush(std::sync::mpsc::Sender<()>),
}
static INPUT_LOG: OnceLock<Option<std::sync::mpsc::SyncSender<Entry>>> = OnceLock::new();
static DROPPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub fn navigation(source: &'static str, message: &str) {
    use std::sync::{atomic::Ordering, mpsc::sync_channel};
    let tx = INPUT_LOG.get_or_init(|| {
        let (tx, rx) = sync_channel::<Entry>(384);
        std::thread::Builder::new()
            .name("input-diagnostics".into())
            .spawn(move || {
                while let Ok(entry) = rx.recv() {
                    let missed = DROPPED.swap(0, Ordering::Relaxed);
                    if missed > 0 {
                        log_event("nav_diagnostics", &format!("queue_full dropped={missed}"));
                    }
                    match entry {
                        Entry::Event(e) => {
                            let mut state = LOGGER
                                .get_or_init(|| Mutex::new(Logger::default()))
                                .lock()
                                .unwrap_or_else(|e| e.into_inner());
                            let _ = state.record(
                                &directory(),
                                false,
                                e.source,
                                &e.message,
                                e.task,
                                e.instant,
                                e.epoch,
                            );
                        }
                        Entry::Flush(reply) => {
                            let _ = reply.send(());
                        }
                    }
                }
            })
            .ok()
            .map(|_| tx)
    });
    let Some(tx) = tx else {
        return;
    };
    let event = InputEvent {
        source,
        message: message.to_owned(),
        task: current_task_step(),
        instant: Instant::now(),
        epoch: unix_ms(),
    };
    if tx.try_send(Entry::Event(event)).is_err() {
        DROPPED.fetch_add(1, Ordering::Relaxed);
    }
}
pub(crate) fn flush_navigation() {
    if let Some(Some(tx)) = INPUT_LOG.get() {
        let (reply, rx) = std::sync::mpsc::channel();
        if tx.send(Entry::Flush(reply)).is_ok() {
            let _ = rx.recv_timeout(Duration::from_secs(3));
        }
    }
}
pub fn log_event(source: &str, message: &str) {
    write_log(false, source, message);
}
pub fn log_error(source: &str, error: &dyn std::fmt::Display) {
    write_log(true, source, &error.to_string());
}
#[derive(Clone, Hash, PartialEq, Eq)]
struct Key {
    source: String,
    error: bool,
    context: Option<(u64, usize)>,
    fingerprint: u64,
}
struct Bucket {
    since: Instant,
    allowed: u32,
    suppressed: u64,
}
struct OpenLog {
    path: PathBuf,
    file: fs::File,
    written_len: u64,
}
#[derive(Default)]
struct Logger {
    buckets: HashMap<Key, Bucket>,
    last_prune: Option<Instant>,
    open: Option<OpenLog>,
}
static LOGGER: OnceLock<Mutex<Logger>> = OnceLock::new();
fn write_log(error: bool, source: &str, message: &str) {
    let mut state = LOGGER
        .get_or_init(|| Mutex::new(Logger::default()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let _ = state.record(
        &directory(),
        error,
        source,
        message,
        current_task_step(),
        Instant::now(),
        unix_ms(),
    );
}
fn flush_summaries() {
    if let Some(logger) = LOGGER.get() {
        let mut state = logger.lock().unwrap_or_else(|e| e.into_inner());
        let _ = state.flush(&directory(), Instant::now(), unix_ms());
    }
}
impl Logger {
    #[allow(clippy::too_many_arguments)]
    fn record(
        &mut self,
        directory: &Path,
        error: bool,
        source: &str,
        message: &str,
        context: Option<(u64, usize)>,
        now: Instant,
        epoch: u64,
    ) -> io::Result<()> {
        use std::hash::{Hash, Hasher};
        let source = clean(source, 96);
        let fingerprint = if error {
            let mut hash = std::collections::hash_map::DefaultHasher::new();
            message
                .as_bytes()
                .iter()
                .take(LOG_LINE_LIMIT)
                .for_each(|b| b.hash(&mut hash));
            hash.finish()
        } else {
            0
        };
        let mut key = Key {
            source,
            error,
            context,
            fingerprint,
        };
        let record_key = key.clone();
        if !self.buckets.contains_key(&key) && self.buckets.len() >= MAX_BUCKETS {
            key = Key {
                source: "overflow_sources".into(),
                error,
                context: None,
                fingerprint: 0,
            };
        }
        // Profile switching is a low-frequency lifecycle signal; its native smoke
        // intentionally exercises 22 switches in a burst.
        let burst = if error {
            5
        } else if matches!(
            key.source.as_str(),
            "nav_step"
                | "nav_key"
                | "nav_frame"
                | "nav_arrows"
                | "nav_plan"
                | "nav_status"
                | "nav_motion"
                | "nav_samples"
                | "nav_sequence"
                | "direction"
                | "direction_message"
        ) {
            160
        } else if key.source == "profile_switch" {
            64
        } else {
            20
        };
        let bucket = self.buckets.entry(key.clone()).or_insert(Bucket {
            since: now,
            allowed: 0,
            suppressed: 0,
        });
        let summary = if now.saturating_duration_since(bucket.since) >= RATE_WINDOW {
            let n = std::mem::take(&mut bucket.suppressed);
            bucket.since = now;
            bucket.allowed = 0;
            n
        } else {
            0
        };
        if bucket.allowed >= burst {
            bucket.suppressed = bucket.suppressed.saturating_add(1);
            return Ok(());
        }
        bucket.allowed += 1;
        if summary > 0 {
            self.append(
                directory,
                &record_line(
                    &key,
                    &format!("event=rate_summary suppressed={summary} window_seconds=10"),
                    epoch,
                ),
                now,
                epoch,
            )?;
        }
        // Overflow limits share a bucket, but accepted details must retain the
        // original source and task/step so the error can still be investigated.
        self.append(
            directory,
            &record_line(&record_key, message, epoch),
            now,
            epoch,
        )
    }
    fn flush(&mut self, directory: &Path, now: Instant, epoch: u64) -> io::Result<()> {
        let summaries: Vec<_> = self
            .buckets
            .iter_mut()
            .filter_map(|(key, b)| {
                let n = std::mem::take(&mut b.suppressed);
                (n > 0).then(|| (key.clone(), n))
            })
            .collect();
        for (key, n) in summaries {
            self.append(
                directory,
                &record_line(
                    &key,
                    &format!("event=rate_summary suppressed={n} reason=shutdown"),
                    epoch,
                ),
                now,
                epoch,
            )?;
        }
        Ok(())
    }
    fn append(
        &mut self,
        directory: &Path,
        line: &[u8],
        now: Instant,
        epoch: u64,
    ) -> io::Result<()> {
        let path = directory.join(LOG_FILE);
        let same_open = self
            .open
            .as_ref()
            .is_some_and(|open| open.path == path);
        if !same_open {
            self.open = None;
        }
        let len = if let Some(open) = self.open.as_ref() {
            open.written_len
        } else {
            match fs::metadata(&path) {
                Ok(m) => m.len(),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    fs::create_dir_all(directory)?;
                    0
                }
                Err(e) => return Err(e),
            }
        };
        let full = len.saturating_add(line.len() as u64) > LOG_FILE_LIMIT;
        let expired = self
            .last_prune
            .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(300));
        if full || expired {
            // Close the cached handle before compacting/replacing the file on Windows.
            self.open = None;
            compact(
                &path,
                epoch,
                if full {
                    LOG_FILE_LIMIT / 2
                } else {
                    LOG_FILE_LIMIT
                },
            )?;
            self.last_prune = Some(now);
        }
        if self.open.is_none() {
            let file = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)?;
            let current_len = file.metadata().map(|m| m.len()).unwrap_or(0);
            self.open = Some(OpenLog {
                path: path.clone(),
                file,
                written_len: current_len,
            });
        }
        let write_res = {
            let open = self.open.as_mut().unwrap();
            open.file.write_all(line).map(|()| {
                open.written_len = open.written_len.saturating_add(line.len() as u64);
            })
        };
        if write_res.is_err() {
            // Recover once if the file was externally deleted or rotated.
            self.open = None;
            let mut file = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)?;
            file.write_all(line)?;
            let current_len = file.metadata().map(|m| m.len()).unwrap_or(line.len() as u64);
            self.open = Some(OpenLog {
                path,
                file,
                written_len: current_len,
            });
        }
        Ok(())
    }
}
fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .min(u64::MAX as u128) as u64
}
fn clean(value: &str, max: usize) -> String {
    let mut out = String::with_capacity(value.len().min(max));
    for c in value.chars() {
        let escaped = match c {
            '\n' => Some("\\n"),
            '\r' => Some("\\r"),
            '\t' => Some("\\t"),
            _ => None,
        };
        let size = escaped.map_or(c.len_utf8(), str::len);
        if out.len() + size > max {
            break;
        }
        if let Some(s) = escaped {
            out.push_str(s);
        } else if c.is_control() {
            out.push('?');
        } else {
            out.push(c);
        }
    }
    out
}
fn record_line(key: &Key, message: &str, epoch: u64) -> Vec<u8> {
    let mut line = format!(
        "[{}] unix_ms={epoch} pid={} level={}",
        beijing_time(epoch),
        std::process::id(),
        if key.error { "ERROR" } else { "INFO" }
    );
    if let Some((id, step)) = key.context {
        line.push_str(&format!(" task_id={id} step={step}"));
    }
    line.push_str(&format!(" {}: ", key.source));
    let room = LOG_LINE_LIMIT.saturating_sub(line.len() + 18);
    let message = clean(message, room);
    line.push_str(&message);
    if message.len() >= room.saturating_sub(4) {
        line.push_str(" [truncated]");
    }
    line.push('\n');
    line.into_bytes()
}
// Offset only the displayed clock, before splitting days at local midnight.
// Retention and ordering use the original Unix milliseconds.
fn beijing_time(ms: u64) -> String {
    let seconds = ms / 1000 + 8 * 3600;
    let days = (seconds / 86400) as i64 + 719468;
    let era = days / 146097;
    let doe = days - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let mut year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    year += i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}+08:00",
        seconds / 3600 % 24,
        seconds / 60 % 60,
        seconds % 60,
        ms % 1000
    )
}
fn record_epoch(line: &[u8]) -> Option<u64> {
    std::str::from_utf8(line)
        .ok()?
        .split_whitespace()
        .find_map(|p| p.strip_prefix("unix_ms=").and_then(|v| v.parse().ok()))
}
fn compact(path: &Path, epoch: u64, target: u64) -> io::Result<()> {
    let mut file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    let len = file.metadata()?.len();
    let offset = len.saturating_sub(LOG_FILE_LIMIT);
    file.seek(SeekFrom::Start(offset))?;
    let mut bytes = Vec::new();
    file.take(LOG_FILE_LIMIT).read_to_end(&mut bytes)?;
    let skip = if offset > 0 {
        bytes
            .iter()
            .position(|&b| b == b'\n')
            .map_or(bytes.len(), |n| n + 1)
    } else {
        0
    };
    let cutoff = epoch.saturating_sub(RETENTION_MS);
    let mut recent = Vec::with_capacity(bytes.len());
    for line in bytes[skip..].split_inclusive(|&b| b == b'\n') {
        if line.last() == Some(&b'\n')
            && record_epoch(line).is_some_and(|t| t >= cutoff && t <= epoch)
        {
            recent.extend_from_slice(line);
        }
    }
    let mut start = 0;
    while recent.len() - start > target as usize {
        start += recent[start..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(recent.len() - start, |n| n + 1);
    }
    if offset == 0 && start == 0 && recent == bytes {
        return Ok(());
    }
    let temp = path.with_file_name(format!(".diagnostic-{}.tmp", std::process::id()));
    let result = (|| {
        fs::write(&temp, &recent[start..])?;
        let from: Vec<u16> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
        let to: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        unsafe {
            MoveFileExW(
                PCWSTR(from.as_ptr()),
                PCWSTR(to.as_ptr()),
                MOVEFILE_REPLACE_EXISTING,
            )
        }
        .map_err(|e| io::Error::other(e.to_string()))
    })();
    if temp.is_file() {
        let _ = fs::remove_file(temp);
    }
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!("AutoKeyLogTest{:016x}", fastrand::u64(..)));
            fs::create_dir(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn key() -> Key {
        Key {
            source: "fixture".into(),
            error: false,
            context: Some((1, 2)),
            fingerprint: 0,
        }
    }
    #[test]
    fn hundred_thousand_events_are_bounded_and_errors_stay_visible() {
        let temp = Temp::new();
        let mut logger = Logger::default();
        let now = Instant::now();
        for _ in 0..100_000 {
            logger
                .record(
                    &temp.0,
                    false,
                    "repeat",
                    "event=tick",
                    Some((1, 2)),
                    now,
                    RETENTION_MS,
                )
                .unwrap();
        }
        logger
            .record(
                &temp.0,
                true,
                "repeat",
                "HRESULT=0x800700AA",
                Some((1, 2)),
                now,
                RETENTION_MS,
            )
            .unwrap();
        logger.flush(&temp.0, now, RETENTION_MS).unwrap();
        let text = fs::read_to_string(temp.0.join(LOG_FILE)).unwrap();
        assert_eq!(text.lines().count(), 22);
        assert!(text.contains("suppressed=99980"));
        assert!(text.contains("HRESULT=0x800700AA"));
        assert!(text.len() < 8192);
        eprintln!(
            "100000 diagnostic events: {} bytes, {:?}",
            text.len(),
            now.elapsed()
        );
    }
    #[test]
    fn retention_size_and_atomic_failure_preserve_valid_records() {
        let temp = Temp::new();
        let path = temp.0.join(LOG_FILE);
        let epoch = RETENTION_MS * 3;
        let old = record_line(&key(), "old", epoch - RETENTION_MS - 1);
        let recent = record_line(&key(), "recent", epoch);
        fs::write(&path, [old.clone(), recent.clone()].concat()).unwrap();
        compact(&path, epoch, LOG_FILE_LIMIT).unwrap();
        assert_eq!(fs::read(&path).unwrap(), recent);
        let large = record_line(&key(), &"x".repeat(9000), epoch);
        fs::write(&path, large.repeat(1100)).unwrap();
        compact(&path, epoch, LOG_FILE_LIMIT / 2).unwrap();
        assert!(fs::metadata(&path).unwrap().len() <= LOG_FILE_LIMIT / 2);
        fs::write(&path, &old).unwrap();
        fs::create_dir(path.with_file_name(format!(".diagnostic-{}.tmp", std::process::id())))
            .unwrap();
        assert!(compact(&path, epoch, LOG_FILE_LIMIT).is_err());
        assert_eq!(fs::read(&path).unwrap(), old);
    }
    #[test]
    fn utf8_single_line_time_and_context_are_stable() {
        let text = String::from_utf8(record_line(
            &key(),
            &format!("hello\n\r{}", "中文".repeat(9000)),
            1709164800123,
        ))
        .unwrap();
        assert!(text.len() <= LOG_LINE_LIMIT);
        assert_eq!(text.lines().count(), 1);
        assert!(text.contains("hello\\n\\r"));
        assert_eq!(beijing_time(0), "1970-01-01T08:00:00.000+08:00");
        assert!(text.starts_with("[2024-02-29T08:00:00.123+08:00] unix_ms=1709164800123 "));
        assert_eq!(beijing_time(1797609679005), "2026-12-19T00:01:19.005+08:00");
        assert_eq!(record_epoch(text.as_bytes()), Some(1709164800123));
        assert_eq!(
            record_epoch(b"[2024-02-29T00:00:00.123Z] unix_ms=1709164800123 pid=1"),
            Some(1709164800123)
        );
        assert_eq!(current_task_step(), None);
        {
            let _one = task_step(5, 1);
            {
                let _two = task_step(8, 9);
                assert_eq!(current_task_step(), Some((8, 9)));
            }
            assert_eq!(current_task_step(), Some((5, 1)));
        }
        assert_eq!(current_task_step(), None);
    }
    #[test]
    fn rate_window_resumes_and_source_cardinality_is_bounded() {
        let temp = Temp::new();
        let mut logger = Logger::default();
        let now = Instant::now();
        for _ in 0..23 {
            logger
                .record(&temp.0, false, "repeat", "tick", None, now, RETENTION_MS)
                .unwrap();
        }
        logger
            .record(
                &temp.0,
                false,
                "repeat",
                "after",
                None,
                now + RATE_WINDOW,
                RETENTION_MS + 10000,
            )
            .unwrap();
        let text = fs::read_to_string(temp.0.join(LOG_FILE)).unwrap();
        assert!(text.contains("suppressed=3"));
        assert!(text.contains("repeat: after"));
        for i in 0..1000 {
            logger
                .record(
                    &temp.0,
                    true,
                    "varied",
                    &format!("error={i}"),
                    None,
                    now,
                    RETENTION_MS,
                )
                .unwrap();
        }
        assert!(logger.buckets.len() <= MAX_BUCKETS + 2);
    }
    #[test]
    fn profile_switch_smoke_burst_remains_observable() {
        let temp = Temp::new();
        let mut logger = Logger::default();
        let now = Instant::now();
        for _ in 0..22 {
            logger
                .record(
                    &temp.0,
                    false,
                    "profile_switch",
                    "selected=test",
                    None,
                    now,
                    RETENTION_MS,
                )
                .unwrap();
        }
        assert_eq!(
            fs::read_to_string(temp.0.join(LOG_FILE))
                .unwrap()
                .lines()
                .count(),
            22
        );
    }
    #[test]
    fn persistent_handle_survives_compaction_and_directory_switch() {
        let dir_a = Temp::new();
        let dir_b = Temp::new();
        let mut logger = Logger::default();
        let now = Instant::now();
        let epoch = RETENTION_MS * 2;
        for i in 0..5 {
            logger
                .record(&dir_a.0, false, "src", &format!("a={i}"), None, now, epoch)
                .unwrap();
        }
        assert!(logger.open.is_some());
        // Trigger 300s periodic prune; persistent handle must close cleanly before MoveFileExW and reopen.
        logger
            .record(
                &dir_a.0,
                false,
                "src",
                "after_prune",
                None,
                now + Duration::from_secs(301),
                epoch + 301_000,
            )
            .unwrap();
        // Switch directory and ensure writes go to the new directory without leaking to dir_a.
        logger
            .record(&dir_b.0, false, "src", "b=0", None, now, epoch)
            .unwrap();
        let text_a = fs::read_to_string(dir_a.0.join(LOG_FILE)).unwrap();
        let text_b = fs::read_to_string(dir_b.0.join(LOG_FILE)).unwrap();
        assert_eq!(text_a.lines().count(), 6);
        assert!(text_a.contains("after_prune"));
        assert_eq!(text_b.lines().count(), 1);
        assert!(text_b.contains("b=0"));
    }
}
