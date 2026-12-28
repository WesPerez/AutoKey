//! Standalone offline benchmark. The Python runner supplies either version of the engine.
mod mushroom;

use mushroom::{EngineAction, MushroomEngine, Phase};
use std::{path::PathBuf, time::Instant};

fn main() {
    let base = PathBuf::from(std::env::args_os().nth(1).expect("manifest directory"));
    for fixture in ["mogu_full", "mogu_18s"] {
        let dir = base.join(fixture);
        let mut engine = MushroomEngine::new();
        let mut prev = None;
        let mut lock = None;
        let mut actions = Vec::new();
        let mut durations = Vec::new();
        let manifest = std::fs::read_to_string(dir.join("manifest.csv")).unwrap();
        for row in manifest.lines().filter(|s| !s.trim().is_empty()) {
            let mut fields = row.rsplitn(3, ',');
            let ms = fields.next().unwrap().parse::<u64>().unwrap();
            let idx = fields.next().unwrap().parse::<u32>().unwrap();
            let file = dir.join(fields.next().unwrap());
            if let Some((last_idx, last_ms)) = prev {
                assert!(idx > last_idx && ms >= last_ms, "out-of-order frame {idx}");
            }
            let dt = ms - prev.map_or(0, |(_, t)| t);
            prev = Some((idx, ms));
            let pixels = image::open(file).unwrap().to_rgba8();
            let start = Instant::now();
            let action = engine.step(&pixels, u32::try_from(dt).unwrap());
            durations.push(start.elapsed().as_nanos() as u64);
            if lock.is_none() && engine.phase() == Phase::TrackingShuffle {
                lock = Some((idx, engine.target_slot().unwrap()));
            }
            match action {
                EngineAction::ClickDigit { round, slot, .. } => {
                    actions.push((idx, round, slot));
                    engine.report_click_result(true);
                }
                EngineAction::ClickConfirm { .. } => {
                    actions.push((idx, 0, 0));
                    engine.report_click_result(true);
                }
                EngineAction::None => {}
            }
        }
        durations.sort_unstable();
        let n = durations.len();
        assert!(n > 0);
        let sum = durations.iter().sum::<u64>() as f64 / 1e6;
        let pct = |p| durations[n * p / 100] as f64 / 1e6;
        println!(
            "{fixture} {n} avg={:.6} p50={:.6} p95={:.6} p99={:.6} sum={sum:.3} lock={lock:?} actions={actions:?} answers={:?} end={:?} completed={}",
            sum / n as f64, pct(50usize), pct(95), pct(99),
            engine.answers(), engine.phase(), engine.completed_runs()
        );
    }
}
