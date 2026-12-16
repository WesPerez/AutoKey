//! User-initiated, read-only sample replay. No binding or input capability.
use super::*;
use crate::workflow::clipboard;
use collection::Reading;
use std::path::PathBuf;

type CachedNote = (bool, Option<u16>, &'static str);
pub(super) struct Map {
    pub index: usize,
    pub scene: Scene,
    image: eframe::egui::ColorImage,
    elapsed: f32,
    note: std::cell::Cell<Option<CachedNote>>,
}
impl Map {
    pub(super) fn status(&self, options: Options) -> &'static str {
        let jump = options.jump.is_some();
        if let Some((old_jump, rope, note)) = self.note.get() {
            if (old_jump, rope) == (jump, options.rope) {
                return note;
            }
        }
        let note = preview_status(&self.scene, jump, options.rope);
        self.note.set(Some((jump, options.rope, note)));
        note
    }
}

impl State {
    pub(super) fn select_map(&mut self, index: usize) {
        let Some(map) = self.samples.iter().find(|m| m.index == index) else {
            return;
        };
        self.elapsed = map.elapsed;
        self.scene = Some(map.scene.clone());
        self.preview = Some(map.image.clone());
        self.selected = Some(index);
    }
}

fn read_map(run: u64, index: usize, image: &image::RgbaImage) -> Option<Map> {
    let started = Instant::now();
    // Match the live top-left search. Never retain a full desktop-sized sample.
    let crop;
    let im = if image.width() > 800 || image.height() > 480 {
        crop =
            image::imageops::crop_imm(image, 0, 0, image.width().min(800), image.height().min(480))
                .to_image();
        &crop
    } else {
        image
    };
    let mut detector = Vision::default();
    let Some(scene) = detector.read(im).or_else(|| detector.clipped_sample(im)) else {
        crate::logging::navigation(
            "nav_samples",
            &format!(
                "run={run} index={} map=false {}",
                index + 1,
                detector.miss(im)
            ),
        );
        return None;
    };
    if scene.terrain.shelves.is_empty() || (scene.player.is_none() && scene.goal.is_none()) {
        crate::logging::navigation(
            "nav_samples",
            &format!(
                "run={run} index={} map=false reason=incomplete_map frame={:?} shelves={} player={:?} goal={:?}",
                index + 1, scene.frame, scene.terrain.shelves.len(), scene.player, scene.goal
            ),
        );
        return None;
    }
    Some(Map {
        note: Default::default(),
        index,
        image: map_preview(im, scene.frame),
        scene,
        elapsed: started.elapsed().as_secs_f32() * 1000.,
    })
}

pub(super) fn analyze(
    paths: Vec<PathBuf>,
    state: &Mutex<State>,
    cancel: &AtomicBool,
    escape: u64,
) -> Result<String> {
    let run = keys::owner();
    let paths = if paths.is_empty() {
        clipboard::image_paths()?
    } else {
        paths
    };
    ensure!(paths.len() <= 32, "一次最多测试 32 张样图");
    let total = paths.len().max(1);
    let mut maps = 0;
    let mut sequences = 0;
    let mut detector = arrows::Detector::default();
    crate::logging::navigation("nav_samples", &format!("run={run} count={total}"));
    for index in 0..total {
        ensure!(
            !cancel.load(Ordering::Acquire) && escape == crate::hook::escape_epoch(),
            "已停止样图测试"
        );
        let t = Instant::now();
        let image = match paths.get(index) {
            None => clipboard::read_sample(),
            Some(p) => clipboard::read_sample_file(p),
        };
        let mut map = None;
        let reading = match image {
            Ok(image) => {
                let decoded = t.elapsed();
                let begin = Instant::now();
                let detected = detector.read(&image);
                let elapsed = begin.elapsed();
                let reading = Reading::new(&detected);
                reading.log(run, index as u64 + 1, decoded, elapsed, &image, &detected);
                if reading.sequence.is_some() {
                    sequences += 1;
                }
                map = read_map(run, index, &image);
                if let Some(m) = &map {
                    maps += 1;
                    crate::logging::navigation(
                        "nav_samples",
                        &format!(
                            "run={run} index={} map_ms={:.2} scene={:?}",
                            index + 1,
                            m.elapsed,
                            m.scene
                        ),
                    );
                }
                reading
            }
            Err(error) => {
                crate::logging::navigation(
                    "nav_samples",
                    &format!("run={run} index={} error={error:#}", index + 1),
                );
                Reading {
                    sequence: None,
                    note: format!("{error:#}"),
                }
            }
        };
        let mut state = state.lock();
        state.prompts.push(reading);
        if let Some(m) = map {
            state.samples.push(m);
            if state.selected.is_none() {
                state.select_map(index);
            }
        }
    }
    Ok(format!(
        "{total} 张样图 · 地图 {maps} 张 · 方向 {sequences} 组 · 未发送按键"
    ))
}
