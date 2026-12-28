//! Small, independent counters: never rewrite template PNGs or rebuild a matcher
//! when a hit arrives. One store serializes reset/increment across profiles.
use anyhow::{Context, Result};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    time::{Duration, Instant},
};

const SAVE_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Default, Clone, Serialize, Deserialize)]
struct Book {
    profiles: BTreeMap<String, BTreeMap<u64, u64>>,
}

struct State {
    book: Book,
    path: Option<PathBuf>,
    revision: u64,
    saved_revision: u64,
    last_attempt: Instant,
}
impl Default for State {
    fn default() -> Self {
        Self {
            book: Book::default(),
            path: None,
            revision: 0,
            saved_revision: 0,
            last_attempt: Instant::now(),
        }
    }
}

#[derive(Default)]
struct Counters {
    state: Mutex<State>,
    saving: Mutex<()>,
}
impl Counters {
    fn load(&self, path: PathBuf) -> Result<()> {
        let _saving = self.saving.lock();
        let book = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("识图次数文件损坏，已保留原文件：{}", path.display()))?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Book::default(),
            Err(error) => return Err(error).context("无法读取识图次数"),
        };
        *self.state.lock() = State {
            book,
            path: Some(path),
            ..State::default()
        };
        Ok(())
    }

    fn snapshot(&self, profile: &str) -> BTreeMap<u64, u64> {
        self.state
            .lock()
            .book
            .profiles
            .get(profile)
            .cloned()
            .unwrap_or_default()
    }

    fn record(&self, profile: &str, hits: &[u64]) {
        if hits.is_empty() {
            return;
        }
        let mut state = self.state.lock();
        let counts = state.book.profiles.entry(profile.into()).or_default();
        // AlertRound already deduplicates all target IDs in a round.
        for id in hits {
            let count = counts.entry(*id).or_default();
            *count = count.saturating_add(1);
        }
        state.revision = state.revision.wrapping_add(1);
    }

    fn reset(&self, profile: &str, id: u64) {
        let mut state = self.state.lock();
        if state
            .book
            .profiles
            .get_mut(profile)
            .is_some_and(|counts| counts.remove(&id).is_some())
        {
            state.revision = state.revision.wrapping_add(1);
        }
    }

    fn flush(&self, force: bool) -> Result<()> {
        let _saving = self.saving.lock();
        let (path, book, revision) = {
            let mut state = self.state.lock();
            if state.revision == state.saved_revision
                || (!force && state.last_attempt.elapsed() < SAVE_INTERVAL)
            {
                return Ok(());
            }
            let Some(path) = state.path.clone() else {
                return Ok(());
            };
            state.last_attempt = Instant::now();
            (path, state.book.clone(), state.revision)
        };
        // Do disk I/O without blocking the UI's reset or monitor's increments.
        crate::config::write_json_atomic(&path, &book).context("无法保存识图次数")?;
        self.state.lock().saved_revision = revision;
        Ok(())
    }
}

static COUNTERS: once_cell::sync::Lazy<Counters> = once_cell::sync::Lazy::new(Counters::default);

pub(crate) fn try_revision() -> Option<u64> {
    COUNTERS.state.try_lock().map(|state| state.revision)
}

pub fn initialize() -> Result<()> {
    COUNTERS.load(crate::config::app_directory().join("image-monitor-counts.json"))
}
pub fn snapshot(profile: &str) -> BTreeMap<u64, u64> {
    COUNTERS.snapshot(profile)
}
pub fn record(profile: &str, hits: &[u64]) {
    COUNTERS.record(profile, hits);
}
pub fn reset(profile: &str, id: u64) {
    COUNTERS.reset(profile, id);
}
pub fn flush(force: bool) -> Result<()> {
    COUNTERS.flush(force)
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            Self(
                std::env::temp_dir()
                    .join(format!("AutoKeyCounts{}", fastrand::u64(..)))
                    .join("counts.json"),
            )
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(self.0.parent().unwrap());
        }
    }

    #[test]
    fn counts_survive_reload_and_only_explicit_reset_clears_selected_image() {
        let fixture = Fixture::new();
        let first = Counters::default();
        first.load(fixture.0.clone()).unwrap();
        first.record("默认", &[7, 8]);
        first.record("默认", &[7]);
        first.record("配置2", &[7]);
        first.flush(true).unwrap();
        let second = Counters::default();
        second.load(fixture.0.clone()).unwrap();
        assert_eq!(second.snapshot("默认"), BTreeMap::from([(7, 2), (8, 1)]));
        second.record("默认", &[7]);
        assert_eq!(second.snapshot("默认")[&7], 3);
        second.reset("默认", 7);
        second.flush(true).unwrap();
        let third = Counters::default();
        third.load(fixture.0.clone()).unwrap();
        assert_eq!(third.snapshot("默认"), BTreeMap::from([(8, 1)]));
        assert_eq!(third.snapshot("配置2")[&7], 1);
        third.record("默认", &[7]);
        assert_eq!(third.snapshot("默认")[&7], 1);
    }

    #[test]
    fn frequent_hits_are_batched_and_final_flush_includes_latest_reset() {
        let fixture = Fixture::new();
        let counts = Counters::default();
        counts.load(fixture.0.clone()).unwrap();
        for _ in 0..1000 {
            counts.record("默认", &[1]);
            counts.flush(false).unwrap();
        }
        assert!(!fixture.0.exists());
        counts.state.lock().last_attempt = Instant::now() - SAVE_INTERVAL;
        counts.flush(false).unwrap();
        let saved: Book = serde_json::from_slice(&std::fs::read(&fixture.0).unwrap()).unwrap();
        assert_eq!(saved.profiles["默认"][&1], 1000);
        counts.reset("默认", 1);
        counts.record("默认", &[1]);
        counts.flush(true).unwrap();
        let saved: Book = serde_json::from_slice(&std::fs::read(&fixture.0).unwrap()).unwrap();
        assert_eq!(saved.profiles["默认"][&1], 1);
    }

    #[test]
    fn failed_saves_remain_dirty_and_invalid_files_are_not_overwritten() {
        let fixture = Fixture::new();
        let counts = Counters::default();
        counts.load(fixture.0.clone()).unwrap();
        counts.record("默认", &[1]);
        std::fs::create_dir_all(&fixture.0).unwrap();
        assert!(counts.flush(true).is_err());
        {
            let state = counts.state.lock();
            assert_ne!(state.revision, state.saved_revision);
        }
        std::fs::remove_dir(&fixture.0).unwrap();
        counts.flush(true).unwrap();
        let bytes = b"invalid counts";
        std::fs::write(&fixture.0, bytes).unwrap();
        let other = Counters::default();
        assert!(other.load(fixture.0.clone()).is_err());
        other.record("默认", &[1]);
        other.flush(true).unwrap();
        assert_eq!(std::fs::read(&fixture.0).unwrap(), bytes);
    }
}
