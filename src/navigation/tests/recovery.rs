use super::*;
use plan::{Rope, Shelf};

// Recreate approaches at their logged minimap resolutions. The
// controller sees only synthetic pixels and receives no landing coordinates.
pub(super) struct Replay {
    run: u32,
    reads: usize,
    scans: usize,
    inputs: Vec<u16>,
    held: Vec<u16>,
    landed: Option<Instant>,
    released: Option<Instant>,
}
impl Replay {
    // Independent, quantised movement model for the complete crossing.
    // A first drop near the gap catches the short intermediate floor.
    fn crossing(&self) -> Point {
        let mut p: Point = (221, 52);
        for &key in &self.inputs {
            match key {
                keys::LEFT => p.0 -= 5,
                keys::RIGHT => p.0 += 5,
                keys::JUMP => {}
                keys::DOWN => {
                    p.1 = match p {
                        (197..=247, 52) => 73,
                        (36..=95, 37) => 54,
                        (36..=95, 54) => 71,
                        (_, 52 | 73) => 94,
                        _ => panic!("unsupported drop {p:?} {:?}", self.inputs),
                    };
                }
                97 if (51..=99).contains(&p.0) && p.1 == 94 => p.1 = 37,
                _ => panic!("unexpected key {key} at {p:?} {:?}", self.inputs),
            }
        }
        p
    }

    pub fn finished(&self) -> bool {
        (self.run == 81 && self.inputs.ends_with(&[keys::LEFT, keys::LEFT]) && self.reads >= 4)
            || (self.run == 85 && self.landed.is_some() && self.reads >= 10)
            || (self.run == 90 && self.inputs == [keys::DOWN, keys::UP] && self.reads >= 3)
            || (self.run == 94 && self.landed.is_some() && self.reads >= 12)
    }
    pub fn frame(&mut self) -> Result<RgbaImage> {
        self.reads += 1;
        assert!(
            self.reads < 95,
            "replay {} stalled inputs={:?} held={:?}",
            self.run,
            self.inputs,
            self.held
        );
        if self.run == 91 {
            // Run 258: the skill overshoots the destination and the marker
            // stays outside the ledge. Neither vertical hold moves it. Once
            // moved safely inside, the verified jump-down reaches the lower
            // shelf and ordinary navigation can continue.
            let mut p = (79, 69);
            let mut previous = None;
            for &key in &self.inputs {
                match key {
                    97 if p == (79, 69) => p = (79, 47),
                    keys::DOWN if previous == Some(keys::JUMP) && p.1 == 47 => p.1 = 69,
                    keys::DOWN | keys::UP | keys::JUMP => {}
                    keys::LEFT => p.0 = (p.0 - 5).max(51),
                    keys::RIGHT => p.0 = (p.0 + 5).min(99),
                    _ => panic!("unexpected escape {:?}", self.inputs),
                }
                previous = Some(key);
            }
            if self.inputs == [97] && self.reads <= 2 {
                p.1 = 40;
            }
            return Ok(compact_floors::scene_image(p, (91, 67)));
        }
        if matches!(self.run, 92 | 94) {
            // Run 178: JumpDown from (55, 47) stops at an unmodeled ledge
            // (55, 59). Both vertical holds stall, then a fallback JumpDown
            // reaches (55, 69) and the normal route finishes at (91, 67).
            let mut p: Point = (55, 47);
            let mut drops = 0;
            let mut prev = 0;
            for &key in &self.inputs {
                match key {
                    keys::JUMP | keys::UP => {}
                    keys::DOWN if prev == keys::JUMP => {
                        drops += 1;
                        p = match drops {
                            1 => (55, 59),
                            2 => (55, 69),
                            3 => (92, 68),
                            _ => p,
                        };
                    }
                    keys::DOWN => {}
                    keys::RIGHT if p.1 == 69 => p.0 = (p.0 + 12).min(79),
                    97 if p == (79, 69) => p = (79, 57),
                    keys::RIGHT if p.1 == 57 => p.0 = (p.0 + 13).min(92),
                    keys::LEFT if p.1 == 68 => p.0 = (p.0 - 1).max(91),
                    _ => panic!("unexpected input {key} at {p:?} {:?}", self.inputs),
                }
                prev = key;
            }
            if self.run == 94
                && self.inputs.windows(6).any(|keys| {
                    keys == [
                        keys::JUMP,
                        keys::DOWN,
                        keys::DOWN,
                        keys::UP,
                        keys::JUMP,
                        keys::DOWN,
                    ]
                })
                && p.0.abs_diff(91) <= 2
                && p.1.abs_diff(67) <= 2
            {
                self.landed.get_or_insert_with(Instant::now);
            }
            return Ok(compact_floors::scene_image(p, (91, 67)));
        }
        if self.run == 93 {
            // Run 165: starts at the unmodeled ledge (55, 59) with goal above
            // at (57, 46). Vertical holds stall, then Lift(97) reaches (55, 47).
            let mut p = (55, 59);
            for &key in &self.inputs {
                match key {
                    keys::DOWN | keys::UP => {}
                    97 if p == (55, 59) => p = (55, 47),
                    keys::RIGHT if p.1 == 47 => p.0 = (p.0 + 2).min(57),
                    _ => panic!("unexpected input {key} at {p:?} {:?}", self.inputs),
                }
            }
            return Ok(compact_floors::scene_image(p, (57, 46)));
        }
        if (88..=90).contains(&self.run) {
            // Start inside a split. A vertical hold alone has no effect.
            let mut p = (103, 57);
            for (i, &key) in self.inputs.iter().enumerate() {
                match key {
                    keys::JUMP | keys::UP => {}
                    keys::DOWN if i > 0 && self.inputs[i - 1] == keys::JUMP && self.run == 88 => {
                        p.1 = if p.1 == 57 { 68 } else { 81 };
                    }
                    keys::DOWN => {}
                    keys::LEFT if p.1 == 81 => p.0 -= 4,
                    _ => panic!("unexpected input at {p:?} {:?}", self.inputs),
                }
            }
            return Ok(compact_floors::scene_image(p, (87, 80)));
        }
        if self.run == 87 {
            let p = if self.inputs.last() == Some(&keys::LEFT) {
                if self.reads == 1 {
                    (165, 63)
                } else {
                    (161, 63)
                }
            } else if self.held == [keys::UP] || self.inputs.contains(&keys::UP) {
                (170, 63)
            } else {
                (170, 72)
            };
            return Ok(compact_floors::scene_image(p, (160, 63)));
        }
        if self.run == 86 {
            // Run 225. Drop from 58, pause at 64. The lower floor is at
            // 68. No arrival or automatic resume before the actual landing.
            let y = if self.inputs.is_empty() {
                58
            } else if self.reads < 12 {
                64
            } else {
                self.landed.get_or_insert_with(Instant::now);
                68
            };
            return Ok(compact_floors::scene_image((132, y), (134, 67)));
        }
        if matches!(self.run, 82..=85) {
            if self.run == 85 && self.inputs.contains(&keys::UP) {
                // No progress on either hold. After release the user walks to
                // the lower platform, then releases Right. Do not take over
                // early or require the original purple marker to disappear.
                let walking = self.inputs.last() == Some(&keys::UP);
                if walking {
                    match self.reads {
                        3 => crate::release_recovery::passed_input(keys::RIGHT, true),
                        7 => {
                            crate::release_recovery::passed_input(keys::RIGHT, false);
                            self.released = Some(Instant::now());
                        }
                        _ => {}
                    }
                }
                let p = if !walking && self.reads == 1 {
                    (127, 68)
                } else if !walking {
                    self.landed.get_or_insert_with(Instant::now);
                    (132, 68)
                } else if self.reads < 3 {
                    (132, 58)
                } else {
                    (121, 68)
                };
                return Ok(compact_floors::scene_image(p, (134, 67)));
            }
            // A failed drop leaves the marker inside the upper support band.
            // Lateral taps do nothing. Only a sustained, jump-free hold works.
            let down = self.held == [keys::DOWN] && self.inputs.contains(&keys::JUMP);
            if self.run == 84 && down {
                return Ok(RgbaImage::from_pixel(189, 95, BG));
            }
            let y = if self.landed.is_some() {
                68
            } else if down && self.run == 82 {
                if self.reads < 3 {
                    58 + 2 * self.reads as i32
                } else if self.reads < 11 {
                    // Four pixels short of the lower endpoint, already
                    // inside the wider floor classification band.
                    64
                } else {
                    self.landed = Some(Instant::now());
                    68
                }
            } else if self.inputs.is_empty() || self.held == [keys::UP] {
                57
            } else {
                58
            };
            return Ok(compact_floors::scene_image((132, y), (134, 67)));
        }
        let recovering =
            self.inputs.as_slice() == [keys::JUMP, keys::DOWN] && self.held.contains(&keys::DOWN);
        if self.run == 58 && recovering {
            return Ok(RgbaImage::from_pixel(277, 117, BG));
        }
        if matches!(self.run, 80 | 81) {
            // Short strand hidden by the marker after the initial grab.
            let p = match (self.inputs.as_slice(), self.held.as_slice()) {
                ([], _) => (32, 54),
                ([keys::JUMP], _) | ([keys::JUMP, keys::UP], []) => (32, 48),
                // Both exits fail once on a covered short strand. The next
                // encounter must still recognize it, with no jump or A.
                ([keys::JUMP, keys::UP], [keys::UP])
                | ([keys::JUMP, keys::UP, keys::UP], _)
                | ([keys::JUMP, keys::UP, keys::UP, keys::DOWN], [])
                    if self.run == 81 =>
                {
                    (32, 48)
                }
                ([.., keys::LEFT, keys::LEFT], _) => (22, 42),
                ([.., keys::LEFT], _) => (27, 42),
                _ => (32, 42),
            };
            return Ok(short_strand(p, self.inputs.is_empty()));
        }
        if matches!(self.run, 72..=76 | 78..=79) {
            // A successful grab can pause midway, including just inside
            // the broad platform search tolerance. Only Up may resume it.
            let held_up = self.held == [keys::UP];
            let mid = if self.run == 76 { 61 } else { 65 };
            let y = match (self.run, self.inputs.as_slice(), held_up) {
                (79, [], false) => 74,
                (79, [keys::JUMP], true) => {
                    if self.reads == 1 {
                        crate::release_recovery::passed_input(90, true);
                        crate::release_recovery::passed_input(90, false);
                    }
                    65
                }
                (79, _, false) => 65,
                // The minimap can freeze inside the last three pixels.
                // If Up is released there, the player never reaches the top.
                (78, [], false) => 74,
                (78, [keys::JUMP], true) => {
                    if self.released.unwrap().elapsed() < Duration::from_millis(520) {
                        60
                    } else {
                        self.landed.get_or_insert_with(Instant::now);
                        56
                    }
                }
                (78, _, false) => {
                    ensure!(self.landed.is_some(), "Up released before the top");
                    56
                }
                (73 | 76, [], false) => 74,
                (73 | 76, [keys::JUMP], true) => mid,
                (73 | 76, [keys::JUMP, keys::UP], false) => mid,
                (74, _, _) => mid,
                (75, _, true) => return Ok(RgbaImage::from_pixel(277, 117, BG)),
                (_, [], false) => mid,
                (_, _, true) => 56,
                (_, [.., keys::UP] | [.., keys::LEFT], false) => 56,
                _ => panic!("unexpected recovery {:?}", self.inputs),
            };
            let x = if self.inputs.last() == Some(&keys::LEFT) {
                156
            } else {
                166
            };
            let mut im = workshop_background();
            workshop_marker(&mut im, (233, 84), false);
            workshop_marker(&mut im, (x * 414 / 277, y * 175 / 117), true);
            return Ok(image::imageops::resize(
                &im,
                277,
                117,
                image::imageops::FilterType::Nearest,
            ));
        }
        if self.run == 491 {
            let mut p = (47, 50);
            for &key in &self.inputs {
                match key {
                    keys::JUMP => (),
                    keys::DOWN if p == (47, 50) => p.1 = 63,
                    keys::RIGHT if p.1 == 63 => p.0 += 6,
                    97 if p.1 == 63 && (157..=172).contains(&p.0) => p.1 = 38,
                    _ => panic!("unexpected action {key} at {p:?} {:?}", self.inputs),
                }
            }
            match (self.inputs.last(), self.reads) {
                (Some(&keys::DOWN), 1..=3) => p.1 = 50 + 3 * self.reads as i32,
                (Some(97), 1..=4) => p.1 = 63 - 5 * self.reads as i32,
                _ if p.1 == 38 => {
                    self.landed.get_or_insert_with(Instant::now);
                }
                _ => {}
            }
            return Ok(compact_floors::short_image(p));
        }
        if self.run == 529 {
            let mut p = (10, 81);
            for &key in &self.inputs {
                match key {
                    keys::RIGHT => p.0 += 4,
                    keys::LEFT => p.0 -= 4,
                    97 if p.1 == 81 && (20..=41).contains(&p.0) => p.1 = 52,
                    keys::JUMP => (),
                    keys::DOWN if p.1 == 52 && (23..=41).contains(&p.0) => p.1 = 69,
                    _ => panic!("unexpected action {key} at {p:?} {:?}", self.inputs),
                }
            }
            if p.1 == 69 {
                self.landed.get_or_insert_with(Instant::now);
            }
            match (self.inputs.last(), self.reads) {
                (Some(97), 1..=5) => p.1 = 81 - 5 * self.reads as i32,
                (Some(&keys::DOWN), 1..=3) => p.1 = 52 + 4 * self.reads as i32,
                _ => {}
            }
            return Ok(compact_floors::scene_image(p, (68, 68)));
        }
        let p: Point = match (self.run, self.inputs.as_slice()) {
            (56..=59 | 61..=63, []) => (166, 57),
            (59, _) if recovering => (164, (65 + self.reads as i32 * 3).min(74)),
            (59 | 62, _) => (164, 65),
            (60, []) if self.held.contains(&keys::DOWN) => (164, 74),
            (60, []) => (164, 65),
            (60, [keys::DOWN]) => (164, 74),
            (60, [keys::DOWN, keys::RIGHT]) if self.reads == 1 => (172, 74),
            (60, [keys::DOWN, keys::RIGHT]) => (180, 74),
            (61, _) => (164, (58 + self.reads as i32 * 2).min(74)),
            (63, _) => (164, 58),
            (56, _) if recovering => (164, (58 + self.reads as i32 * 3).min(74)),
            (56..=58, _) => (164, 58),
            // Drop toward a valid floor, but drift onto the logged fringe.
            // Also start on the same fringe, and simulate a blocked correction.
            (64, []) => (221, 52),
            (64, [keys::JUMP, keys::DOWN]) if self.reads == 1 => (197, 60),
            (64, [keys::JUMP, keys::DOWN]) | (65 | 66, []) | (66, [keys::RIGHT]) => (197, 73),
            (64 | 65, [.., keys::RIGHT]) => {
                let dx = self.inputs.iter().filter(|&&k| k == keys::RIGHT).count();
                ([0, 202, 212, 220][dx], 74)
            }
            (67, _) => self.crossing(),
            // Lift from a clear column, but drift onto the logged lip.
            // Also start already stranded there. No human repositioning.
            (68, []) => (140, 94),
            (68, [97]) => match self.reads {
                1 => (143, 40),
                2..=4 => (143, 21),
                _ => (143, 40),
            },
            (69, []) => (143, 40),
            (68, [97, keys::DOWN]) => (143, 57),
            (68 | 69, [.., keys::RIGHT]) if self.inputs.contains(&keys::DOWN) => {
                let steps = self
                    .inputs
                    .iter()
                    .filter(|&&key| key == keys::RIGHT)
                    .count();
                (if steps == 1 { 150 } else { 157 }, 57)
            }
            (68 | 69, [.., keys::RIGHT]) => {
                let steps = self
                    .inputs
                    .iter()
                    .filter(|&&key| key == keys::RIGHT)
                    .count();
                (if steps == 1 { 150 } else { 157 }, 40)
            }
            (68 | 69, [.., keys::JUMP, keys::DOWN]) => (157, 57),
            // Land one pixel before the diamond disappears, then require
            // several more pulses after the first partially covered frame.
            (70, []) => (144, 44),
            (70, [keys::JUMP, keys::DOWN, steps @ ..]) => {
                assert!(steps.iter().all(|&key| key == keys::LEFT));
                self.landed.get_or_insert_with(Instant::now);
                ([144, 143, 142, 140, 139][steps.len()], 54)
            }
            (71, []) => (98, 23),
            (71, [keys::JUMP, keys::DOWN]) if self.reads == 1 => (96, 30),
            (71, [keys::JUMP, keys::DOWN, steps @ ..]) => {
                assert!(steps.iter().all(|&key| key == keys::LEFT));
                self.landed.get_or_insert_with(Instant::now);
                ([96, 94, 92][steps.len()], 33)
            }
            // Independent movement carries the player through the air for
            // longer than a horizontal pulse's braking deadline.
            (77, []) => (109, 74),
            (77, [keys::RIGHT]) => {
                // Drive the independent jump by real time, not by how many
                // frames a busy machine can generate inside the deadline.
                let ms = self.released.unwrap().elapsed().as_millis();
                if ms < 850 {
                    (109 + (ms * 51 / 850) as i32, 64)
                } else {
                    (160, 75)
                }
            }
            (77, [keys::RIGHT, keys::RIGHT]) => (168, 75),
            (94, []) => (178, 94),
            (94, [97]) => match self.reads {
                1..=2 => (178, 76),
                3..=5 => (178, 67),
                _ => (178, 75),
            },
            (156, []) => match self.reads {
                1..=4 => (178, 57),
                5 => (178, 64),
                _ => (178, 75),
            },
            // The fifth frame follows acquisition. The dot has left the
            // original position, although still inside the support band.
            (281, []) => match self.reads {
                1..=4 => (91, 23),
                5..=6 => (91, 20),
                7 => (92, 19),
                8 => (93, 21),
                _ => (91, 23),
            },
            (281, [keys::JUMP, keys::DOWN]) => {
                self.landed.get_or_insert_with(Instant::now);
                (91, 33)
            }
            // The player continues to move for over two seconds after
            // control changes hands. Only the final approach needs input.
            (426, []) => match self.reads {
                1..=4 => (178, 54),
                5..=55 => {
                    let i = self.reads as i32 - 5;
                    (178 - i * 91 / 51, if i % 20 < 10 { 45 } else { 54 })
                }
                _ => {
                    self.landed.get_or_insert_with(Instant::now);
                    (87, 53)
                }
            },
            (426, [keys::LEFT]) => (84, 54),
            (426, [keys::LEFT, keys::LEFT]) => (80, 54),
            (178, []) => (67, 54),
            (178, [97]) => match self.reads {
                1 => (67, 42),
                2 => (67, 35),
                3 => (67, 31),
                4 => (67, 27),
                5 => (67, 23),
                6..=15 => (67, 16),
                _ => (67, 21),
            },
            (178, [97, keys::JUMP, keys::DOWN]) => {
                self.landed.get_or_insert_with(Instant::now);
                (67, 31)
            }
            (177, []) => (145, 37),
            (177, [97]) => match self.reads {
                1 => (145, 30),
                2..=12 => (145, 21),
                13 => (145, 22),
                _ => {
                    self.landed.get_or_insert_with(Instant::now);
                    (145, 26)
                }
            },
            (158, []) => (188, 52),
            (158, [keys::LEFT]) => (184, 52),
            (158, [keys::LEFT, keys::LEFT]) => (181, 74),
            _ => panic!("unexpected input run={} {:?}", self.run, self.inputs),
        };
        if self.run == 426 {
            return Ok(compact_ruins(p, (78, 53)));
        }
        if matches!(self.run, 177 | 178) {
            return Ok(compact_ruins(p, (67, 30)));
        }
        if self.run == 70 {
            return Ok(compact_ruins(p, (136, 53)));
        }
        if matches!(self.run, 71 | 281) {
            return Ok(compact_ruins(p, (89, 32)));
        }
        // Draw the diamond only on frames where the log reported it visible.
        let mut im = workshop_background();
        if self.run == 77 {
            if p.0 < 168 {
                workshop_marker(&mut im, (253, 111), false);
            }
        } else if matches!(self.run, 68 | 69) {
            if p.1 == 57 && p.0 >= 154 {
                self.landed.get_or_insert_with(Instant::now);
            } else {
                workshop_marker(&mut im, (238, 84), false);
            }
        } else if self.run == 67 {
            workshop_marker(&mut im, (127, 107), false);
            if p.1 == 71 && p.0.abs_diff(85) <= 3 {
                self.landed.get_or_insert_with(Instant::now);
            }
        } else if (64..=66).contains(&self.run) {
            workshop_marker(&mut im, (330, 111), false);
        } else if self.run <= 63 || p.1.abs_diff(74i32) > 9 {
            workshop_marker(&mut im, (269, 111), false);
        }
        if (p.1 == 74 || p.1 == 75) && (self.run != 77 || !self.inputs.is_empty()) {
            self.landed.get_or_insert_with(Instant::now);
        }
        workshop_marker(&mut im, (p.0 * 414 / 277, p.1 * 175 / 117), true);
        Ok(image::imageops::resize(
            &im,
            277,
            117,
            image::imageops::FilterType::Nearest,
        ))
    }

    pub fn key(&mut self, key: u16, up: bool) -> Result<()> {
        if self.run == 82 && !up && key == keys::DOWN && !self.inputs.is_empty() {
            self.reads = 0;
        }
        if self.run == 85 && !up && self.inputs.contains(&keys::UP) {
            assert_eq!(key, keys::RIGHT);
            assert!(
                self.reads >= 7 && self.released.unwrap().elapsed() >= Duration::from_millis(750)
            );
        }
        if up {
            if self.held == [keys::JUMP, keys::UP] {
                assert_eq!(key, keys::JUMP);
                self.held.remove(0);
            } else {
                assert_eq!(self.held.pop(), Some(key));
            }
            self.inputs.push(key);
            self.released = Some(Instant::now());
            self.reads = 0;
        } else {
            assert!(!self.held.contains(&key));
            assert!(
                self.held.is_empty()
                    || (key == keys::JUMP && self.held == [keys::DOWN])
                    || (key == keys::UP && self.held == [keys::JUMP])
            );
            self.held.push(key);
            if self.run <= 63 && self.inputs == [keys::JUMP, keys::DOWN] {
                self.reads = 0;
            }
            if (self.run == 426 && self.inputs.is_empty())
                || (self.run == 77 && self.inputs.len() == 1)
            {
                assert!(
                    self.landed
                        .is_some_and(|t| t.elapsed() >= Duration::from_millis(160)),
                    "issued before landing at frame {}",
                    self.reads
                );
            }
            if self.run == 281 && self.inputs.is_empty() {
                assert!(
                    self.reads >= 11,
                    "issued before settling at frame {}",
                    self.reads
                );
            }
            if key == 90 {
                assert!(self
                    .landed
                    .is_some_and(|at| at.elapsed() >= Duration::from_millis(160)));
            }
        }
        Ok(())
    }
    pub fn prompt(&mut self) -> Result<RgbaImage> {
        assert_eq!(self.inputs.last(), Some(&90));
        self.scans += 1;
        Ok(arrows::tests::prompt(&[37, 38, 38, 40]))
    }
}

// Run the monitor across a real timeout and the release of the output gate.
// Do not deliver any keys outside the in-memory test observer.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Case {
    Retry,
    StillBlocked,
    ManualDuring,
    ManualAfter,
    ManualRecheck,
    Covered,
    Stationary,
    StationaryManual,
    StationaryBlocked,
    DropStall,
    DropEdgeStall,
}
pub(super) struct Handoff {
    gate: Arc<OutputGate>,
    case: Case,
    attempts: usize,
    active: bool,
    active_frames: usize,
    idle: usize,
}
impl Handoff {
    pub(super) fn frame(
        &mut self,
        n: u32,
        full_search: bool,
        events: &[(u16, bool)],
        cancel: &AtomicBool,
    ) -> RgbaImage {
        let active = self.gate.navigating();
        if active && !self.active {
            self.attempts += 1;
            self.idle = 0;
        }
        self.active = active;
        self.active_frames = if active { self.active_frames + 1 } else { 0 };
        let drop_stall = matches!(self.case, Case::DropStall | Case::DropEdgeStall);
        let stationary = drop_stall
            || matches!(
                self.case,
                Case::Stationary | Case::StationaryManual | Case::StationaryBlocked
            );
        if !active && self.attempts > 0 {
            self.idle += 1;
            if self.idle >= 16 || (!stationary && !events.is_empty()) {
                cancel.store(true, Ordering::Release);
            }
        }
        if n >= if drop_stall { 175 } else { 115 } {
            cancel.store(true, Ordering::Release);
        }
        if drop_stall {
            // Runs 276 and 290. The first drop works. A failed drop,
            // failed edge and three probes leave the player on the same rope.
            let (x, goal) = if self.case == Case::DropStall {
                (171, (91, 67))
            } else {
                (170, (77, 80))
            };
            let p = match events.len() {
                0 => (x, 34),
                4 => (x, 63),
                _ => (170, 64),
            };
            if self.attempts == 2 && events.len() >= 24 {
                cancel.store(true, Ordering::Release);
            }
            return compact_floors::scene_image(p, goal);
        }
        if stationary {
            if self.case == Case::StationaryManual && self.idle == 2 {
                crate::release_recovery::passed_input(90, true);
                crate::release_recovery::passed_input(90, false);
            }
            let p = if self.case == Case::Stationary && events.len() > 12 {
                (80, 54)
            } else {
                (87, 54)
            };
            return compact_ruins(p, (78, 53));
        }
        if (self.case == Case::ManualDuring && n == 6)
            || (self.case == Case::ManualAfter && self.idle == 2)
            || (self.case == Case::ManualRecheck && self.idle > 2 && full_search)
        {
            crate::release_recovery::passed_input(90, true);
            crate::release_recovery::passed_input(90, false);
        }
        let p = if !events.is_empty() {
            (80, 54)
        } else if active && n > 4 && self.case == Case::Covered {
            (84, 54)
        } else if self.active_frames >= 3 && (self.attempts == 1 || self.case == Case::StillBlocked)
        {
            (87, 14)
        } else {
            (87, 53)
        };
        compact_ruins(p, (78, 53))
    }
}

fn exercise_handoff(worker: &mut Worker) {
    for case in [
        Case::Retry,
        Case::ManualDuring,
        Case::ManualAfter,
        Case::ManualRecheck,
        Case::Covered,
        Case::StillBlocked,
        Case::Stationary,
        Case::StationaryManual,
        Case::StationaryBlocked,
        Case::DropStall,
        Case::DropEdgeStall,
    ] {
        worker.reset_round();
        worker.cancel = Default::default();
        let first_run = worker.run_id;
        worker.wide_capture = false;
        worker.options = Options {
            idle: 100,
            moving: 50,
            rope: matches!(case, Case::DropStall | Case::DropEdgeStall).then_some(82),
            collect: matches!(
                case,
                Case::ManualAfter
                    | Case::ManualDuring
                    | Case::ManualRecheck
                    | Case::StationaryManual
            )
            .then_some(90),
            ..Default::default()
        };
        let (tx, rx) = std::sync::mpsc::channel();
        worker.tasks.commands = tx;
        SIM.with_borrow_mut(|s| {
            *s = Sim {
                handoff: Some(Handoff {
                    gate: worker.gate.clone(),
                    case,
                    attempts: 0,
                    active: false,
                    active_frames: 0,
                    idle: 0,
                }),
                cancel: Some(worker.cancel.clone()),
                ..Default::default()
            }
        });
        let result = worker.monitor();
        let message = worker.state.lock().message.clone();
        assert!(
            result.is_err() && worker.cancel.load(Ordering::Acquire),
            "{case:?} {result:?} {message}"
        );
        assert!(!worker.gate.automatic_paused() && !keys::unreleased());
        SIM.with_borrow(|s| {
            let attempts = s.handoff.as_ref().unwrap().attempts;
            println!(
                "handoff {case:?} attempts={attempts} frames={} {message}",
                s.frames
            );
            let requests: Vec<_> = rx
                .try_iter()
                .map(|cmd| {
                    let crate::AppCommand::ResumeAutomatic {
                        run, generation, ..
                    } = cmd
                    else {
                        panic!("unexpected {cmd:?}")
                    };
                    assert_eq!(generation, worker.snap.generation());
                    run
                })
                .collect();
            let expected_requests = match case {
                Case::ManualDuring
                | Case::ManualAfter
                | Case::StationaryManual
                | Case::DropStall
                | Case::DropEdgeStall => 0,
                Case::Retry | Case::StillBlocked | Case::Stationary | Case::StationaryBlocked => 2,
                _ => 1,
            };
            assert_eq!(requests.len(), expected_requests, "{case:?} {requests:?}");
            assert!(requests.windows(2).all(|w| w[0] != w[1]));
            if matches!(case, Case::DropStall | Case::DropEdgeStall) {
                let downs: Vec<_> = s
                    .events
                    .iter()
                    .filter_map(|&(key, up)| (!up).then_some(key))
                    .collect();
                assert_eq!(attempts, 2, "{downs:?}");
                assert_eq!(downs, [40, 67, 40, 67, 39, 37, 37, 37, 40, 38]);
                assert!(s.held.is_empty());
                return;
            }
            if matches!(
                case,
                Case::Stationary | Case::StationaryManual | Case::StationaryBlocked
            ) {
                assert!(s.frames < 115);
                let (expected, pulses) = match case {
                    Case::Stationary => (2, 7),
                    Case::StationaryManual => (1, 6),
                    _ => (2, 12),
                };
                assert_eq!(attempts, expected);
                assert_eq!(
                    s.events,
                    [(keys::LEFT, false), (keys::LEFT, true)].repeat(pulses)
                );
                assert!(s.held.is_empty());
                if case == Case::Stationary {
                    assert!(message.contains("已到达"));
                }

                return;
            }
            assert!(s.frames < 110);
            if case == Case::ManualRecheck {
                assert_ne!(worker.run_id, first_run);
            }
            assert_eq!(
                attempts,
                if matches!(case, Case::Retry | Case::StillBlocked) {
                    2
                } else {
                    1
                }
            );
            assert!(s.held.is_empty());
            if matches!(case, Case::Retry | Case::Covered) {
                assert_eq!(s.events, [(keys::LEFT, false), (keys::LEFT, true)]);
                assert!(message.contains("已到达"));
            } else {
                assert!(s.events.is_empty());
                assert!(message.ends_with(if case == Case::StillBlocked {
                    "等待重试"
                } else {
                    "等待下一个紫点"
                }));
                assert!(message.contains(if case == Case::StillBlocked {
                    "首次移动前"
                } else if case == Case::ManualDuring {
                    "手动采集"
                } else {
                    "取消原目标重试"
                }));
            }
        });
    }
    worker.cancel = Default::default();
}

pub(super) fn exercise_logged_landings(worker: &mut Worker) {
    for (run, moves) in [
        (491, &[][..]),
        (529, &[][..]),
        (426, &[keys::LEFT; 2][..]),
        (
            64,
            &[
                keys::JUMP,
                keys::DOWN,
                keys::RIGHT,
                keys::RIGHT,
                keys::RIGHT,
            ][..],
        ),
        (65, &[keys::RIGHT; 3]),
        (177, &[97]),
        (178, &[97, keys::JUMP, keys::DOWN]),
        (281, &[keys::JUMP, keys::DOWN]),
        (66, &[keys::RIGHT]),
        (67, &[]),
        (68, &[97, keys::DOWN, keys::RIGHT, keys::RIGHT]),
        (69, &[keys::RIGHT, keys::JUMP, keys::DOWN]),
        (70, &[keys::JUMP, keys::DOWN, 37, 37, 37, 37]),
        (71, &[keys::JUMP, keys::DOWN, keys::LEFT, keys::LEFT]),
        (94, &[97]),
        (156, &[]),
        (158, &[37, 37]),
    ] {
        worker.reset_round();
        worker.options = Options {
            rope: Some(97),
            collect: Some(90),
            ..Default::default()
        };
        let (tx, rx) = std::sync::mpsc::channel();
        worker.tasks.commands = tx;
        SIM.with_borrow_mut(|s| {
            *s = Sim {
                logged: Some(Replay {
                    run,
                    reads: 0,
                    scans: 0,
                    inputs: vec![],
                    held: vec![],
                    landed: None,
                    released: None,
                }),
                ..Default::default()
            }
        });
        if run == 177 {
            let scene = worker.read(MapRead::Moving).unwrap().unwrap();
            let lift = Move {
                action: Action::Lift(97),
                to: (145, 25),
            };
            let outcome = worker
                .act(lift, &scene, 0, &mut RoundInput::default(), None)
                .unwrap();
            assert_eq!(outcome, MoveOutcome::Complete);
            let replay = SIM.with_borrow_mut(|s| s.logged.take().unwrap());
            assert_eq!(replay.inputs, moves);
            assert!(replay.landed.unwrap().elapsed() >= Duration::from_millis(160));
            assert!(replay.held.is_empty() && !keys::unreleased());
            assert_eq!(replay.scans, 0);
            continue;
        }
        let result = worker.run(false);
        let replay = SIM.with_borrow_mut(|s| s.logged.take().unwrap());
        println!(
            "replay {run} inputs={:?} scans={} result={result:?}",
            replay.inputs, replay.scans
        );
        if run == 66 {
            assert!(result.unwrap_err().is::<RouteExhausted>());
            assert_eq!(replay.inputs, moves);
            assert_eq!(replay.scans, 0);
            assert!(replay.held.is_empty() && !keys::unreleased());
            assert!(rx.try_recv().is_err());
            continue;
        }
        assert!(
            result.is_ok(),
            "run={run} {result:?} scene={:?}",
            worker.state.lock().scene
        );
        if run == 491 {
            let walk = replay
                .inputs
                .strip_prefix(&[keys::JUMP, keys::DOWN])
                .unwrap()
                .strip_suffix(&[97, 90, 37, 38, 38, 40])
                .unwrap();
            assert_eq!(walk, &[keys::RIGHT; 20]);
        } else if run == 529 {
            let moves = replay.inputs.strip_suffix(&[90, 37, 38, 38, 40]).unwrap();
            assert!(moves.starts_with(&[keys::RIGHT]));
            let mut x = 10i32;
            let mut actions = Vec::new();
            for &key in moves {
                match key {
                    keys::RIGHT => x += 4,
                    keys::LEFT => x -= 4,
                    _ => actions.push(key),
                }
            }
            assert!(x.abs_diff(68) <= 3);
            assert_eq!(actions, [97, keys::JUMP, keys::DOWN]);
        } else if run == 67 {
            assert!(replay.inputs.starts_with(&[keys::JUMP, keys::DOWN]));
            assert!(replay.inputs.ends_with(&[90, 37, 38, 38, 40]));
            assert!(replay.inputs.len() < 50);
        } else if run == 94 {
            assert!(replay.inputs.windows(6).any(|keys| {
                keys == [
                    keys::JUMP,
                    keys::DOWN,
                    keys::DOWN,
                    keys::UP,
                    keys::JUMP,
                    keys::DOWN,
                ]
            }));
            assert!(replay
                .inputs
                .windows(2)
                .any(|keys| keys == [97, keys::RIGHT]));
            assert!(replay.inputs.ends_with(&[90, 37, 38, 38, 40]));
        } else {
            assert_eq!(replay.inputs, [moves, &[90, 37, 38, 38, 40]].concat());
        }
        // The confirmation loop is time based. Depending on scheduler jitter,
        // a stable prompt can be sampled more than twice before the two-frame
        // confirmation completes. Verify the contract without coupling the
        // replay to one exact debug-test cadence.
        assert!(
            (2..=8).contains(&replay.scans),
            "unexpected prompt scan count {}",
            replay.scans
        );
        assert!(replay.held.is_empty() && !keys::unreleased());
        assert!(matches!(
            rx.try_recv(),
            Ok(crate::AppCommand::ResumeAutomatic { .. })
        ));
        assert!(rx.try_recv().is_err());
    }
}

use crate::input::tests::HiddenWindow;
#[test]
#[ignore = "uses process-wide output lease; run in isolation"]
fn blocked_drop_reviews_unregistered_strand() {
    let window = HiddenWindow::create(Default::default());
    let mut worker = replay_worker(&window);
    for run in 82..=90 {
        worker.reset_round();
        worker.cancel = Default::default();
        let (commands, rx) = std::sync::mpsc::channel();
        worker.tasks.commands = commands;
        worker.options = Options {
            rope: Some(97),
            timeout: 1300,
            idle: 100,
            ..Default::default()
        };
        SIM.with_borrow_mut(|s| {
            *s = Sim {
                logged: Some(Replay {
                    run,
                    reads: 0,
                    scans: 0,
                    inputs: vec![],
                    held: vec![],
                    landed: None,
                    released: None,
                }),
                cancel: Some(worker.cancel.clone()),
                ..Default::default()
            }
        });
        let first_run = worker.run_id;
        let result = if run == 85 {
            worker.monitor()
        } else {
            worker.run(false)
        };
        let replay = SIM.with_borrow_mut(|s| s.logged.take().unwrap());
        println!(
            "blocked drop {run} inputs={:?} result={result:?}",
            replay.inputs
        );
        assert!(!worker.gate.automatic_paused() && !keys::unreleased() && replay.held.is_empty());
        let mut expected = vec![
            keys::JUMP,
            keys::DOWN,
            keys::LEFT,
            keys::LEFT,
            keys::LEFT,
            keys::DOWN,
        ];
        match run {
            88..=90 => {
                expected = vec![keys::DOWN, keys::UP];
                if run == 90 {
                    assert!(result.is_err() && worker.cancel.load(Ordering::Acquire));
                } else {
                    expected.extend([keys::JUMP, keys::DOWN]);
                    if run == 88 {
                        expected.extend([keys::JUMP, keys::DOWN]);
                        expected.extend([keys::LEFT; 4]);
                        assert!(result.is_ok());
                        assert!(matches!(
                            rx.try_recv(),
                            Ok(crate::AppCommand::ResumeAutomatic { .. })
                        ));
                    } else {
                        assert!(result.unwrap_err().is::<RouteExhausted>());
                    }
                }
            }
            87 => {
                expected = vec![keys::DOWN, keys::UP, keys::LEFT];
                assert!(result.is_ok());
                assert!(matches!(
                    rx.try_recv(),
                    Ok(crate::AppCommand::ResumeAutomatic { .. })
                ));
            }
            82 => {
                assert!(result.is_ok() && replay.landed.is_some());
                assert!(
                    replay
                        .released
                        .unwrap()
                        .duration_since(replay.landed.unwrap())
                        >= Duration::from_millis(160)
                );
                assert!(matches!(
                    rx.try_recv(),
                    Ok(crate::AppCommand::ResumeAutomatic { .. })
                ));
            }
            83 => {
                expected.push(keys::UP);
                assert!(result.unwrap_err().is::<RouteExhausted>());
            }
            86 => {
                expected.truncate(2);
                assert!(
                    result.is_ok()
                        && replay
                            .landed
                            .is_some_and(|t| t.elapsed() >= Duration::from_millis(160))
                );
                assert!(matches!(
                    rx.try_recv(),
                    Ok(crate::AppCommand::ResumeAutomatic { .. })
                ));
            }
            85 => {
                expected.extend([keys::UP, keys::RIGHT]);
                assert!(result.is_err() && worker.cancel.load(Ordering::Acquire));
                assert_ne!(first_run, worker.run_id);
                let message = worker.state.lock().message.clone();
                assert!(message.contains("已到达"), "{message}");
                for id in [first_run, worker.run_id] {
                    assert!(
                        matches!(rx.try_recv(), Ok(crate::AppCommand::ResumeAutomatic {run, ..}) if run == id)
                    );
                }
            }
            _ => assert!(result.unwrap_err().is::<SceneLost>()),
        }
        assert_eq!(replay.inputs, expected);
        assert!(rx.try_recv().is_err());
    }
    keys::OBSERVER.with_borrow_mut(|slot| *slot = None);
}

#[test]
#[ignore = "uses process-wide output lease; run in isolation"]
fn controller_reviews_interrupted_lift_without_manual_movement() {
    let window = HiddenWindow::create(Default::default());
    let mut worker = replay_worker(&window);
    worker.options.rope = Some(97);
    let (tx, rx) = std::sync::mpsc::channel();
    worker.tasks.commands = tx;
    SIM.with_borrow_mut(|s| {
        *s = Sim {
            logged: Some(Replay {
                run: 91,
                reads: 0,
                scans: 0,
                inputs: vec![],
                held: vec![],
                landed: None,
                released: None,
            }),
            ..Default::default()
        }
    });
    let mut round = RoundInput::default();
    let result = worker.navigate(false, &mut round);
    let replay = SIM.with_borrow_mut(|s| s.logged.take().unwrap());
    keys::OBSERVER.with_borrow_mut(|slot| *slot = None);
    assert!(
        replay.inputs.starts_with(&[97, keys::DOWN]),
        "inputs={:?} result={result:?}",
        replay.inputs
    );
    assert!(
        result.is_ok(),
        "inputs={:?} result={result:?}",
        replay.inputs
    );
    assert!(round.failed_lift.is_none());
    assert!(matches!(
        rx.try_recv(),
        Ok(crate::AppCommand::ResumeAutomatic { .. })
    ));
    assert!(replay.held.is_empty() && !keys::unreleased());
}

#[test]
#[ignore = "uses process-wide output lease; run in isolation"]
fn controller_escapes_unmodeled_middle_ledge_after_vertical_stalls() {
    let window = HiddenWindow::create(Default::default());
    let mut worker = replay_worker(&window);
    for run in [92, 93, 94] {
        worker.reset_round();
        let (tx, rx) = std::sync::mpsc::channel();
        worker.tasks.commands = tx;
        worker.options = Options {
            rope: Some(97),
            timeout: 1300,
            idle: 100,
            ..Default::default()
        };
        SIM.with_borrow_mut(|s| {
            *s = Sim {
                logged: Some(Replay {
                    run,
                    reads: 0,
                    scans: 0,
                    inputs: vec![],
                    held: vec![],
                    landed: None,
                    released: None,
                }),
                cancel: (run == 94).then(|| worker.cancel.clone()),
                ..Default::default()
            }
        });
        let result = if run == 94 {
            worker.monitor()
        } else {
            worker.run(false)
        };
        let replay = SIM.with_borrow_mut(|s| s.logged.take().unwrap());
        if run == 94 {
            assert!(
                result.is_err() && worker.cancel.load(Ordering::Acquire),
                "run={run} should stop after the fallback was observed, inputs={:?} result={result:?}",
                replay.inputs
            );
        } else {
            assert!(
                result.is_ok(),
                "run={run} inputs={:?} result={result:?}",
                replay.inputs
            );
        }
        if run == 92 {
            assert!(
                replay.inputs.starts_with(&[
                    keys::JUMP,
                    keys::DOWN,
                    keys::DOWN,
                    keys::UP,
                    keys::JUMP,
                    keys::DOWN,
                ]),
                "inputs={:?}",
                replay.inputs
            );
        } else if run == 94 {
            assert!(
                replay.inputs.windows(6).any(|keys| {
                    keys == [
                        keys::JUMP,
                        keys::DOWN,
                        keys::DOWN,
                        keys::UP,
                        keys::JUMP,
                        keys::DOWN,
                    ]
                }),
                "monitor did not preserve the first two exits and send JumpDown: {:?}",
                replay.inputs
            );
            assert!(replay.inputs.len() > 6);
            let resumed = std::iter::from_fn(|| rx.try_recv().ok())
                .filter(|command| matches!(command, crate::AppCommand::ResumeAutomatic { .. }))
                .count();
            assert_eq!(
                resumed,
                1,
                "automatic input should resume once after landing, inputs={:?} landed={:?} reads={}",
                replay.inputs,
                replay.landed,
                replay.reads
            );
        } else {
            assert_eq!(replay.inputs, [keys::DOWN, keys::UP, 97]);
        }
        if run != 94 {
            assert!(matches!(
                rx.try_recv(),
                Ok(crate::AppCommand::ResumeAutomatic { .. })
            ));
            assert!(rx.try_recv().is_err());
        } else {
            assert!(rx.try_recv().is_err());
        }
        assert!(replay.held.is_empty() && !keys::unreleased());
    }
    keys::OBSERVER.with_borrow_mut(|slot| *slot = None);
}

fn replay_worker(window: &HiddenWindow) -> Worker {
    let binding = Arc::new(WindowBinding::for_hidden_window(window.0, window.0));
    keys::OBSERVER.with_borrow_mut(|slot| *slot = Some(observe));
    let (commands, _rx) = std::sync::mpsc::channel();
    Worker {
        tasks: Tasks {
            book: Default::default(),
            commands,
        },
        run_id: keys::owner(),
        frames: 0,
        options: Options::default(),
        gate: Default::default(),
        snap: binding.snapshot().unwrap(),
        binding: binding.clone(),
        cancel: Default::default(),
        epoch: 0,
        escape: None,
        state: Default::default(),
        vision: Default::default(),
        roi: None,
        wide_capture: false,
        last_preview: None,
        target: None,
    }
}

// Keep the real automatic worker separate from simulated movement. The
// player stays on the diamond until A has actually reached the hidden HWND.
pub(super) struct Cycle {
    window: HiddenWindow,
    gate: Arc<OutputGate>,
    stop: Option<std::sync::mpsc::Sender<crate::AppCommand>>,
    attempts: usize,
    active_frames: usize,
    idle: usize,
    pairs: [usize; 3],
    down: bool,
}
impl Cycle {
    fn drain(&mut self) {
        use windows::Win32::UI::WindowsAndMessaging::WM_KEYDOWN;
        while let Some(msg) = self.window.key_message() {
            assert_eq!(msg.wParam.0, 65);
            assert_ne!(self.down, msg.message == WM_KEYDOWN);
            self.down = !self.down;
            if !self.down {
                self.pairs[self.attempts - 1] += 1;
            }
        }
    }
    pub(super) fn frame(&mut self, events: &[(u16, bool)], cancel: &AtomicBool) -> RgbaImage {
        self.drain();
        let p = if self.gate.navigating() {
            if self.active_frames == 0 {
                self.attempts += 1;
                assert!(self.attempts <= 3);
                self.idle = 0;
            }
            self.active_frames += 1;
            if self.attempts <= 2 && self.active_frames >= 3 {
                (87, 14)
            } else if !events.is_empty() {
                (80, 54)
            } else {
                (87, 53)
            }
        } else {
            self.active_frames = 0;
            self.idle += 1;
            match self.attempts {
                1 if self.pairs[0] == 0 => (78, 53),
                1 if self.stop.is_some() => {
                    self.stop
                        .take()
                        .unwrap()
                        .send(crate::AppCommand::StopAutomatic)
                        .unwrap();
                    (87, 53)
                }
                1 if self.idle > 18 => {
                    cancel.store(true, Ordering::Release);
                    (87, 53)
                }
                2 if self.pairs[1] > 0 => (87 + (self.idle % 3) as i32, 53),
                3 => {
                    if self.pairs[2] > 0 {
                        cancel.store(true, Ordering::Release);
                    }
                    (80, 54)
                }
                _ => (87, 53),
            }
        };
        compact_ruins(p, (78, 53))
    }
}

#[test]
#[ignore = "isolated real command router and hidden automatic input window"]
fn recovery_rearms_after_occlusion_and_repeated_stalls_unless_stopped() {
    let covered = Vision::default()
        .read(&compact_ruins((78, 53), (78, 53)))
        .unwrap();
    assert!(covered.player.is_some() && covered.goal.is_none());
    for manual in [false, true] {
        let window = HiddenWindow::create(Default::default());
        let mut worker = replay_worker(&window);
        worker.options = Options {
            idle: 125,
            moving: 70,
            ..Default::default()
        };
        let (tx, rx) = std::sync::mpsc::channel();
        worker.tasks.commands = tx.clone();
        let mut config = crate::config::Config::default();
        config.keys[0] = crate::config::KeyConfig {
            enabled: true,
            key_name: "A".into(),
            vk_code: 65,
            base_delay: 100,
            ..Default::default()
        };
        let running = Arc::new(AtomicBool::new(false));
        let mut engine = crate::engine::AutomationEngine::spawn(
            rx,
            tx.clone(),
            worker.tasks.book.clone(),
            Arc::new(parking_lot::RwLock::new(config)),
            running.clone(),
            Arc::new(parking_lot::RwLock::new(vec![
                false;
                crate::config::KEY_SLOT_COUNT
            ])),
            worker.binding.clone(),
            Default::default(),
            Default::default(),
            Default::default(),
            worker.gate.clone(),
        )
        .unwrap();
        SIM.with_borrow_mut(|s| {
            *s = Sim {
                cancel: Some(worker.cancel.clone()),
                cycle: Some(Cycle {
                    window,
                    gate: worker.gate.clone(),
                    stop: manual.then_some(tx),
                    attempts: 0,
                    active_frames: 0,
                    idle: 0,
                    pairs: [0; 3],
                    down: false,
                }),
                ..Default::default()
            }
        });
        let result = worker.monitor();
        let message = worker.state.lock().message.clone();
        assert!(
            worker.cancel.load(Ordering::Acquire),
            "{message} {result:?}"
        );
        assert_eq!(running.load(Ordering::Acquire), !manual);
        engine.join();
        assert!(!worker.gate.automatic_paused() && !keys::unreleased());
        SIM.with_borrow_mut(|s| {
            let mut cycle = s.cycle.take().unwrap();
            cycle.drain();
            println!(
                "manual={manual} attempts={} pairs={:?} {message}",
                cycle.attempts, cycle.pairs
            );
            assert!(!cycle.down && s.held.is_empty());
            if manual {
                assert_eq!(cycle.attempts, 1);
                assert!(s.events.is_empty() && message.contains("取消原目标重试"));
            } else {
                assert_eq!(cycle.attempts, 3);
                assert!(cycle.pairs.iter().all(|n| *n > 0));
                assert_eq!(s.events, [(keys::LEFT, false), (keys::LEFT, true)]);
                assert!(message.contains("已到达"));
            }
        });
    }
    keys::OBSERVER.with_borrow_mut(|slot| *slot = None);
}

#[test]
#[ignore = "uses the same process-wide output lease as monitor tests; run in isolation"]
fn controller_retries_stalls_and_resumes_rope_without_jumping() {
    let window = crate::input::tests::HiddenWindow::create(Default::default());
    let mut worker = replay_worker(&window);
    for run in 72..=80 {
        worker.reset_round();
        let (commands, rx) = std::sync::mpsc::channel();
        worker.tasks.commands = commands;
        worker.options = Options {
            timeout: 1300,
            moving: if run == 77 { 50 } else { 35 },
            jump: matches!(run, 73 | 76 | 78..=80).then_some(keys::JUMP),
            collect: (run == 79).then_some(90),
            ..Default::default()
        };
        SIM.with_borrow_mut(|s| {
            *s = Sim {
                logged: Some(Replay {
                    run,
                    reads: 0,
                    scans: 0,
                    inputs: vec![],
                    held: vec![],
                    landed: None,
                    released: None,
                }),
                ..Default::default()
            }
        });
        let result = worker.run(false);
        let replay = SIM.with_borrow_mut(|s| s.logged.take().unwrap());
        println!(
            "recovery {run} inputs={:?} result={result:?}",
            replay.inputs
        );
        assert!(!worker.gate.automatic_paused() && !keys::unreleased() && replay.held.is_empty());
        if run == 79 {
            assert!(result.unwrap_err().is::<collection::CollectionStopped>());
            assert_eq!(replay.inputs, [keys::JUMP, keys::UP]);
            assert!(replay.reads <= 1 && replay.scans == 0);
            assert!(worker.state.lock().failures.is_empty());
        } else if run == 74 || run == 75 {
            let err = result.unwrap_err();
            assert!(if run == 74 {
                err.is::<RouteExhausted>()
            } else {
                err.is::<SceneLost>()
            });
            assert_eq!(
                replay.inputs,
                if run == 74 {
                    vec![keys::UP, keys::DOWN]
                } else {
                    vec![keys::UP]
                }
            );
        } else {
            assert!(result.is_ok());
            if run == 77 {
                assert_eq!(replay.inputs, [keys::RIGHT, keys::RIGHT]);
            } else if run == 78 {
                assert!(replay.landed.is_some());
                assert_eq!(replay.inputs, [keys::JUMP, keys::UP, keys::LEFT]);
            } else if run == 80 {
                assert_eq!(
                    replay.inputs,
                    [keys::JUMP, keys::UP, keys::UP, keys::LEFT, keys::LEFT]
                );
            } else if run == 72 {
                assert_eq!(replay.inputs, [keys::UP, keys::LEFT]);
            } else {
                assert_eq!(replay.inputs, [keys::JUMP, keys::UP, keys::UP, keys::LEFT]);
            }
            assert!(matches!(
                rx.try_recv(),
                Ok(crate::AppCommand::ResumeAutomatic { .. })
            ));
        }
        assert!(rx.try_recv().is_err());
    }
    worker.reset_round();
    let (tx, rx) = std::sync::mpsc::channel();
    worker.tasks.commands = tx;
    let first = worker.run_id;
    worker.options = Options {
        moving: 50,
        idle: 120,
        timeout: 1300,
        ..Default::default()
    };
    SIM.with_borrow_mut(|s| {
        *s = Sim {
            logged: Some(Replay {
                run: 81,
                reads: 0,
                scans: 0,
                inputs: vec![],
                held: vec![],
                landed: None,
                released: None,
            }),
            cancel: Some(worker.cancel.clone()),
            ..Default::default()
        }
    });
    let result = worker.monitor();
    let replay = SIM.with_borrow_mut(|s| s.logged.take().unwrap());
    println!(
        "covered strand reentry inputs={:?} {result:?}",
        replay.inputs
    );
    assert!(worker.cancel.load(Ordering::Acquire));
    // The safe horizontal exit can now complete in the same retry round,
    // before the monitor needs to hand off to a new run id.
    assert!(worker.run_id >= first);
    assert_eq!(
        replay.inputs,
        [
            keys::JUMP,
            keys::UP,
            keys::UP,
            keys::DOWN,
            keys::LEFT,
            keys::LEFT
        ]
    );
    assert!(replay.held.is_empty() && !worker.gate.automatic_paused() && !keys::unreleased());
    assert!(
        matches!(rx.try_recv(), Ok(crate::AppCommand::ResumeAutomatic{run,..}) if run == worker.run_id)
    );
    assert!(rx.try_recv().is_err());
    exercise_handoff(&mut worker);
    keys::OBSERVER.with_borrow_mut(|slot| *slot = None);
}

// Reproduce the logged failed drop at (166, 57), attachment at (164, 58)
// and a descent driven solely by a held Down key. Also fail the descent
// itself and lose the map while holding Down to verify bounded releases.
pub(super) fn exercise_caught_rope(worker: &mut Worker) {
    for run in 56..=63 {
        worker.reset_round();
        worker.options = Options {
            timeout: 1300,
            ..Default::default()
        };
        SIM.with_borrow_mut(|s| {
            *s = Sim {
                logged: Some(Replay {
                    run,
                    reads: 0,
                    scans: 0,
                    inputs: vec![],
                    held: vec![],
                    landed: None,
                    released: None,
                }),
                ..Default::default()
            }
        });
        if run == 60 {
            // Start already hanging between two floors. There has been no
            // JumpDown to trigger an in-flight correction.
            let (tx, rx) = std::sync::mpsc::channel();
            worker.tasks.commands = tx;
            let result = worker.run(false);
            let replay = SIM.with_borrow_mut(|s| s.logged.take().unwrap());
            assert!(
                result.is_ok(),
                "run={run} {result:?} {:?} {:?}",
                replay.inputs,
                worker.state.lock().scene
            );
            assert_eq!(replay.inputs, [keys::DOWN, keys::RIGHT]);
            assert!(replay.held.is_empty() && !keys::unreleased());
            assert!(matches!(
                rx.try_recv(),
                Ok(crate::AppCommand::ResumeAutomatic { .. })
            ));
            continue;
        }
        let mut scene = worker.read(MapRead::Moving).unwrap().unwrap();
        let (p, q) = scene.pair().unwrap();
        assert!(near(p, (166, 57)) && near(q, (180, 74)));
        // The yellow dot may initially obscure the rope. Recovery must
        // use its fresh observation after the failed drop.
        scene.terrain.ropes.clear();
        let drop = Move {
            action: Action::JumpDown,
            to: (166, 74),
        };
        let descent = Move {
            action: Action::Descend,
            ..drop
        };
        if run == 63 {
            worker.state.lock().failures = vec![descent, descent];
        }
        let result = worker.act(drop, &scene, 0, &mut RoundInput::default(), None);
        match run {
            56 | 59 | 61 => assert!(
                matches!(result, Ok(MoveOutcome::Complete)),
                "run={run} {result:?}"
            ),
            57 | 63 => {
                let MoveOutcome::Missed(actual) = result.unwrap() else {
                    panic!("expected failed passage")
                };
                assert_eq!(
                    actual.action,
                    if run == 57 {
                        Action::Descend
                    } else {
                        Action::JumpDown
                    }
                );
                let mut failures = vec![
                    Move {
                        action: Action::Walk(keys::LEFT),
                        to: (164, 58),
                    },
                    Move {
                        action: Action::Walk(keys::RIGHT),
                        to: (164, 58),
                    },
                ];
                worker
                    .reject_transition(&mut failures, drop, actual, &mut Corridor::default())
                    .unwrap();
                assert_eq!(drop.attempts(&failures), 1);
                assert_eq!(descent.attempts(&failures), usize::from(run == 57));
                if run == 57 {
                    let mut map = logged_workshop();
                    map.player = Some((164, 58));
                    map.goal = Some((180, 74));
                    assert_eq!(
                        map.plan_with_jump(&failures, true, Some(97)).unwrap()[0].action,
                        Action::Lift(97)
                    );
                }
            }
            58 => assert!(result.unwrap_err().is::<SceneLost>()),
            62 => assert!(matches!(
                result,
                Ok(MoveOutcome::Unconfirmed(Move {
                    action: Action::Descend,
                    ..
                }))
            )),
            _ => unreachable!(),
        }
        SIM.with_borrow(|s| {
            let replay = s.logged.as_ref().unwrap();
            if matches!(run, 61 | 63) {
                assert_eq!(replay.inputs, [keys::JUMP, keys::DOWN]);
            } else {
                assert_eq!(
                    replay.inputs,
                    [keys::JUMP, keys::DOWN, keys::DOWN],
                    "run={run}"
                );
            }
            assert!(replay.held.is_empty());
        });
        assert!(!keys::unreleased());
    }
}

fn logged_workshop() -> Scene {
    let mut s = sample();
    s.frame = [11, 102, 277, 117];
    s.player = Some((53, 94));
    s.goal = Some((55, 71));
    s.terrain = plan::Terrain {
        marker_overlap: 0,
        dark: true,
        anchored: true,
        shelves: [
            (105, 134, 27),
            (51, 99, 37),
            (146, 173, 40),
            (36, 96, 54),
            (124, 173, 56),
            (184, 248, 53),
            (36, 95, 72),
            (106, 184, 74),
            (201, 247, 74),
            (4, 271, 95),
        ]
        .into_iter()
        .map(|(l, r, y)| Shelf { l, r, y })
        .collect(),
        ropes: [
            (61, 1, 3, 80),
            (83, 3, 6, 63),
            (52, 6, 9, 71),
            (124, 7, 9, 55),
            (166, 4, 7, 74),
            (192, 5, 9, 65),
            (228, 8, 9, 45),
        ]
        .into_iter()
        .map(|(x, upper, lower, score)| Rope {
            x,
            upper,
            lower,
            score,
        })
        .collect(),
    };
    s
}

// Draw both markers, including the opaque player rim. Let the real
// component filter decide when too little of the diamond remains.
fn compact_ruins((x, y): Point, (gx, gy): Point) -> RgbaImage {
    let mut im = frame(185, 70);
    for (l, r, base) in [
        (27, 72, 26),
        (79, 105, 28),
        (117, 153, 31),
        (29, 74, 37),
        (82, 108, 38),
        (117, 151, 42),
        (19, 73, 48),
        (80, 116, 48),
        (125, 171, 50),
        (3, 181, 60),
    ] {
        for u in l..=r {
            im[(u, base)] = Rgba([86, 71, 124, 255]);
        }
    }
    for cx in [11, 174] {
        for u in cx - 3..=cx + 3 {
            for v in 49..=55 {
                im[(u, v)] = Rgba([86, 190, 24, 255]);
            }
        }
    }
    compact_markers(&mut im, (x, y), (gx, gy));
    im
}

pub(super) fn compact_markers(im: &mut RgbaImage, (x, y): Point, (gx, gy): Point) {
    let rim = Rgba([176, 170, 177, 255]);
    for i in -5i32..=5 {
        for j in -5i32..=5 {
            let d = i.abs() + j.abs();
            if d <= 5 {
                im[((gx + i) as u32, (gy + j) as u32)] = if d <= 3 {
                    Rgba([227, 103, 255, 255])
                } else {
                    rim
                };
            }
        }
    }
    for i in -5i32..=5 {
        for j in -5i32..=5 {
            let d = i * i + j * j;
            if d <= 30 {
                im[((x + i) as u32, (y + j) as u32)] = if d <= 10 {
                    Rgba([255, 240, 1, 255])
                } else {
                    rim
                };
            }
        }
    }
}

fn short_strand(p: Point, visible: bool) -> RgbaImage {
    let mut im = compact_ruins(p, (22, 42));
    if visible {
        for y in 49..=53 {
            im[(32, y)] = Rgba([42, 119, 181, 255]);
        }
    }
    im
}

#[test]
fn fresh_search_can_only_keep_the_obscured_active_strand() {
    let clear = short_strand((32, 54), true);
    let covered = short_strand((32, 48), false);
    let moved = short_strand((52, 54), false);
    let has_strand = |s: &Scene| s.terrain.ropes.iter().any(|r| r.x == 32);
    assert!(!has_strand(&Vision::default().read(&covered).unwrap()));
    for case in 0..8 {
        let mut vision = Vision::default();
        assert!(has_strand(&vision.read(&clear).unwrap()));
        let mut last = vision.read(&covered).unwrap();
        assert!(has_strand(&last));
        let mut step = Move {
            action: Action::Climb,
            to: (32, 42),
        };
        match case {
            0 => (),
            1 => step.action = Action::Descend,
            2 => step.to.0 += 5,
            3 => step.action = Action::JumpDown,
            4 => last.tracked = true,
            5 => last.ambiguous = true,
            6 => last.terrain.anchored = false,
            _ => last.goal = None,
        }
        vision.review_transition(step, &last);
        assert_eq!(
            has_strand(&vision.read(&covered).unwrap()),
            case == 0,
            "case={case}"
        );
        assert!(!has_strand(&vision.read(&moved).unwrap()));
        assert!(!has_strand(&vision.read(&covered).unwrap()));
    }
}

fn compact_approach(player: Point) -> Scene {
    let scene = Vision::default()
        .read(&compact_ruins(player, (136, 53)))
        .unwrap();
    assert!(scene.terrain.anchored && !scene.ambiguous, "{scene:?}");
    assert_eq!(scene.player, Some(player));
    scene
}

#[test]
fn compact_last_steps_keep_the_walk_until_the_actual_arrival() {
    // A slow step first loses the diamond at x=143. The successful run
    // skipped that pixel and first needed tracking at x=142.
    for (from, first_hidden) in [((145, 54), 142), ((144, 44), 143), ((145, 54), 143)] {
        let s = compact_approach(from);
        let goal = s.goal.unwrap();
        let mut track = tracking::Target::begin(&s, goal, from).unwrap();
        let start = Instant::now();
        for (ms, x) in [
            (0, 144),
            (650, 144),
            (850, first_hidden),
            (1060, 142),
            (1480, 140),
            (1720, 139),
            (1780, 139),
        ] {
            let mut frame = compact_approach((x, 54));
            assert_eq!(frame.goal, (x >= 144).then_some(goal), "raw x={x}");
            track.observe(&mut frame, start + Duration::from_millis(ms));
            assert_eq!(frame.goal, Some(goal), "from={from:?} x={x} ms={ms}");
            assert_eq!(frame.tracked, x < 144);
            let route = frame.route().unwrap();
            if x > 139 {
                assert_eq!(
                    route,
                    [Move {
                        action: Action::Walk(keys::LEFT),
                        to: (136, 54)
                    }]
                );
            } else {
                assert!(route.is_empty());
            }
        }
    }
}

#[test]
fn compact_drop_tracks_the_last_visible_frame_through_landing() {
    let start = Instant::now();
    let q = (89, 32);
    let from = (98, 23);
    let mut vision = Vision::default();
    let initial = vision.read(&compact_ruins(from, q)).unwrap();
    assert_eq!(initial.pair(), Some((from, q)));
    assert_eq!(initial.plan(&[]).unwrap()[0].action, Action::JumpDown);
    let mut track = tracking::Target::begin(&initial, q, from).unwrap();
    // The last visible and first occluded frames were 47 ms apart.
    for (ms, p) in [
        (0, (96, 30)),
        (47, (96, 33)),
        (245, (96, 33)),
        (540, (94, 33)),
        (790, (92, 33)),
    ] {
        let mut s = vision.read(&compact_ruins(p, q)).unwrap();
        assert_eq!(s.player, Some(p));
        assert_eq!(s.goal, (ms == 0).then_some(q), "raw {p:?}");
        track.observe(&mut s, start + Duration::from_millis(ms));
        assert_eq!(s.goal, Some(q), "lost at {p:?} after {ms} ms");
        assert_eq!(s.tracked, ms != 0);
        assert_eq!(s.plan(&[]).unwrap().is_empty(), p.0 == 92);
    }
}

#[test]
fn visible_approach_can_bridge_a_brief_pause_but_not_retreat_or_stale_motion() {
    let start = Instant::now();
    let goal = (89, 32);
    let from = (98, 23);
    for (at, ms, allowed) in [
        ((96, 31), 50, true), // same distance on opposite sides of the goal height
        ((96, 33), 50, true), // one stationary frame
        ((96, 33), 551, false),
        ((96, 34), 50, false), // farther away, even though both round to 7
        ((82, 33), 50, false), // implausible leap across the target
    ] {
        let mut frame = Vision::default().read(&compact_ruins(from, goal)).unwrap();
        let mut track = tracking::Target::begin(&frame, goal, from).unwrap();
        frame.player = Some((96, 33));
        track.observe(&mut frame, start);
        assert!(!frame.tracked);
        frame.player = Some(at);
        frame.goal = None;
        track.observe(&mut frame, start + Duration::from_millis(ms));
        assert_eq!(frame.tracked, allowed, "{at:?} after {ms} ms");
    }
}

#[test]
fn compact_drop_rejects_a_changed_scene_and_never_extends_a_stalled_landing() {
    let start = Instant::now();
    let goal = (89, 32);
    let from = (98, 23);
    let mut vision = Vision::default();
    let visible = vision.read(&compact_ruins((96, 30), goal)).unwrap();
    let hidden = vision.read(&compact_ruins((96, 33), goal)).unwrap();
    let approach = || {
        let mut track = tracking::Target::begin(&visible, goal, from).unwrap();
        track.observe(&mut visible.clone(), start);
        track
    };
    let lost = start + Duration::from_millis(47);
    for change in 0..5 {
        let mut at = hidden.clone();
        match change {
            0 => at.frame[0] += 1,
            1 => at.terrain.anchored = false,
            2 => at.ambiguous = true,
            3 => at.player = None,
            _ => at.goal = Some((128, 44)),
        }
        let observed = at.goal;
        approach().observe(&mut at, lost);
        assert!(!at.tracked && at.goal == observed);
    }
    let mut track = approach();
    for age in [0, 1450, 1451] {
        let mut at = hidden.clone();
        track.observe(&mut at, lost + Duration::from_millis(age));
        assert_eq!(at.tracked, age <= 1450);
    }
}

#[test]
fn compact_overlap_needs_recent_approach_on_the_same_ledge() {
    let start = Instant::now();
    let goal = (136, 53);
    for (from, at, allowed) in [
        ((145, 54), (144, 54), true),
        ((127, 54), (128, 54), true),
        ((146, 54), (145, 54), false), // too far
        ((143, 54), (143, 54), false), // no approach
        ((142, 54), (143, 54), false), // moving away
        ((136, 43), (136, 46), false), // another level
        ((152, 54), (143, 54), false), // implausible displacement
    ] {
        let mut frame = compact_approach((145, 54));
        frame.player = Some(from);
        let mut track = tracking::Target::begin(&frame, goal, from).unwrap();
        frame.player = Some(at);
        frame.goal = None;
        track.observe(&mut frame, start);
        assert_eq!(frame.tracked, allowed, "{from:?} -> {at:?}");
        assert_eq!(frame.goal, allowed.then_some(goal));
        if allowed {
            assert!(!frame.route().unwrap().is_empty());
            frame.goal = None;
            frame.tracked = false;
            track.observe(&mut frame, start + Duration::from_millis(1451));
            assert!(frame.goal.is_none());
        }
    }
}

#[test]
fn lift_occlusion_waits_for_actual_landing_and_rejects_changed_frames() {
    for (x, approach, peak) in [(181, 75, 70), (178, 76, 67)] {
        let mut s = logged_workshop();
        s.frame = [11, 103, 277, 117];
        s.player = Some((x, 94));
        let q = (180, 74);
        s.goal = Some(q);
        let mut track = tracking::Target::begin(&s, q, s.player.unwrap()).unwrap();
        let start = Instant::now();
        s.player = Some((x, approach));
        s.goal = None;
        track.observe(&mut s, start);
        assert_eq!(s.goal, Some(q));
        let at = start + Duration::from_millis(181);
        s.goal = None;
        s.tracked = false;
        s.player = Some((x, peak));
        track.observe(&mut s, at);
        assert!(s.pair().is_none());
        assert!(track.settling(&s, (x, 74), at));
        assert!(!track.settling(&s, (x, 74), start + Duration::from_millis(950)));
        for change in 0..6 {
            let mut bad = s.clone();
            match change {
                0 => bad.frame[0] += 1,
                1 => bad.player = None,
                2 => bad.ambiguous = true,
                3 => bad.player = Some((191, peak)),
                4 => bad.terrain.anchored = false,
                _ => bad.goal = Some((120, 74)),
            }
            assert!(!track.settling(&bad, (x, 74), at));
        }
        s.player = Some((x, 75));
        track.observe(&mut s, at + Duration::from_millis(200));
        assert!(s.tracked && s.plan(&[]).unwrap().is_empty());
    }
}

#[test]
fn airborne_confirmation_can_follow_a_direct_fall_onto_the_goal() {
    let mut s = logged_workshop();
    s.goal = Some((180, 74));
    s.player = Some((178, 57));
    assert_eq!(
        s.preview_with_jump(&[], true, Some(97)),
        Some((Some((178, 74)), vec![]))
    );
    let start = Instant::now();
    let mut track = tracking::Target::begin(&s, (180, 74), (178, 57)).unwrap();
    s.player = Some((178, 64));
    s.goal = Some((180, 75));
    track.observe(&mut s, start);
    s.player = Some((178, 75));
    s.goal = None;
    track.observe(&mut s, start + Duration::from_millis(208));
    assert!(s.tracked && s.plan(&[]).unwrap().is_empty());
}

#[test]
fn a_short_edge_tap_may_finish_only_the_observed_safe_crossing() {
    let mut s = logged_workshop();
    s.goal = Some((180, 74));
    s.player = Some((188, 52));
    let step = s.plan_with_jump(&[], true, Some(97)).unwrap()[0];
    assert_eq!(
        step,
        Move {
            action: Action::Edge(keys::LEFT),
            to: (181, 74)
        }
    );
    let mut correction = |at| {
        s.player = Some(at);
        motion::edge_correction(&s, step, (188, 52), at, 141)
    };
    assert_eq!(correction((184, 52)), Some(105));
    for at in [(188, 52), (184, 55), (181, 74), (190, 52), (187, 52)] {
        assert_eq!(correction(at), None);
    }
    s.player = Some((184, 52));
    s.terrain.shelves[7].r = 181;
    assert_eq!(
        motion::edge_correction(&s, step, (188, 52), (184, 52), 141),
        None
    );
}

// Run 56: the left approach to 48 stalled at 49. Replanning from
// 53 must not open the same blocked segment on the way to the lift.
#[test]
fn logged_workshop_retries_direct_rope_then_commits_to_reachable_lift() {
    let mut s = logged_workshop();
    let options = Options {
        rope: Some(97),
        ..Default::default()
    };
    let grab = Move {
        action: Action::Climb,
        to: (52, 72),
    };
    let blocked = Move {
        action: Action::Walk(keys::LEFT),
        to: (49, 94),
    };
    for score in [71, 55] {
        s.terrain.ropes[2].score = score;
        let plan = s.plan_with_jump(&[grab], true, options.rope).unwrap();
        assert_eq!(
            plan[0],
            Move {
                action: Action::Walk(keys::LEFT),
                to: (52, 95)
            }
        );
        assert_eq!(plan[1], grab);
        let stuck = Move {
            to: (53, 94),
            ..plan[0]
        };
        assert_eq!(
            s.plan_with_jump(&[grab, stuck], true, options.rope)
                .unwrap()[0],
            grab
        );
    }
    let mut corridor = Corridor::default();
    for x in [49, 50, 52, 53, 54, 55] {
        s.player = Some((x, 94));
        let path = corridor.route(&s, &[grab, grab, blocked], options).unwrap();
        let expected = if x < 54 {
            Action::Walk(keys::RIGHT)
        } else {
            Action::Lift(97)
        };
        assert_eq!(path[0].action, expected, "x={x} {path:?}");
        assert_eq!(path[0].to.0, if x < 54 { 55 } else { x });
    }
    s.player = Some((55, 37));
    assert_eq!(
        s.plan_with_jump(&[grab, grab, blocked], true, options.rope)
            .unwrap()[0]
            .action,
        Action::JumpDown
    );
}

#[test]
fn local_turns_survive_multiple_pulses_and_different_entrances() {
    let mut m = Motion::default();
    let start = Instant::now();
    for (i, (from, to, dest)) in [
        (49, 50, 55),
        (50, 52, 55),
        (52, 53, 55),
        (53, 52, 48),
        (52, 55, 55),
        (55, 53, 48),
    ]
    .into_iter()
    .enumerate()
    {
        let action = Action::Walk(if dest == 48 { keys::LEFT } else { keys::RIGHT });
        m.released(
            Move {
                action,
                to: (dest, 95),
            },
            (from, 94),
            95,
            start,
            None,
        );
        assert_eq!(m.observe((to, 94), true, start), Feedback::Wait);
        assert_eq!(
            m.observe((to, 94), true, start + Duration::from_millis(170)),
            if i == 5 {
                Feedback::Oscillating
            } else {
                Feedback::Ready
            }
        );
    }
}

fn layers() -> Scene {
    let mut s = sample();
    s.terrain.dark = true;
    s.terrain.shelves = (0..4)
        .map(|i| Shelf {
            l: 16,
            r: 180,
            y: 30 + 17 * i,
        })
        .collect();
    s.terrain.ropes = (0..3)
        .map(|i| Rope {
            x: 48,
            upper: i,
            lower: i + 1,
            score: 90,
        })
        .collect();
    s.player = Some((48, 30));
    s.goal = Some((48, 81));
    s
}

#[test]
fn a_stable_suspended_marker_needs_two_clear_floors_for_vertical_recovery() {
    let scene = Vision::default()
        .read(&compact_floors::scene_image((170, 72), (77, 80)))
        .unwrap();
    assert!(scene.terrain.ropes.is_empty() && scene.plan(&[]).is_none());
    let now = Instant::now();
    let mut rest = None;
    let observe = |rest: &mut Option<Rest>, s: &Scene, ms| {
        Rest::observe(rest, s, now + Duration::from_millis(ms))
    };
    assert!(observe(&mut rest, &scene, 0).is_none());
    assert!(observe(&mut rest, &scene, 375).is_none());
    let contact = observe(&mut rest, &scene, 600).expect("stable unsupported point");
    let mut recovery = support::Recovery::default();
    for expected in [Action::Descend, Action::Ascend] {
        let step = recovery
            .take(contact, &scene, Options::default(), &[])
            .unwrap();
        assert_eq!(step.action, expected);
        recovery.sent(contact, step);
    }
    assert!(recovery
        .take(contact, &scene, Options::default(), &[])
        .is_err());
    for point in [(170, 20), (170, 90), (173, 72), (170, 64), (170, 81)] {
        let mut changed = scene.clone();
        changed.player = Some(point);
        assert!(Contact::detect(&changed, point, changed.goal.unwrap()).is_none());
    }
}

#[test]
fn interrupted_lift_at_the_logged_shelf_edge_keeps_keys_off_and_descends_first() {
    let scene = Scene {
        frame: [8, 68, 189, 95],
        player: Some((79, 47)),
        goal: Some((91, 67)),
        terrain: plan::Terrain {
            dark: true,
            anchored: true,
            shelves: [
                Shelf {
                    l: 165,
                    r: 181,
                    y: 33,
                },
                Shelf {
                    l: 88,
                    r: 125,
                    y: 45,
                },
                Shelf {
                    l: 137,
                    r: 161,
                    y: 46,
                },
                Shelf {
                    l: 51,
                    r: 74,
                    y: 47,
                },
                Shelf {
                    l: 17,
                    r: 44,
                    y: 52,
                },
                Shelf {
                    l: 76,
                    r: 97,
                    y: 57,
                },
                Shelf {
                    l: 110,
                    r: 156,
                    y: 57,
                },
                Shelf {
                    l: 158,
                    r: 174,
                    y: 63,
                },
                Shelf {
                    l: 89,
                    r: 150,
                    y: 68,
                },
                Shelf {
                    l: 20,
                    r: 82,
                    y: 69,
                },
                Shelf {
                    l: 3,
                    r: 185,
                    y: 81,
                },
            ]
            .into(),
            ropes: vec![],
            marker_overlap: 8,
        },
        ..Default::default()
    };
    let lift = Move {
        action: Action::Lift(97),
        to: (79, 57),
    };
    let mut failed = support::FailedLift::from_scene(&scene, (79, 69), lift);
    assert_eq!(
        failed.upper,
        Some(Shelf {
            l: 76,
            r: 97,
            y: 57
        })
    );
    assert_eq!(
        failed.lower,
        Some(Shelf {
            l: 20,
            r: 82,
            y: 69
        })
    );
    let start = Instant::now();
    let mut observation = support::Observation::released(start);
    for ms in [0, 300] {
        assert!(matches!(
            observation
                .observe_failed_lift(&scene, (79, 47), start + Duration::from_millis(ms),)
                .unwrap(),
            Footing::Waiting { .. }
        ));
    }
    let contact = observation
        .observe_failed_lift(&scene, (79, 47), start + Duration::from_millis(600))
        .unwrap();
    let Footing::Contact(ledge_contact @ Contact::Ledge { .. }) = contact else {
        panic!("expected stable ledge contact, got {contact:?}");
    };

    let mut recovery = support::Recovery::default();
    let down = recovery
        .failed_lift(&failed, ledge_contact, &scene, Options::default(), &[])
        .unwrap();
    assert_eq!(down.action, Action::Descend);
    assert_eq!(down.to, (79, 69));
    assert_eq!(failed.phase, support::FailedLiftPhase::Descend);
    recovery.failed_lift_sent(&mut failed, down);
    assert_eq!(failed.phase, support::FailedLiftPhase::Ascend);
    let up = recovery
        .failed_lift(&failed, ledge_contact, &scene, Options::default(), &[down])
        .unwrap();
    assert_eq!(up.action, Action::Ascend);
    assert_eq!(up.to, (79, 57));
    recovery.failed_lift_sent(&mut failed, up);
    assert_eq!(failed.phase, support::FailedLiftPhase::Exhausted);
    let proposal = recovery
        .failed_lift(
            &failed,
            ledge_contact,
            &scene,
            Options::default(),
            &[down, up],
        )
        .unwrap();
    assert_eq!(proposal.action, Action::Walk(keys::LEFT));
    assert_eq!(proposal.to, (71, 47));
    recovery.sent(ledge_contact, proposal);
    assert!(recovery
        .failed_lift(
            &failed,
            ledge_contact,
            &scene,
            Options::default(),
            &[down, up],
        )
        .is_err());

    let contact = Contact::detect_with_edge(&scene, (79, 47), scene.goal.unwrap(), 1).unwrap();
    assert!(matches!(contact, Contact::Ledge { .. }));
    let mut fallback_recovery = support::Recovery::default();
    let fallback = fallback_recovery
        .take(contact, &scene, Options::default(), &[down, up])
        .unwrap();
    assert_eq!(fallback.action, Action::Walk(keys::LEFT));
    assert_eq!(fallback.to.1, 47);
    fallback_recovery.sent(contact, fallback);
    assert!(fallback_recovery
        .take(contact, &scene, Options::default(), &[down, up])
        .is_err());
}

#[test]
fn split_floor_drop_requires_a_stable_clear_column_and_a_lower_goal() {
    let base = Vision::default()
        .read(&compact_floors::scene_image((103, 57), (87, 80)))
        .unwrap();
    for case in [
        "clear",
        "jump_off",
        "upper_goal",
        "wide_gap",
        "conflict",
        "rope",
        "no_lower",
        "tracked",
        "moving",
    ] {
        let mut s = base.clone();
        let mut options = Options::default();
        match case {
            "jump_off" => options.jump = None,
            "upper_goal" => s.goal = Some((120, 45)),
            "wide_gap" => s.terrain.shelves.iter_mut().find(|r| r.r == 97).unwrap().r -= 5,
            "conflict" | "rope" => s.terrain.ropes.push(Rope {
                x: 103,
                upper: 1,
                lower: 8,
                score: if case == "rope" { 90 } else { 20 },
            }),
            "no_lower" => s.terrain.shelves.retain(|row| row.y < 68),
            "tracked" => s.tracked = true,
            _ => {}
        }
        let mut rest = None;
        let now = Instant::now();
        for ms in [0, 300] {
            assert!(Rest::observe(&mut rest, &s, now + Duration::from_millis(ms)).is_none());
        }
        if case == "moving" {
            s.player = Some((103, 59));
        }
        let contact = Rest::observe(&mut rest, &s, now + Duration::from_millis(600));
        if matches!(case, "conflict" | "no_lower" | "tracked" | "moving") {
            assert!(contact.is_none(), "{case}");
            continue;
        }
        let contact = contact.unwrap();
        if case == "rope" {
            assert!(contact.rope().is_some());
            continue;
        }
        let mut recovery = support::Recovery::default();
        let failed = Move {
            action: Action::JumpDown,
            to: (103, 68),
        };
        for expected in [Action::Descend, Action::Ascend] {
            let step = recovery.take(contact, &s, options, &[failed]).unwrap();
            assert_eq!(step.action, expected, "{case}");
            recovery.sent(contact, step);
        }
        if matches!(case, "clear" | "upper_goal" | "wide_gap") {
            let step = recovery.take(contact, &s, options, &[failed]).unwrap();
            assert_eq!(step, failed);
            recovery.sent(contact, step);
        }
        assert!(
            recovery.take(contact, &s, options, &[failed]).is_err(),
            "{case}"
        );
    }

    // Unmodeled intermediate ledge at (55, 59): prefer JumpDown when the goal
    // is below and Lift when the goal is at or above the upper shelf.
    for (goal, expected_tail) in [
        (
            (91, 67),
            [
                Move {
                    action: Action::JumpDown,
                    to: (55, 69),
                },
                Move {
                    action: Action::Lift(97),
                    to: (55, 47),
                },
            ],
        ),
        (
            (57, 46),
            [
                Move {
                    action: Action::Lift(97),
                    to: (55, 47),
                },
                Move {
                    action: Action::JumpDown,
                    to: (55, 69),
                },
            ],
        ),
    ] {
        let s = Vision::default()
            .read(&compact_floors::scene_image((55, 59), goal))
            .unwrap();
        let contact = Contact::detect(&s, (55, 59), goal).unwrap();
        let options = Options {
            rope: Some(97),
            ..Default::default()
        };
        let mut recovery = support::Recovery::default();
        let down = recovery.take(contact, &s, options, &[]).unwrap();
        assert_eq!(down.action, Action::Descend);
        recovery.sent(contact, down);
        let up = recovery.take(contact, &s, options, &[]).unwrap();
        assert_eq!(up.action, Action::Ascend);
        recovery.sent(contact, up);
        for expected in expected_tail {
            let step = recovery.take(contact, &s, options, &[]).unwrap();
            assert_eq!(step, expected, "goal={goal:?}");
            recovery.sent(contact, step);
        }
        assert!(recovery.take(contact, &s, options, &[]).is_err());
    }
}

#[test]
fn blocked_drop_review_needs_an_adjacent_safe_column_and_direct_markers() {
    let scene = Vision::default()
        .read(&compact_floors::scene_image((170, 64), (77, 80)))
        .unwrap();
    let drop = Move {
        action: Action::JumpDown,
        to: (170, 81),
    };
    let edge = Move {
        action: Action::Edge(keys::RIGHT),
        to: (177, 81),
    };
    let mut review = support::BlockedDrop::after_block(&scene, &[drop, edge]);
    let mut recovery = support::Recovery::default();
    for action in [Action::Descend, Action::Ascend] {
        let contact = support::BlockedDrop::contact(&mut review, &scene)
            .unwrap()
            .unwrap();
        let step = recovery
            .take(contact, &scene, Options::default(), &[])
            .unwrap();
        assert_eq!(step.action, action);
        recovery.sent(contact, step);
    }
    let contact = support::BlockedDrop::contact(&mut review, &scene)
        .unwrap()
        .unwrap();
    assert!(recovery
        .take(contact, &scene, Options::default(), &[])
        .unwrap_err()
        .is::<RouteExhausted>());
    let mut moved = scene.clone();
    moved.player = Some((170, 81));
    assert!(support::BlockedDrop::contact(&mut review, &moved)
        .unwrap()
        .is_none());
    assert!(review.is_none());
    for failures in [
        vec![],
        vec![edge],
        vec![
            drop,
            Move {
                action: Action::Lift(97),
                to: (170, 34),
            },
        ],
        vec![
            drop,
            Move {
                action: Action::Descend,
                ..drop
            },
        ],
    ] {
        assert!(support::BlockedDrop::after_block(&scene, &failures).is_none());
    }
    for change in 0..10 {
        let mut bad = scene.clone();
        match change {
            0 => bad.tracked = true,
            1 => bad.terrain.anchored = false,
            2 => bad.ambiguous = true,
            3 => bad.goal = None,
            4 => bad.player = Some((170, 81)),
            5 => bad.player = Some((173, 64)),
            6 => bad.player = Some((164, 64)),
            7 => bad.terrain.dark = false,
            8 => bad.terrain.shelves.push(Shelf {
                l: 167,
                r: 174,
                y: 74,
            }),
            _ => bad.terrain.ropes.push(Rope {
                x: 170,
                upper: bad.terrain.on((170, 63)).unwrap(),
                lower: bad.terrain.on(drop.to).unwrap(),
                score: 90,
            }),
        }
        assert!(
            support::BlockedDrop::after_block(&bad, &[drop]).is_none(),
            "change={change}"
        );
    }
}

#[test]
fn recovery_requires_fresh_stable_support_even_when_the_goal_is_hidden() {
    let mut s = logged_workshop();
    s.player = Some((166, 65));
    s.goal = None;
    let start = Instant::now();
    let mut ground = tracking::Ground::default();
    let mut ready = |scene: &Scene, ms| ground.ready(scene, start + Duration::from_millis(ms));
    assert!(!ready(&s, 0));
    assert!(!ready(&s, 1500)); // Mid-rope cannot resume ordinary output.
    s.player = Some((166, 56));
    assert!(!ready(&s, 1700));
    s.ambiguous = true;
    assert!(!ready(&s, 2000));
    s.ambiguous = false;
    assert!(!ready(&s, 2200));
    let row = s.terrain.footing(s.player.unwrap()).unwrap();
    s.terrain.shelves[row].l += 3;
    assert!(!ready(&s, 2400));
    assert!(!ready(&s, 2559));
    assert!(ready(&s, 2560));
    s.player = None;
    assert!(!ready(&s, 2900));
}

#[test]
fn next_target_requires_a_change_or_two_clear_absences() {
    let mut scene = sample();
    let old = scene.goal.unwrap();
    let mut absent = 0;
    for _ in 0..5 {
        assert!(!tracking::next_target(old, Some(&scene), &mut absent));
    }
    scene.goal = None;
    scene.player = Some(old);
    for _ in 0..5 {
        assert!(!tracking::next_target(old, Some(&scene), &mut absent));
    }
    scene.player = Some((60, 112));
    assert!(!tracking::next_target(old, Some(&scene), &mut absent));
    assert!(!tracking::next_target(old, None, &mut absent));
    assert!(!tracking::next_target(old, Some(&scene), &mut absent));
    assert!(tracking::next_target(old, Some(&scene), &mut absent));
    for _ in 0..512 {
        assert!(tracking::next_target(old, Some(&scene), &mut absent));
    }
    scene.goal = Some((140, 32));
    assert!(tracking::next_target(old, Some(&scene), &mut absent));
}

#[test]
fn an_occluded_arrival_needs_a_fresh_visible_target_after_moving() {
    let mut arrival = compact_approach((122, 37));
    arrival.goal = Some((125, 36));
    arrival.tracked = true;
    let mut moved = arrival.clone();
    moved.player = Some((107, 43));
    assert!(!tracking::collection_return(&arrival, &moved));
    moved.tracked = false;
    assert!(tracking::collection_return(&arrival, &moved));
    moved.goal = None;
    assert!(!tracking::collection_return(&arrival, &moved));
}

#[test]
fn collection_return_requires_a_real_move_on_the_same_map() {
    let mut old = logged_workshop();
    old.player = Some((245, 52));
    old.goal = Some((229, 93));
    assert!(!tracking::collection_return(&old, &old));
    let mut moved = old.clone();
    moved.player = Some((88, 37));
    assert!(tracking::collection_return(&old, &moved));
    assert!(moved.plan_with_jump(&[], true, Some(97)).is_some());
    for change in 0..8 {
        let mut s = moved.clone();
        match change {
            0 => s.player = Some((247, 52)),
            1 => s.goal = None,
            2 => s.tracked = true,
            3 => s.ambiguous = true,
            4 => s.frame[0] += 1,
            5 => s.terrain.anchored = false,
            6 => s.player = Some((88, 23)),
            _ => s.goal = Some((90, 37)),
        }
        assert!(!tracking::collection_return(&old, &s), "{change}");
    }
}

// The marker moves while the same goal remains visible. A second
// failure should still leave the listener ready to retry after its cooldown.
pub(super) fn exercise_reposition(worker: &mut Worker) {
    worker.options.moving = 50;
    for (ignore, pulses, status) in [(6, 7, "已到达"), (usize::MAX, 12, "连续三次无位移")]
    {
        worker.reset_round();
        worker.cancel = Default::default();
        SIM.with_borrow_mut(|s| {
            *s = Sim {
                x: 60,
                on_top: true,
                cancel: Some(worker.cancel.clone()),
                slow: Some(SlowMovement {
                    ignore,
                    reposition: Some(worker.gate.clone()),
                    ..Default::default()
                }),
                ..Default::default()
            };
        });
        let run = worker.run_id;
        let result = worker.monitor();
        assert!(
            result.is_err() && worker.cancel.load(Ordering::Acquire),
            "{result:?}"
        );
        assert_ne!(worker.run_id, run);
        assert!(!worker.gate.automatic_paused() && !keys::unreleased());
        let message = worker.state.lock().message.clone();
        assert!(
            message.contains(status)
                && message.ends_with(if ignore == 6 {
                    "等待下一个紫点"
                } else {
                    "等待重试"
                }),
            "{message}"
        );
        SIM.with_borrow(|s| {
            let slow = s.slow.as_ref().unwrap();
            assert_eq!(slow.durations.len(), pulses);
            assert!(slow.started.is_none());
            assert_eq!(slow.idle_frames, 6);
        });
    }
}

#[test]
fn aligned_drops_avoid_one_pixel_corrections_at_the_edge() {
    let mut s = logged_workshop();
    s.goal = Some((229, 93));
    let mut corridor = Corridor::default();
    let options = Options {
        rope: Some(97),
        ..Default::default()
    };
    for x in [247, 245] {
        s.player = Some((x, 52));
        let path = corridor.route(&s, &[], options).unwrap();
        assert_eq!(path[0].action, Action::Walk(keys::LEFT));
        assert!((229..=241).contains(&path[0].to.0), "{path:?}");
        assert_eq!(path[1].action, Action::JumpDown);
        assert_eq!(path[1].to.1, 74);
        assert_eq!(s.plan_with_jump(&[], true, options.rope).unwrap(), path);
    }
    for (x, y, landing) in [(244, 52, 74), (240, 52, 74), (234, 74, 95)] {
        s.player = Some((x, y));
        let path = s.plan_with_jump(&[], true, Some(97)).unwrap();
        assert_eq!(
            path[0],
            Move {
                action: Action::JumpDown,
                to: (x, landing)
            }
        );
    }
    // At x=229 the rope at x=228 requires a clear neighbouring column.
    s.player = Some((229, 74));
    let path = s.plan_with_jump(&[], true, Some(97)).unwrap();
    assert_eq!(path[0].action, Action::Walk(keys::RIGHT));
    assert!(path[0].to.0.abs_diff(228) > 4, "{path:?}");
    assert_eq!(path[1].action, Action::JumpDown);
}

#[test]
fn logged_ledge_prefers_safe_drop_instead_of_walking_off() {
    let mut s = layers();
    s.terrain.shelves = vec![
        Shelf {
            l: 184,
            r: 248,
            y: 53,
        },
        Shelf {
            l: 106,
            r: 184,
            y: 74,
        },
        Shelf {
            l: 201,
            r: 247,
            y: 74,
        },
        Shelf {
            l: 4,
            r: 271,
            y: 95,
        },
    ];
    s.terrain.ropes.clear();
    s.goal = Some((228, 51));
    for x in [166, 181, 182] {
        s.player = Some((x, 75));
        let path = s.plan_with_jump(&[], true, Some(97)).unwrap();
        let down = path.iter().find(|m| !m.walking()).unwrap();
        assert_eq!(down.action, Action::JumpDown, "{path:?}");
        assert!(down.to.0 <= 181);
        if x == 182 {
            assert_eq!(path[0].action, Action::Walk(keys::LEFT));
            let mut motion = Motion::default();
            for ms in [20, 30, 55] {
                let now = Instant::now();
                let tap = motion.tap(path[0], (x, 75), Options::default(), true);
                assert_eq!(tap, ms);
                motion.released(path[0], (x, 75), tap, now, path.get(1).map(|m| m.action));
                assert_eq!(motion.observe((x, 75), true, now), Feedback::Wait);
                motion.observe((x, 75), true, now + Duration::from_millis(180));
            }
        }
    }
}

#[test]
fn jump_down_stops_at_nearest_support_and_keeps_rope_alternatives() {
    let mut s = layers();
    // Use a clear column, separate from the rope mouth at x=48.
    s.player = Some((56, 30));
    s.goal = Some((56, 81));
    let path = s.route().unwrap();
    assert_eq!(path.len(), 3);
    assert!(path.iter().all(|m| m.action == Action::JumpDown));
    assert_eq!(path[0].to, (56, 47));
    let fallback = s.plan(&path[..1]).unwrap();
    assert!(fallback.iter().any(|m| m.action == Action::Descend));
    assert!(fallback.iter().any(|m| m.action == Action::JumpDown));
    s.player = Some((48, 30));
    s.goal = Some((48, 81));
    assert!(s
        .plan_with_jump(&[], false, None)
        .unwrap()
        .iter()
        .all(|m| m.action == Action::Descend));
    s.terrain.ropes.clear();
    assert!(s.plan_with_jump(&[], false, None).is_none());
    s.terrain.shelves[1].l = 47;
    let action = s.route().unwrap()[0];
    assert!(action.walking(), "unsafe entrance {action:?}");
    s.terrain.shelves[1].l = 16;
    s.player = Some((17, 30));
    assert!(s.route().unwrap()[0].walking());
}

#[test]
fn rope_exit_uses_a_reachable_route_and_shares_the_grab_limit() {
    let mut scene = logged_workshop();
    scene.player = Some((166, 65));
    let r = scene.terrain.ropes[4];
    let up = Move {
        action: Action::Ascend,
        to: (166, 56),
    };
    let grab = Move {
        action: Action::Climb,
        ..up
    };
    let down = scene.terrain.down_rope(r);
    assert!(up.same_passage(grab) && grab.same_passage(up));
    assert_eq!(grab.attempts(&[up, grab, down]), 2);
    scene.goal = Some((146, 56));
    assert_eq!(scene.rope_exit(r, &[grab], false, None, &[]), Some(up));
    assert_eq!(
        scene.rope_exit(r, &[grab, up], false, None, &[]),
        Some(down)
    );
    let mut recovery = support::Recovery::default();
    let contact = Contact::Rope(r);
    assert_eq!(
        recovery
            .take(contact, &scene, Options::default(), &[grab])
            .unwrap(),
        up
    );
    recovery.sent(contact, up);
    assert_eq!(
        recovery
            .take(contact, &scene, Options::default(), &[grab, up])
            .unwrap(),
        down
    );
    recovery.sent(contact, down);
    assert!(recovery
        .take(contact, &scene, Options::default(), &[])
        .is_err());
    assert_eq!(
        scene.rope_exit(r, &[grab, up, down, down], true, None, &[]),
        None
    );
    scene.goal = Some((180, 74));
    assert_eq!(scene.rope_exit(r, &[], true, None, &[]), Some(down));
    // A higher but disconnected platform is only reachable via the bottom.
    scene.goal = Some((55, 54));
    scene.terrain.shelves[r.upper].l = 161;
    scene.terrain.shelves[r.upper].r = 171;
    assert_eq!(scene.rope_exit(r, &[], true, None, &[]), Some(down));
    scene.tracked = true;
    assert_eq!(scene.rope_exit(r, &[], true, None, &[]), None);
}

#[test]
fn rope_replay_measures_actual_distance_to_platform_after_resize() {
    let mut replay = Replay {
        run: 76,
        reads: 0,
        scans: 0,
        inputs: vec![keys::JUMP],
        held: vec![keys::UP],
        landed: None,
        released: None,
    };
    let scene = Vision::default().read(&replay.frame().unwrap()).unwrap();
    let p = scene.player.unwrap();
    let r = scene.terrain.ropes[4];
    let height = scene.terrain.shelves[r.upper].y;
    assert_eq!(p.1 - height, 4, "p={p:?} upper={height} rope={r:?}");
    assert_eq!(scene.terrain.hanging_rope(p), Some(r));
}

#[test]
fn rope_endpoint_waits_for_late_progress_only_on_the_approach_side() {
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    for action in [
        Action::Climb,
        Action::Ascend,
        Action::Descend,
        Action::JumpDown,
        Action::Lift(82),
    ] {
        let step = Move {
            action,
            to: (52, 72),
        };
        for offset in -5..=5 {
            let y = 72 + offset;
            let mut landing = Landing::at(y, start);
            let rising = matches!(action, Action::Ascend | Action::Climb);
            landing.observe(y, rising, at(80));
            landing.observe(y, rising, at(160));
            let short = if rising {
                offset
            } else if action == Action::Descend {
                -offset
            } else {
                0
            };
            for ms in [160, 549, 550] {
                assert_eq!(
                    landing.reached(step, at(ms)),
                    short <= 3 && (short < 2 || ms >= 550),
                    "{action:?} {offset}"
                );
            }
        }
    }
}

#[test]
fn rope_endpoint_only_narrows_support_inside_the_strand() {
    let mut s = logged_workshop();
    let t = &s.terrain;
    for y in [60, 61, 62, 65, 68, 69, 70] {
        let p = (166, y);
        assert_eq!(t.footing(p), None);
        assert_eq!(t.hanging_rope(p), Some(t.ropes[4]));
    }
    for p in [(166, 59), (166, 71), (166, 52), (166, 78), (170, 60)] {
        assert!(t.footing(p).is_some());
        assert!(t.hanging_rope(p).is_none());
    }
    s.player = Some((166, 60));
    s.goal = Some((166, 56));
    assert!(s.plan(&[]).is_none());
    assert!(!tracking::Ground::default().ready(&s, Instant::now()));
    s.terrain.ropes[4].score = 35;
    assert!(s.terrain.footing((166, 60)).is_some());
}

#[test]
fn hanging_requires_a_stable_visible_pair_and_one_confirmed_connection() {
    let mut s = logged_workshop();
    s.player = Some((164, 65));
    s.goal = Some((180, 74));
    let at = Instant::now();
    let check = |rest: &mut Option<Rest>, scene: &Scene, ms| {
        Rest::observe(rest, scene, at + Duration::from_millis(ms)).and_then(Contact::rope)
    };
    let mut rest = None;
    assert!(check(&mut rest, &s, 0).is_none());
    assert!(check(&mut rest, &s, 300).is_none());
    assert!(check(&mut rest, &s, 549).is_none());
    assert_eq!(check(&mut rest, &s, 550), Some(s.terrain.ropes[4]));
    for change in 0..11 {
        let mut invalid = s.clone();
        match change {
            0 => invalid.tracked = true,
            1 => invalid.ambiguous = true,
            2 => invalid.player = Some((164, 68)),
            3 => invalid.terrain.ropes.clear(),
            4 => invalid.terrain.ropes[4].score = 35,
            5 => invalid.terrain.anchored = false,
            6 => invalid.terrain.ropes.push(Rope {
                x: 163,
                ..s.terrain.ropes[4]
            }),
            7 => invalid.goal = None,
            8 => invalid.frame[0] += 1,
            9 => invalid.player = Some((164, 58)),
            _ => invalid.goal = Some((135, 74)),
        }
        let mut rest = None;
        assert!(check(&mut rest, &s, 0).is_none());
        assert!(check(&mut rest, &s, 300).is_none());
        assert!(check(&mut rest, &invalid, 600).is_none(), "change={change}");
        assert!(check(&mut rest, &s, 700).is_none(), "change={change}");
    }
    assert!(check(&mut rest, &s, 1050).is_none());
}

#[test]
fn airborne_motion_does_not_expire_a_freshly_confirmed_landing() {
    let mut motion = Motion::default();
    let t = Instant::now();
    let step = Move {
        action: Action::Walk(keys::RIGHT),
        to: (169, 74),
    };
    motion.released(step, (109, 73), 95, t, None);
    let landed = t + Duration::from_millis(1000);
    // Ordinary horizontal motion still has a deadline.
    assert_eq!(motion.observe((160, 75), true, landed), Feedback::Unstable);
    motion.end_segment();
    assert_eq!(motion.observe((160, 75), true, landed), Feedback::Ready);
}

#[test]
fn changing_floor_drops_horizontal_retry_history() {
    let mut motion = Motion::default();
    let p = (53, 94);
    let step = Move {
        action: Action::Walk(keys::LEFT),
        to: (52, 95),
    };
    let now = Instant::now();
    for _ in 0..2 {
        motion.released(step, p, 70, now, Some(Action::Climb));
        assert_eq!(motion.observe(p, true, now), Feedback::Wait);
        assert_eq!(
            motion.observe(p, true, now + Duration::from_millis(200)),
            Feedback::Ready
        );
    }
    motion.end_segment();
    assert_eq!(motion.tap(step, p, Options::default(), true), 20);
    motion.released(step, p, 20, now, None);
    assert_eq!(motion.observe(p, true, now), Feedback::Wait);
    assert_eq!(
        motion.observe(p, true, now + Duration::from_millis(200)),
        Feedback::Ready
    );
}

#[test]
fn compact_rope_approach_uses_the_last_effective_stride_before_blocking() {
    let mut motion = Motion::default();
    let step = Move {
        action: Action::Walk(keys::LEFT),
        to: (63, 31),
    };
    let mut now = Instant::now();
    let mut pulse = |at, end, ms| {
        motion.released(step, (at, 31), ms, now, None);
        assert_eq!(
            motion.observe((end, 31), true, now + Duration::from_millis(45)),
            Feedback::Wait
        );
        now += Duration::from_millis(200);
        assert_eq!(motion.observe((end, 31), true, now), Feedback::Ready);
        motion.tap(step, (end, 31), Options::default(), true)
    };
    let first = pulse(66, 64, 84);
    let second = pulse(64, 64, first);
    assert_eq!((first, second), (20, 30));
    assert_eq!(pulse(64, 64, second), 84);
}

fn compact_with_ropes(player: Point, goal: Point) -> Scene {
    let mut s = compact_approach(player);
    s.goal = Some(goal);
    s.terrain.ropes = [
        (34, 0, 3, 68),
        (68, 3, 6, 62),
        (84, 4, 7, 78),
        (109, 7, 9, 63),
        (32, 6, 9, 82),
        (103, 1, 4, 90),
        (146, 2, 5, 90),
        (121, 5, 9, 90),
    ]
    .into_iter()
    .map(|(x, upper, lower, score)| Rope {
        x,
        upper,
        lower,
        score,
    })
    .collect();
    s
}

#[test]
fn compact_rope_approach_aligns_and_can_drop_on_the_other_side() {
    let mut s = compact_with_ropes((65, 31), (120, 24));
    let blocked = Move {
        action: Action::Walk(keys::LEFT),
        to: (64, 31),
    };
    let descent = Move {
        action: Action::Descend,
        to: (68, 42),
    };
    let lift = Move {
        action: Action::Lift(97),
        to: (65, 20),
    };
    let path = s
        .plan_with_jump(&[blocked, descent, lift], true, Some(97))
        .unwrap();
    assert_eq!(path[0].action, Action::Walk(keys::RIGHT), "{path:?}");
    assert_eq!(path[1], descent);
    s.player = Some((65, 32));
    assert_eq!(
        s.plan_with_jump(&[blocked, descent, lift], true, Some(97))
            .unwrap()[0]
            .action,
        Action::Walk(keys::RIGHT)
    );
    s.player = Some((64, 31));
    let path = s.plan_with_jump(&[blocked, descent, lift, descent], true, Some(97));
    assert!(
        path.is_none(),
        "no unguarded drop at the rope mouth: {path:?}"
    );
    s.player = Some((63, 31));
    assert_eq!(
        s.plan_with_jump(&[blocked, descent, lift, descent], true, Some(97))
            .unwrap()[0]
            .action,
        Action::JumpDown
    );
}

#[test]
fn compact_rope_approach_brakes_before_grabbing_and_keeps_a_blocked_fallback() {
    let mut s = compact_with_ropes((34, 54), (67, 30));
    let grab = Move {
        action: Action::Climb,
        to: (32, 42),
    };
    let align = Move {
        action: Action::Walk(keys::LEFT),
        to: (32, 54),
    };
    assert_eq!(&s.plan(&[]).unwrap()[..2], &[align, grab]);
    let blocked = Move {
        to: (34, 54),
        ..align
    };
    assert_eq!(s.plan(&[blocked]).unwrap()[0], grab);
    s.player = Some((33, 54));
    assert_eq!(s.plan(&[]).unwrap()[0], grab);
    s.player = Some((32, 54));
    assert_eq!(s.plan(&[grab]).unwrap()[0], grab);
    assert!(s.plan(&[grab, grab]).is_none());
}

#[test]
fn a_late_pixel_of_coasting_resets_the_final_rope_check_only() {
    let walk = Move {
        action: Action::Walk(keys::LEFT),
        to: (32, 54),
    };
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    for next in [Action::Climb, Action::Descend] {
        let mut motion = Motion::default();
        motion.released(walk, (35, 54), 120, start, Some(next));
        for (ms, x) in [(45, 34), (148, 34), (190, 33), (250, 32), (405, 32)] {
            assert_eq!(motion.observe((x, 54), true, at(ms)), Feedback::Wait);
        }
        assert_eq!(motion.observe((32, 54), true, at(410)), Feedback::Ready);
        motion.released(walk, (39, 54), 120, start, Some(next));
        assert_eq!(motion.observe((36, 54), true, at(45)), Feedback::Wait);
        assert_eq!(motion.observe((36, 54), true, at(130)), Feedback::Ready);
    }
}

#[test]
fn compact_lift_crosses_the_diamond_on_the_way_to_the_top() {
    let mut vision = Vision::default();
    let q = (67, 30);
    let first = vision.read(&compact_ruins((67, 54), q)).unwrap();
    let mut target = tracking::Target::begin(&first, q, (67, 54)).unwrap();
    let mut at = Instant::now();
    let mut crossing = tracking::Crossing::default();
    for y in (16..=54).rev().chain(17..=21) {
        at += Duration::from_millis(45);
        let mut s = vision.read(&compact_ruins((67, y), q)).unwrap();
        let seen = s.goal;
        target.observe(&mut s, at);
        let waiting = crossing.waiting(&mut s, (67, 54), q, (67, 20), at).unwrap();
        assert_eq!(waiting, seen.is_none(), "y={y} seen={seen:?} {s:?}");
        if y == 21 {
            assert!(!waiting && !s.tracked && s.pair().is_some());
        }
        if y == 30 {
            for change in 0..6 {
                let mut bad = s.clone();
                let mut later = at;
                match change {
                    0 => bad.ambiguous = true,
                    1 => bad.player = None,
                    2 => bad.terrain.anchored = false,
                    3 => bad.player = Some((77, 30)),
                    4 => bad.player = Some((67, 21)),
                    _ => {
                        bad.player = None;
                        later += Duration::from_millis(950);
                    }
                }
                let mut invalid_crossing = tracking::Crossing::default();
                if change == 5 {
                    assert!(crossing
                        .waiting(&mut bad, (67, 54), q, (67, 20), later)
                        .is_err());
                } else if change == 1 {
                    assert!(invalid_crossing
                        .waiting(&mut bad, (67, 54), q, (67, 20), later)
                        .unwrap());
                    assert!(invalid_crossing
                        .waiting(
                            &mut bad,
                            (67, 54),
                            q,
                            (67, 20),
                            later + Duration::from_millis(950),
                        )
                        .is_err());
                } else {
                    let result = invalid_crossing.waiting(&mut bad, (67, 54), q, (67, 20), later);
                    assert!(
                        result.is_err(),
                        "change={change} scene={bad:?} result={result:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn workshop_lift_can_land_on_the_obscured_target_shelf_and_replan() {
    let mut crossing = tracking::Crossing::default();
    let mut scene = logged_workshop();
    let q = (115, 74);
    let start = Instant::now();
    scene.player = Some((109, 94));
    scene.goal = Some(q);
    let mut target = tracking::Target::begin(&scene, q, (109, 94)).unwrap();

    scene.player = Some((109, 79));
    scene.goal = Some((117, 74));
    target.observe(&mut scene, start);
    assert!(crossing
        .waiting(&mut scene, (109, 94), q, (109, 27), start)
        .unwrap());
    assert_eq!(scene.goal, Some(q));
    assert!(scene.tracked);

    scene.player = Some((109, 75));
    scene.goal = None;
    scene.tracked = false;
    let landed = start + Duration::from_millis(80);
    target.observe(&mut scene, landed);
    assert!(crossing
        .waiting(&mut scene, (109, 94), q, (109, 27), landed)
        .unwrap());

    scene.goal = None;
    scene.tracked = false;
    let settled = start + Duration::from_millis(240);
    target.observe(&mut scene, settled);
    assert!(!crossing
        .waiting(&mut scene, (109, 94), q, (109, 27), settled)
        .unwrap());
    assert_eq!(scene.pair(), Some(((109, 75), q)));
    assert!(scene.tracked);
    assert_eq!(scene.terrain.footing((109, 75)), scene.terrain.on(q));
    assert_eq!(
        scene.plan(&[]).unwrap()[0].action,
        Action::Walk(keys::RIGHT)
    );

    let mut moving = tracking::Crossing::default();
    let mut overshoot = logged_workshop();
    overshoot.player = Some((109, 79));
    overshoot.goal = None;
    assert!(moving
        .waiting(&mut overshoot, (109, 94), q, (109, 27), start)
        .unwrap());
    overshoot.player = Some((111, 70));
    assert!(moving
        .waiting(
            &mut overshoot,
            (109, 94),
            q,
            (109, 27),
            start + Duration::from_millis(80),
        )
        .unwrap());
}

#[test]
fn compact_drift_and_missing_strand_keep_the_middle_lift_reachable() {
    let mut s = compact_with_ropes((124, 37), (89, 32));
    let drop = Move {
        action: Action::JumpDown,
        to: (91, 32),
    };
    let down = Move {
        action: Action::Descend,
        to: (121, 54),
    };
    let missed = Move {
        action: Action::Lift(97),
        to: (145, 25),
    };
    let path = s.plan_with_jump(&[drop], true, Some(97)).unwrap();
    assert_eq!(path[0].action, Action::Walk(keys::LEFT));
    assert_eq!(path[1], down);
    s.terrain.ropes.retain(|r| r.x != 109);
    for p in [(144, 26), (145, 26), (155, 44), (155, 54)] {
        s.player = Some(p);
        let route = s
            .plan_with_jump(&[drop, down, missed], true, Some(97))
            .unwrap();
        assert!(
            route
                .iter()
                .any(|m| m.action == Action::Lift(97) && m.to.1 == 22),
            "{route:?}"
        );
        assert!(
            route
                .iter()
                .any(|m| m.action == Action::Descend && m.to == (103, 32)),
            "{route:?}"
        );
        assert!(!route
            .iter()
            .any(|m| m.action == Action::JumpDown && m.to.1 == 32));
    }
}

#[test]
fn compact_missed_lift_does_not_remove_the_other_top_platform() {
    let mut s = compact_with_ropes((32, 54), (67, 30));
    let climb = Move {
        action: Action::Climb,
        to: (32, 42),
    };
    let failures = [
        Move {
            action: Action::Descend,
            to: (121, 54),
        },
        Move {
            action: Action::Lift(97),
            to: (145, 25),
        },
        climb,
        climb,
    ];
    for x in [32, 33, 67] {
        s.player = Some((x, 54));
        let route = s.plan_with_jump(&failures, true, Some(97)).unwrap();
        assert!(
            route
                .iter()
                .any(|m| m.action == Action::Lift(97) && m.to.1 == 20),
            "{route:?}"
        );
        assert!(
            route
                .iter()
                .any(|m| m.action == Action::JumpDown && m.to.1 == 31),
            "{route:?}"
        );
        assert!(!route.contains(&climb));
        assert!(s.plan_with_jump(&failures, true, None).is_none());
    }
    // The controller replans at every entrance. Simulate short pulses
    // from both logged stops, with an actual landing one pixel off the
    // registered floor, to catch a route that oscillates after replanning.
    for start in [32, 33, 155] {
        let mut p = (start, 54);
        let mut used = Vec::new();
        for _ in 0..110 {
            s.player = Some(p);
            let path = s.plan_with_jump(&failures, true, Some(97)).unwrap();
            let Some(step) = path.first() else { break };
            match step.action {
                Action::Walk(key) => p.0 += if key == keys::RIGHT { 1 } else { -1 },
                Action::Lift(97) => {
                    assert_eq!(p.1, 54);
                    assert_eq!(step.to, (p.0, 20));
                    p.1 = 21;
                    used.push(step.action);
                }
                Action::JumpDown => {
                    assert_eq!(p.1, 21);
                    assert_eq!(step.to, (p.0, 31));
                    assert!(p.0.abs_diff(34) > 4);
                    p.1 = 31;
                    used.push(step.action);
                }
                _ => panic!("start={start} p={p:?} {path:?}"),
            }
        }
        assert_eq!(used, [Action::Lift(97), Action::JumpDown]);
        assert!(near(p, (67, 30)) && p.0.abs_diff(67) <= 3);
    }
    // Even walking to a different column must not reopen the failed top.
    s.player = Some((140, 54));
    s.goal = Some((135, 25));
    assert!(s.plan_with_jump(&[], false, Some(97)).is_some());
    assert!(s.plan_with_jump(&failures, false, Some(97)).is_none());
}

#[test]
fn drops_avoid_rope_mouths_and_attached_dots_can_descend_without_walking() {
    let mut s = logged_workshop();
    s.player = Some((143, 57));
    s.goal = Some((180, 74));
    let path = s.plan_with_jump(&[], true, Some(97)).unwrap();
    assert!(
        path.iter().any(|m| m.action == Action::JumpDown),
        "{path:?}"
    );
    for m in &path {
        if m.action == Action::JumpDown && m.to.1 == 74 {
            assert!(m.to.0.abs_diff(166) > 4, "{path:?}");
        }
    }
    s.player = Some((164, 58));
    let descent = Move {
        action: Action::Descend,
        to: (166, 74),
    };
    assert_eq!(s.terrain.descent((164, 58), (180, 74)), Some(descent));
    for at in [(160, 58), (164, 54), (164, 74), (164, 95)] {
        assert_eq!(s.terrain.descent(at, (180, 74)), None);
    }
    assert_eq!(s.terrain.descent((164, 58), (180, 95)), None);
    let blocked = [
        Move {
            action: Action::JumpDown,
            to: (166, 74),
        },
        Move {
            action: Action::Walk(keys::LEFT),
            to: (164, 58),
        },
        Move {
            action: Action::Walk(keys::RIGHT),
            to: (164, 58),
        },
    ];
    let path = s.plan(&blocked).unwrap();
    assert_eq!(path[0], descent, "{path:?}");
    let mut closed = blocked.to_vec();
    closed.extend([descent, descent]);
    assert!(s.plan(&closed).is_none());
    s.terrain.ropes[4].score = 35;
    assert_eq!(s.terrain.descent((164, 58), (180, 74)), None);
}

#[test]
fn failed_lift_then_failed_rope_selects_a_third_entrance() {
    let mut s = layers();
    s.player = Some((46, 81));
    s.goal = Some((48, 30));
    s.terrain.ropes.push(Rope {
        x: 102,
        upper: 2,
        lower: 3,
        score: 94,
    });
    let a = s.plan_with_jump(&[], true, Some(82)).unwrap();
    assert_eq!(a[0].action, Action::Lift(82));
    let b = s.plan_with_jump(&[a[0]], true, Some(82)).unwrap();
    assert_eq!(b[0].action, Action::Climb);
    let c = s.plan_with_jump(&[a[0], b[0]], true, Some(82)).unwrap();
    assert_eq!(c[0].to, (102, 81));
    s.terrain.ropes.pop();
    assert_eq!(
        s.plan(&[b[0]]).unwrap()[0],
        b[0],
        "retain two pixel tolerance"
    );
}

#[test]
fn reject_blocked_direction_and_replan_from_actual_floor() {
    let mut s = layers();
    s.player = Some((119, 81));
    s.goal = Some((48, 30));
    s.terrain.ropes.push(Rope {
        x: 145,
        upper: 2,
        lower: 3,
        score: 96,
    });
    let failed = Move {
        action: Action::Walk(keys::LEFT),
        to: (119, 81),
    };
    assert_eq!(
        s.plan(&[failed]).unwrap()[0].action,
        Action::Walk(keys::RIGHT)
    );
    s.goal = Some((35, 81));
    assert!(s.plan(&[failed]).is_none());
    s.goal = Some((119, 64));
    s.player = Some((119, 30));
    let mut cache = Corridor::default();
    let planned = cache.route(&s, &[], Options::default()).unwrap();
    assert_eq!(planned[0].action, Action::JumpDown);
    s.player = Some((119, 81));
    let alternative = cache.route(&s, &planned[..1], Options::default()).unwrap();
    assert!(alternative.iter().any(|m| m.action == Action::Climb));
}

#[test]
fn coast_delay_braking_and_oscillation() {
    let start = Instant::now();
    let mut motion = Motion::default();
    let approach = Move {
        action: Action::Walk(keys::LEFT),
        to: (48, 81),
    };
    let at = |ms| start + Duration::from_millis(ms);
    motion.released(approach, (55, 81), 55, start, None);
    for (ms, x) in [
        (40, 55),
        (95, 55),
        (140, 50),
        (190, 49),
        (235, 46),
        (280, 46),
    ] {
        assert_eq!(motion.observe((x, 81), true, at(ms)), Feedback::Wait);
    }
    assert_eq!(motion.observe((46, 81), true, at(330)), Feedback::Ready);
    let near = motion.tap(approach, (53, 81), Options::default(), true);
    let far = motion.tap(approach, (95, 81), Options::default(), true);
    assert!(near < far && near >= 20);
    for (i, (x, end, key)) in [
        (44, 52, keys::RIGHT),
        (52, 44, keys::LEFT),
        (44, 52, keys::RIGHT),
    ]
    .into_iter()
    .enumerate()
    {
        motion.released(
            Move {
                action: Action::Walk(key),
                ..approach
            },
            (x, 81),
            20,
            start,
            None,
        );
        assert_eq!(motion.observe((end, 81), true, at(50)), Feedback::Wait);
        assert_eq!(
            motion.observe((end, 81), true, at(145)),
            if i == 2 {
                Feedback::Oscillating
            } else {
                Feedback::Ready
            }
        );
    }
}

#[test]
fn route_reuse_expires_at_an_entrance_or_when_terrain_changes() {
    let mut s = layers();
    s.player = Some((120, 81));
    s.goal = Some((48, 30));
    let mut cache = Corridor::default();
    let first = cache.route(&s, &[], Options::default()).unwrap();
    s.player = Some((100, 81));
    assert_eq!(cache.route(&s, &[], Options::default()).unwrap(), first);
    s.player = Some((50, 81));
    assert_eq!(
        cache.route(&s, &[], Options::default()).unwrap()[0].action,
        Action::Climb
    );
    s.terrain.ropes.clear();
    assert!(cache.route(&s, &[], Options::default()).is_none());
}

#[test]
#[ignore = "measure the horizontal planning path separately from capture"]
fn measure_route_reuse() {
    let mut s = layers();
    s.player = Some((120, 81));
    s.goal = Some((48, 30));
    let mut cache = Corridor::default();
    let start = Instant::now();
    for i in 0..2000 {
        s.player = Some((120 - i % 60, 81));
        std::hint::black_box(s.route().unwrap());
    }
    let fresh = start.elapsed();
    let start = Instant::now();
    for i in 0..2000 {
        s.player = Some((120 - i % 60, 81));
        std::hint::black_box(cache.route(&s, &[], Options::default()).unwrap());
    }
    println!("2000 plans fresh={fresh:?} reuse={:?}", start.elapsed());
}

#[test]
fn logged_gap_never_plans_through_an_uncertain_middle_floor() {
    let mut s = logged_workshop();
    s.goal = Some((85, 71));
    for x in 184..=248 {
        s.player = Some((x, 52));
        let path = s.plan_with_jump(&[], true, Some(97)).unwrap();
        let mut at = s.player.unwrap();
        for step in &path {
            if matches!(step.action, Action::JumpDown | Action::Edge(_)) {
                let landing = s.terrain.shelves[s.terrain.on(step.to).unwrap()];
                assert!(landing.safe(step.to.0), "x={x} {path:?}");
                assert!(
                    !s.terrain.shelves.iter().any(|shelf| {
                        shelf.y > at.1 + 9 && shelf.y < step.to.1 && shelf.margin(step.to.0) >= -4
                    }),
                    "x={x} skips a possible landing {path:?}"
                );
            }
            at = step.to;
        }
        assert!(near(at, s.goal.unwrap()));
    }
}

#[test]
fn uncertain_edges_block_falls_but_do_not_become_arrivals() {
    let mut s = logged_workshop();
    s.goal = Some((85, 95));
    // Isolate one ledge. On the unscaled workshop, both uncertainty
    // bands cover the gap when the simulated core grows to ten pixels.
    s.terrain.shelves[7].r = 155;
    for (width, radius) in [(245, 4), (277, 4), (414, 6), (660, 10)] {
        s.frame[2] = width;
        assert_eq!(s.clearance(), radius);
        for (lip, dir) in [(201, -1), (247, 1)] {
            let x = lip + dir * radius;
            s.player = Some((x, 67));
            assert!(s.preview_with_jump(&[], true, Some(97)).is_none());
            s.player = Some((x + dir, 67));
            let (landing, _) = s.preview_with_jump(&[], true, Some(97)).unwrap();
            assert_eq!(landing, Some((x + dir, 95)));
            s.player = Some((x, 73));
            assert!(s.terrain.on(s.player.unwrap()).is_none());
            assert!(s.plan_with_jump(&[], true, Some(97)).is_none());
        }
    }
}

#[test]
fn unsupported_ledge_needs_stability_and_an_unambiguous_inward_direction() {
    let mut s = logged_workshop();
    s.player = Some((197, 73));
    s.goal = Some((85, 71));
    let at = Instant::now();
    let check = |rest: &mut Option<Rest>, scene: &Scene, ms| {
        Rest::observe(rest, scene, at + Duration::from_millis(ms))
    };
    for (x, key) in [(197, keys::RIGHT), (251, keys::LEFT)] {
        let mut frame = s.clone();
        frame.player = Some((x, 73));
        let mut rest = None;
        assert!(check(&mut rest, &frame, 0).is_none());
        assert!(check(&mut rest, &frame, 300).is_none());
        assert!(check(&mut rest, &frame, 549).is_none());
        let contact = check(&mut rest, &frame, 550).unwrap();
        let mut budget = support::Recovery::default();
        let m = budget
            .take(contact, &frame, Options::default(), &[])
            .unwrap();
        assert_eq!(m.action, Action::Walk(key));
        assert!(s.terrain.shelves[8].safe(m.to.0));
        budget.sent(contact, m);
        assert!(budget
            .take(contact, &frame, Options::default(), &[])
            .is_err());
    }
    for change in 0..12 {
        let mut invalid = s.clone();
        match change {
            0 => invalid.tracked = true,
            1 => invalid.ambiguous = true,
            2 => invalid.player = Some((197, 70)),
            3 => invalid.terrain.ropes[5].x = 197,
            4 => invalid.terrain.shelves[7].r = 194,
            5 => invalid.terrain.anchored = false,
            6 => invalid.terrain.shelves[8].r = 207,
            7 => invalid.goal = None,
            8 => invalid.frame[0] += 1,
            9 => invalid.player = Some((199, 73)),
            10 => invalid.goal = Some((202, 74)),
            _ => invalid.player = Some((196, 73)),
        }
        let mut rest = None;
        assert!(check(&mut rest, &s, 0).is_none());
        assert!(check(&mut rest, &s, 300).is_none());
        assert!(check(&mut rest, &invalid, 600).is_none(), "change={change}");
        assert!(check(&mut rest, &s, 700).is_none(), "change={change}");
    }
}

#[test]
fn logged_lift_avoids_a_possible_higher_ledge() {
    let mut s = logged_workshop();
    s.goal = Some((159, 56));
    for start in [(143, 94), (37, 73), (41, 94), (142, 95), (144, 94)] {
        s.player = Some(start);
        let path = s.plan_with_jump(&[], true, Some(97)).unwrap();
        assert!(
            path.iter().all(|m| {
                !matches!(m.action, Action::Lift(_))
                    || !s
                        .terrain
                        .shelves
                        .iter()
                        .any(|shelf| shelf.y < m.to.1 && shelf.margin(m.to.0) >= -s.clearance())
            }),
            "{start:?} {path:?}"
        );
        assert_eq!(path.last().unwrap().to, (159, 56));
    }
}

#[test]
fn lifting_uses_the_current_column_only_when_the_gap_is_clear() {
    let mut s = logged_workshop();
    s.player = Some((178, 94));
    s.goal = Some((180, 74));
    for right in [172, 173, 174, 175] {
        s.terrain.shelves[2].r = right;
        s.terrain.shelves[4].r = right;
        let path = s.plan_with_jump(&[], true, Some(97)).unwrap();
        let direct = Move {
            action: Action::Lift(97),
            to: (178, 74),
        };
        assert_eq!(path[0] == direct, right <= 173, "{right} {path:?}");
        // A narrow gap may close entirely, but another approach must remain.
        for step in path {
            if matches!(step.action, Action::Lift(_)) && step.to.1 == 74 {
                assert!(step.to.0 > right + 4 && step.to.0 < 184 - 4);
            }
        }
    }
}

#[test]
fn moving_handoff_keeps_observing_until_the_marker_settles() {
    let mut scene = compact_with_ropes((178, 54), (78, 53));
    let start = Instant::now();
    let mut review = support::Observation::handoff(start, scene.player.unwrap());
    for (ms, p) in [
        (0, (178, 54)),
        (254, (169, 45)),
        (752, (149, 54)),
        (1246, (137, 45)),
        (1502, (129, 45)),
        (1970, (106, 54)),
        (2575, (87, 53)),
        (2660, (87, 53)),
        (2750, (87, 53)),
    ] {
        scene.player = Some(p);
        let result = review
            .observe(&scene, p, true, start + Duration::from_millis(ms))
            .unwrap();
        assert_eq!(result == Footing::Grounded, ms == 2750);
    }
}

#[test]
fn handoff_has_independent_stall_and_total_deadlines() {
    let mut s = compact_with_ropes((87, 14), (78, 53));
    let start = Instant::now();
    for (ms, stride) in [(1500, 0), (4000, 3)] {
        let mut review = support::Observation::handoff(start, s.player.unwrap());
        for i in 0..=ms / 500 {
            let p = (87 + i * stride, 14);
            s.player = Some(p);
            let state = review.observe(&s, p, true, start + Duration::from_millis(i as u64 * 500));
            if i * 500 == ms {
                assert!(state.unwrap_err().is::<HandoffTimeout>());
            } else {
                assert!(matches!(state.unwrap(), Footing::Waiting { .. }));
            }
        }
    }
}

#[test]
fn after_release_drift_and_transient_floor_hits_do_not_unlock_the_planner() {
    let mut scene = logged_workshop();
    let at = Instant::now();
    let mut review = support::Observation::released(at);
    for (ms, p) in [
        (0, (201, 73)),
        (80, (202, 73)),
        (160, (203, 73)),
        (240, (204, 73)),
        (320, (204, 79)),
        (400, (204, 83)),
        (480, (204, 94)),
        (560, (204, 94)),
        (640, (204, 94)),
    ] {
        scene.player = Some(p);
        let state = review
            .observe(&scene, p, true, at + Duration::from_millis(ms))
            .unwrap();
        assert_eq!(state == Footing::Grounded, ms == 640, "at {ms} ms");
    }
    let mut review = support::Observation::released(at);
    assert!(review
        .observe(
            &scene,
            scene.player.unwrap(),
            true,
            at + Duration::from_millis(1500)
        )
        .unwrap_err()
        .is::<RouteExhausted>());
}

#[test]
fn waiting_for_the_lease_requires_fresh_evidence_and_preserves_review_time() {
    let mut scene = logged_workshop();
    let p = (197, 73);
    scene.player = Some(p);
    let at = Instant::now();
    let mut state = support::Observation::default();
    for ms in [0, 300, 550, 2600, 2900, 3150] {
        let now = at + Duration::from_millis(ms);
        if ms == 2600 {
            state.acquired(now);
        }
        let decision = state.observe(&scene, p, ms >= 2600, now).unwrap();
        assert_eq!(
            matches!(decision, Footing::Contact(_)),
            ms == 550 || ms == 3150
        );
    }
}

#[test]
fn suspended_rope_two_pixels_from_upper_lip_recovers_while_one_pixel_edge_is_rejected() {
    // Logged BlueFloor stall at (90, 51) between Shelf { l: 88, r: 125, y: 45 }
    // (margin = 2) and Shelf { l: 76, r: 97, y: 57 } (margin = 7).
    let scene = Vision::default()
        .read(&compact_floors::scene_image((90, 51), (91, 67)))
        .unwrap();
    assert!(scene.terrain.anchored && scene.terrain.footing((90, 51)).is_none());
    let contact = Contact::detect(&scene, (90, 51), (91, 67))
        .expect("suspended column at margin 2 / 7 should be recoverable");
    let mut recovery = support::Recovery::default();
    let step = recovery
        .take(contact, &scene, Options::default(), &[])
        .unwrap();
    assert_eq!(
        step,
        Move {
            action: Action::Descend,
            to: (90, 57),
        }
    );
    // One pixel from the upper lip ((89, 51), margin = 1) must still be rejected.
    let mut edge = scene.clone();
    edge.player = Some((89, 51));
    assert!(Contact::detect(&edge, (89, 51), (91, 67)).is_none());
}

#[test]
fn transient_unanchored_detection_only_matches_same_frame_and_goal() {
    let anchored = Vision::default()
        .read(&compact_floors::scene_image((90, 48), (91, 67)))
        .unwrap();
    assert!(anchored.terrain.anchored);

    let mut glitch = anchored.clone();
    glitch.terrain.anchored = false;
    glitch.terrain.shelves.truncate(4);
    assert!(is_transient_unanchored(
        anchored.frame,
        &anchored.terrain,
        &glitch,
        (91, 67),
    ));

    // Goal moved or map frame changed must still abort immediately.
    let mut shifted_goal = glitch.clone();
    shifted_goal.goal = Some((120, 67));
    assert!(!is_transient_unanchored(
        anchored.frame,
        &anchored.terrain,
        &shifted_goal,
        (91, 67),
    ));
    let mut resized = glitch.clone();
    resized.frame = [8, 68, 192, 95];
    assert!(!is_transient_unanchored(
        anchored.frame,
        &anchored.terrain,
        &resized,
        (91, 67),
    ));
}
