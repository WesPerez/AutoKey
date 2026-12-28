//! Text is another source of monitor hits. OCR runs once per frame, never
//! once per target. Only stable target IDs leave the recognizer.
mod model;
mod process;
pub(crate) use process::serve;
#[cfg(test)]
mod tests;
mod vision;
use super::*;
use anyhow::bail;
use std::collections::BTreeSet;
use std::sync::mpsc::{self, SyncSender};
pub const MAX_CHARS: usize = 512;
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextTarget {
    pub id: u64,
    pub enabled: bool,
    pub value: String,
    #[serde(default)]
    pub tolerant: bool,
}

pub(super) fn normalize(s: &str) -> String {
    static SIMPLE: once_cell::sync::Lazy<std::collections::HashMap<char, char>> =
        once_cell::sync::Lazy::new(|| {
            include_str!("../../vendor/ocr/TSCharacters.txt")
                .lines()
                .filter_map(|line| {
                    let (a, b) = line.split_once('\t')?;
                    Some((a.chars().next()?, b.chars().next()?))
                })
                .collect()
        });
    s.chars()
        .map(|c| {
            if c.is_ascii() {
                c
            } else {
                SIMPLE.get(&c).copied().unwrap_or(c)
            }
        })
        .filter(|c| {
            !c.is_whitespace() && !matches!(c, '\u{200b}' | '\u{feff}' | '\u{200d}' | '\u{200c}')
        })
        .map(|c| {
            if ('！'..='～').contains(&c) {
                char::from_u32(c as u32 - 0xfee0).unwrap()
            } else {
                c
            }
        })
        .flat_map(char::to_lowercase)
        .collect()
}

impl Settings {
    pub fn save_text(&mut self, edit: Option<u64>, value: &str, tolerant: bool) -> Result<u64> {
        let value = value.trim();
        ensure!(
            value.chars().count() <= MAX_CHARS,
            "每段文字最多 {MAX_CHARS} 个字符"
        );
        let term = normalize(value);
        ensure!(!term.is_empty(), "请输入要监控的文字");
        ensure!(
            !self
                .texts
                .iter()
                .any(|t| Some(t.id) != edit && normalize(&t.value) == term),
            "这段文字已在列表中"
        );
        if let Some(id) = edit {
            let Some(entry) = self.texts.iter_mut().find(|t| t.id == id) else {
                bail!("这段文字已被删除")
            };
            entry.value = value.to_owned();
            entry.tolerant = tolerant;
            return Ok(id);
        }
        ensure!(
            self.texts.len() < MAX_TARGETS,
            "最多添加 {MAX_TARGETS} 段文字"
        );
        let id = fastrand::u64(1..);
        self.texts.push(TextTarget {
            id,
            enabled: true,
            value: value.to_owned(),
            tolerant,
        });
        Ok(id)
    }
}

// Tolerance is opt-in. Require a long phrase and never edit a numeric
// value. A single inserted, missing or confused character is allowed.
fn contains(text: &str, term: &str, tolerant: bool) -> bool {
    if text.contains(term) {
        return true;
    }
    if !tolerant || term.chars().count() < 8 || term.chars().any(char::is_numeric) {
        return false;
    }
    let query: Vec<_> = term.chars().collect();
    let line: Vec<_> = text.chars().collect();
    for start in 0..line.len().saturating_sub(query.len() - 2) {
        let rest = &line[start..];
        let n = rest.iter().zip(&query).take_while(|(a, b)| a == b).count();
        let a = &query[n..];
        let b = &rest[n..];
        if b.starts_with(&a[1..])
            || b.first().is_some_and(|c| {
                !c.is_numeric() && (b[1..].starts_with(&a[1..]) || b[1..].starts_with(a))
            })
        {
            return true;
        }
    }
    false
}

type Scan = (Arc<image::RgbaImage>, Result<Vec<u64>>);
struct Request {
    frame: Arc<image::RgbaImage>,
    cancelled: Arc<AtomicBool>,
    reply: SyncSender<Scan>,
}

// Only one request is in flight. The background IO thread lets the
// monitor discard results on cancellation without waiting on inference.
pub(super) struct Worker {
    requests: Option<SyncSender<Request>>,
    pipe: Arc<process::Pipe>,
    handle: Option<JoinHandle<()>>,
}
impl Worker {
    pub fn prepare(settings: &Settings) -> Result<Option<Self>> {
        let Some(terms) = Scanner::terms(settings) else {
            return Ok(None);
        };
        let (tx, rx) = mpsc::sync_channel::<Request>(1);
        let pipe = Arc::new(process::Pipe::default());
        let input = pipe.clone();
        let handle = thread::Builder::new()
            .name("monitor-ocr".into())
            .spawn(move || {
                screen_watch_detector::detect::enter_background_work_mode();
                let mut session = process::Session::new(input, model::windows_build());
                while let Ok(request) = rx.recv() {
                    if request.cancelled.load(Ordering::Acquire) {
                        continue;
                    }
                    let result = session.recognize(&terms, &request.frame, &request.cancelled);
                    let _ = request.reply.send((request.frame, result));
                }
            })?;
        Ok(Some(Self {
            pipe,
            requests: Some(tx),
            handle: Some(handle),
        }))
    }

    pub fn scan(
        &self,
        frame: Arc<image::RgbaImage>,
        check: &mut impl FnMut() -> Result<()>,
    ) -> Result<Scan> {
        let (reply, answer) = mpsc::sync_channel(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut request = Request {
            frame,
            cancelled: cancelled.clone(),
            reply,
        };
        let tick = Duration::from_millis(10);
        loop {
            check()?;
            match self.requests.as_ref().unwrap().try_send(request) {
                Ok(()) => break,
                Err(mpsc::TrySendError::Full(r)) => {
                    request = r;
                    thread::sleep(tick);
                }
                Err(mpsc::TrySendError::Disconnected(_)) => bail!("文字识别线程已退出"),
            }
        }
        loop {
            if let Err(e) = check() {
                cancelled.store(true, Ordering::Release);
                return Err(e);
            }
            match answer.recv_timeout(tick) {
                Ok(result) => return Ok(result),
                Err(mpsc::RecvTimeoutError::Timeout) => (),
                Err(mpsc::RecvTimeoutError::Disconnected) => bail!("文字识别线程已退出"),
            }
        }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        drop(self.requests.take());
        // Signal EOF even if the IO thread is still waiting for a reply.
        // The child checks this between line recognitions.
        self.pipe.stop();
        if let Some(handle) = self.handle.take() {
            let result = handle.join();
            #[cfg(test)]
            result.unwrap();
            #[cfg(not(test))]
            if result.is_err() {
                crate::logging::log_event("monitor_ocr_exit", "worker panicked");
            }
        }
    }
}

struct Scanner {
    terms: Vec<(u64, String, bool)>,
    engine: Option<vision::Engine>,
}
impl Scanner {
    fn terms(settings: &Settings) -> Option<Vec<(u64, String, bool)>> {
        let terms: Vec<_> = settings
            .texts
            .iter()
            .filter(|t| t.enabled)
            .map(|t| (t.id, normalize(&t.value), t.tolerant))
            .filter(|(_, s, _)| !s.is_empty())
            .collect();
        (!terms.is_empty()).then_some(terms)
    }
    pub fn scan(&mut self, frame: &Arc<image::RgbaImage>, cancel: &AtomicBool) -> Result<Vec<u64>> {
        ensure!(!cancel.load(Ordering::Acquire), "文字检测已取消");
        if self.engine.is_none() {
            self.engine = Some(vision::Engine::new()?);
        }
        let mut hits = BTreeSet::new();
        let terms = &self.terms;
        self.engine.as_mut().unwrap().read(frame, cancel, |lines| {
            let mut blocks: Vec<(&vision::Line, String)> = vec![];
            for line in lines {
                // Keep separate reading order for parallel columns. Never
                // combine fragments from different crops or different frames.
                let mut block = blocks
                    .iter()
                    .rposition(|(last, _)| line.follows(last))
                    .map(|i| blocks.remove(i).1)
                    .unwrap_or_default();
                block.push_str(&line.text);
                for (id, term, tolerant) in terms {
                    if !hits.contains(id) && contains(&block, term, *tolerant) {
                        hits.insert(*id);
                    }
                }
                if hits.len() == terms.len() {
                    return true;
                }
                if block.len() > MAX_CHARS * 8 {
                    let mut at = block.len() - MAX_CHARS * 4;
                    while !block.is_char_boundary(at) {
                        at += 1;
                    }
                    block.drain(..at);
                }
                if blocks.len() == 32 {
                    blocks.remove(0);
                }
                blocks.push((line, block));
            }
            false
        })?;
        Ok(hits.into_iter().collect())
    }
}
