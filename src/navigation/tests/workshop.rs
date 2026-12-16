//! Replay the real marker pixels against a small independent movement model.
//! Coordinates, physics and the reply prompt are only accessible from this
//! test fixture. No window messages, desktop frames or native keyboard events.
use super::*;
use crate::input::tests::HiddenWindow;

pub(super) struct Stage {
    original: RgbaImage,
    clean: RgbaImage,
    frame: Rect,
    start: Point,
    p: Point,
    goal: Point,
    ledges: Vec<(i32, i32, i32)>,
    descent: Option<i32>,
    rope: Option<i32>,
    ascents: Vec<(i32, i32, i32)>,
    jumping: Option<Instant>,
    climbing: Option<i32>,
    slow_climb: bool,
    early_release: Option<(i32, i32)>,
    climbs: Vec<Duration>,
    radius: i32,
    waiting: Option<RgbaImage>,
    key: Option<(u16, Instant)>,
    arrows: RgbaImage,
    collected: bool,
    sequence: Vec<u16>,
    reads: usize,
    actions: usize,
    scans: usize,
    cancel: Arc<AtomicBool>,
}
impl Stage {
    pub fn frame(&mut self, region: Option<Rect>) -> Result<RgbaImage> {
        self.reads += 1;
        if self.reads > 200 {
            self.cancel.store(true, Ordering::Release);
            bail!("simulator read limit");
        }
        assert!(!self.collected);
        if let Some(land) = self.climbing {
            ensure!(
                self.key.is_some_and(|(k, _)| k == keys::UP),
                "climb interrupted"
            );
            // Test a one-pixel advance every other frame on the smaller map.
            // A smooth climb must not be mistaken for a stationary landing.
            if !self.slow_climb || self.reads.is_multiple_of(2) {
                let speed = if self.slow_climb { 1 } else { 2 };
                self.p.1 = (self.p.1 - speed).max(land);
            }
        }
        if let Some(land) = self.descent {
            self.p.1 = (self.p.1 + 7).min(land);
            if self.p.1 == land {
                self.descent = None;
            }
        }
        let [x, y, w, h] = self.frame;
        let mut page = match &self.waiting {
            Some(before) if self.reads <= 3 => before.clone(),
            _ => self.clean.clone(),
        };
        let point =
            |p: Point, i: i32, j: i32| ((p.0 + i + x as i32) as u32, (p.1 + j + y as i32) as u32);
        for i in -self.radius..=self.radius {
            for j in -self.radius..=self.radius {
                if i * i + j * j <= self.radius * (self.radius + 1) {
                    page[point(self.p, i, j)] = self.original[point(self.start, i, j)];
                }
            }
        }
        if let Some(r) = region {
            assert_eq!(r, self.frame);
            return Ok(image::imageops::crop_imm(&page, x, y, w, h).to_image());
        }
        Ok(page)
    }
    pub fn prompt(&mut self) -> Result<RgbaImage> {
        assert!(self.collected && self.sequence.is_empty());
        self.scans += 1;
        Ok(self.arrows.clone())
    }
    pub fn observe(&mut self, key: u16, up: bool) -> Result<()> {
        if self.waiting.is_some() {
            ensure!(self.reads > 5, "pressed before purple confirmation");
        }
        if !self.collected && key == keys::JUMP {
            if self.key.is_some_and(|(held, _)| held == keys::DOWN) {
                if up {
                    ensure!(self.jumping.take().is_some(), "down jump was not pressed");
                } else {
                    self.jumping = Some(Instant::now());
                    self.descent = self
                        .ledges
                        .iter()
                        .filter(|&&(l, r, y)| y > self.p.1 + 9 && (l..=r).contains(&self.p.0))
                        .map(|&(_, _, y)| y)
                        .min();
                    ensure!(self.descent.is_some(), "no floor under jump");
                }
                return Ok(());
            }
            if up {
                ensure!(
                    self.jumping.take().is_some() && self.climbing.is_some(),
                    "jump released before grab"
                );
            } else {
                ensure!(
                    self.key.is_none() && self.jumping.is_none(),
                    "unexpected jump"
                );
                self.jumping = Some(Instant::now());
            }
            return Ok(());
        }
        if !up {
            ensure!(self.key.is_none(), "overlapping held keys");
            self.key = Some((key, Instant::now()));
            self.actions += 1;
            if self.actions > 95 {
                self.cancel.store(true, Ordering::Release);
            }
            if !self.collected
                && key == keys::DOWN
                && self.rope.is_some_and(|x| (x - self.p.0).abs() <= 3)
            {
                self.descent = Some(self.goal.1);
            }
            if !self.collected && key == keys::UP {
                ensure!(
                    self.jumping
                        .is_some_and(|at| at.elapsed() >= Duration::from_millis(35)),
                    "missing jump before climb"
                );
                let &(_, _, top) = self
                    .ascents
                    .iter()
                    .find(|&&(x, bottom, _)| bottom == self.p.1 && (x - self.p.0).abs() <= 3)
                    .with_context(|| format!("no rope at {:?}", self.p))?;
                self.climbing = Some(top);
            }
            return Ok(());
        }
        let (old, at) = self.key.take().unwrap();
        ensure!(old == key, "release order");
        if self.collected {
            ensure!(self.scans >= 2, "direction before confirmation");
            self.sequence.push(key);
        } else if key == 90 {
            ensure!(
                (self.p.0 - self.goal.0).abs() <= 3 && (self.p.1 - self.goal.1).abs() <= 2,
                "collection at {:?} instead of {:?}",
                self.p,
                self.goal
            );
            self.collected = true;
        } else if key == keys::UP {
            let top = self.climbing.take().context("missing climb")?;
            if top != self.p.1 {
                self.early_release = Some((self.p.1, top));
                self.cancel.store(true, Ordering::Release);
            }
            ensure!(
                at.elapsed() >= Duration::from_millis(320),
                "did not hold up"
            );
            self.climbs.push(at.elapsed());
        } else if key == keys::DOWN {
            ensure!(
                at.elapsed() >= Duration::from_millis(180) || self.descent.is_some(),
                "down released too early"
            );
        } else {
            ensure!(
                matches!(key, keys::LEFT | keys::RIGHT),
                "invalid direction {key}"
            );
            let step = ((at.elapsed().as_millis() as i32 + 7) / 15).clamp(1, 8);
            self.p.0 += if key == keys::LEFT { -step } else { step };
            let (_, _, height) = self
                .ledges
                .iter()
                .copied()
                .find(|&(_, _, y)| (self.p.1 - y).abs() <= 2)
                .unwrap();
            if !self
                .ledges
                .iter()
                .any(|&(l, r, y)| height == y && (l..=r).contains(&self.p.0))
            {
                self.descent = self
                    .ledges
                    .iter()
                    .filter(|&&(l, r, y)| y > height && (l..=r).contains(&self.p.0))
                    .map(|a| a.2)
                    .min();
                ensure!(self.descent.is_some(), "fell off map at {:?}", self.p);
            }
        }
        Ok(())
    }
}
#[test]
#[ignore = "Real map pixels with simulated ledges, movement, prompts and exclusive test output."]
fn closed_loop_from_photos() {
    let win = HiddenWindow::create(Default::default());
    let binding = Arc::new(WindowBinding::for_hidden_window(win.0, win.0));
    keys::OBSERVER.with_borrow_mut(|slot| *slot = Some(observe));
    for (map, arrow, expected) in [
        (0, 8, [38, 38, 37, 37]),
        (1, 9, [39, 37, 37, 40]),
        (2, 9, [39, 37, 37, 40]),
        (3, 10, [37, 39, 38, 37]),
        (4, 11, [39, 37, 40, 39]),
        (5, 9, [39, 37, 37, 40]),
        (6, 10, [37, 39, 38, 37]),
        (7, 11, [39, 37, 40, 39]),
    ] {
        let cancel = Arc::new(AtomicBool::new(false));
        let original = photos::photo(map);
        let scene = Vision::default().read(&original).unwrap();
        let start = scene.player.unwrap();
        let [x, y, width, _] = scene.frame;
        let radius = if width == 277 { 7i32 } else { 10i32 };
        let mut clean = original.clone();
        for i in -radius..=radius {
            for j in -radius..=radius {
                if i * i + j * j <= radius * (radius + 1) {
                    clean[(
                        (x as i32 + start.0 + i) as u32,
                        (y as i32 + start.1 + j) as u32,
                    )] = BG;
                }
            }
        }
        // These supplied maps have no goal. Add the patch from MAP_7 only
        // after several idle frames, placing it on another level.
        let (goal, ascents) = match map {
            2 => ((78, 54), vec![]),
            3 => ((143, 56), vec![(166, 75, 56)]),
            4 => ((214, 84), vec![(249, 111, 84)]),
            5 => (
                (123, 55),
                vec![(78, 140, 108), (124, 108, 80), (91, 80, 55)],
            ),
            _ => (scene.goal.unwrap(), vec![]),
        };
        let waiting = scene.goal.is_none().then(|| clean.clone());
        if waiting.is_some() {
            let donor = photos::photo(6);
            let patch = image::imageops::crop_imm(&donor, 224 - 14, 296 - 14, 29, 29).to_image();
            let side = if width == 277 { 19 } else { 29 };
            let patch =
                image::imageops::resize(&patch, side, side, image::imageops::FilterType::Triangle);
            let l = x + goal.0 as u32 - side / 2;
            let t = y + goal.1 as u32 - side / 2;
            for (i, j, pixel) in patch.enumerate_pixels() {
                if i.abs_diff(side / 2) + j.abs_diff(side / 2) <= side / 2 {
                    clean[(l + i, t + j)] = *pixel;
                }
            }
        }
        let (ledges, descent, rope) = match map {
            0 => (
                vec![(218, 258, 60), (158, 275, 111), (6, 405, 142)],
                None,
                None,
            ),
            1 => (
                vec![(186, 259, 84), (159, 276, 111), (7, 407, 140)],
                Some(84),
                None,
            ),
            2 => (vec![(52, 99, 37), (36, 96, 54)], None, Some(61)),
            3 => (vec![(105, 184, 75), (124, 172, 56)], None, None),
            4 => (vec![(159, 276, 111), (186, 259, 84)], None, None),
            5 => (
                vec![(7, 407, 140), (54, 142, 108), (54, 143, 80), (77, 148, 55)],
                None,
                None,
            ),
            6 => (vec![(159, 276, 111), (7, 407, 139)], None, Some(186)),
            7 => (
                vec![(186, 259, 85), (159, 276, 112), (7, 407, 140)],
                None,
                Some(186),
            ),
            _ => unreachable!(),
        };
        let icon = image::open(std::env::var_os(format!("ARROW_{arrow}")).unwrap())
            .unwrap()
            .into_rgba8();
        let mut arrows = RgbaImage::from_pixel(1920, 1080, Rgba([17, 36, 61, 255]));
        image::imageops::replace(&mut arrows, &icon, 415, 300);
        image::imageops::replace(&mut arrows, &original, 0, 0);
        let stage = Stage {
            original,
            clean,
            frame: scene.frame,
            start,
            p: start,
            goal,
            ledges,
            descent,
            rope,
            radius,
            ascents,
            jumping: None,
            climbing: None,
            slow_climb: map == 3,
            early_release: None,
            climbs: vec![],
            waiting,
            key: None,
            arrows,
            collected: false,
            sequence: vec![],
            reads: 0,
            actions: 0,
            scans: 0,
            cancel: cancel.clone(),
        };
        SIM.with_borrow_mut(|s| s.workshop = Some(stage));
        let (commands, rx) = std::sync::mpsc::channel();
        let mut w = Worker {
            tasks: Tasks {
                book: Default::default(),
                commands,
            },
            run_id: keys::owner(),
            frames: 0,
            options: Options {
                collect: Some(90),
                ..Default::default()
            },
            gate: Default::default(),
            binding: binding.clone(),
            snap: binding.snapshot().unwrap(),
            cancel,
            epoch: 0,
            escape: None,
            state: Default::default(),
            vision: Default::default(),
            roi: None,
            wide_capture: false,
            last_preview: None,
            target: None,
        };
        let result = w.run(false);
        assert!(matches!(
            rx.try_recv(),
            Ok(crate::AppCommand::ResumeAutomatic { run, generation, .. }) if run == w.run_id && generation == w.snap.generation()
        ));
        assert!(rx.try_recv().is_err());
        let stage = SIM.with_borrow_mut(|s| s.workshop.take().unwrap());
        println!("workshop={} start={start:?} end={:?} goal={goal:?} actions={} maps={} prompts={} sequence={:?} climbs={:?} result={result:?}", map+1,stage.p,stage.actions,stage.reads,stage.scans,stage.sequence,stage.climbs);
        assert_eq!(
            stage.early_release,
            None,
            "map {} released before reaching the top",
            map + 1
        );
        assert!(result.is_ok(), "{result:?} last={:?}", w.state.lock().scene);
        assert_eq!(stage.climbs.len(), stage.ascents.len());
        assert!(stage.jumping.is_none() && stage.climbing.is_none());
        assert_eq!(stage.sequence, expected);
        assert_eq!(stage.scans, 2);
        assert!(stage.key.is_none() && !keys::unreleased() && !w.gate.automatic_paused());
        assert!(win.key_message().is_none());
    }
    crate::logging::flush_navigation();
    keys::OBSERVER.with_borrow_mut(|slot| *slot = None);
}
