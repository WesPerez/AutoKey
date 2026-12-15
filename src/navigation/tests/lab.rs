//! Optional cross-process integration with our independent WinForms map.
//! The test program exchanges pixels and simulated keys over private pipes.
//! There is no desktop capture or system input. No level metadata is sent.
use super::*;
use crate::{
    engine::AutomationEngine,
    input::tests::HiddenWindow,
    workflow::{self, Action, Step, Task},
};
use std::{
    io::{Read, Write},
    os::windows::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::mpsc,
};

pub(super) struct Bridge {
    child: Child,
    cancel: Arc<AtomicBool>,
    scans: usize,
    collected: bool,
    level: i32,
    reads: usize,
    input: Vec<u16>,
    save: bool,
    replay: Option<Replay>,
}

// Keep only the optional seventh scene in memory. Never encode images while
// measuring a hold. The key event stream and the detector reads are distinct.
#[derive(Default)]
struct Replay {
    start: Option<Instant>,
    timeline: String,
    frames: Vec<RgbaImage>,
}
impl Replay {
    fn record(&mut self, event: &str, value: usize) {
        use std::fmt::Write;
        let t = self.start.get_or_insert_with(Instant::now).elapsed();
        writeln!(self.timeline, "{}\t{event}\t{value}", t.as_millis()).unwrap();
    }
    fn image(&mut self, event: &str, frame: &RgbaImage) {
        self.record(event, self.frames.len());
        self.frames.push(frame.clone());
    }
    fn export(self) -> Result<()> {
        let dest = std::path::Path::new("target/navigation-lab/replay");
        std::fs::create_dir_all(dest)?;
        for (i, im) in self.frames.iter().enumerate() {
            im.save(dest.join(format!("{i:03}.png")))?;
        }
        std::fs::write(dest.join("events.tsv"), self.timeline)?;
        Ok(())
    }
}
impl Bridge {
    fn read(&mut self) -> Result<RgbaImage> {
        self.child.stdin.as_mut().unwrap().write_all(&[0])?;
        let mut b = RgbaImage::new(648, 472);
        self.child.stdout.as_mut().unwrap().read_exact(b.as_mut())?;
        for pixel in b.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        Ok(b)
    }
    fn save_frame(&self, b: &RgbaImage, name: &str) -> Result<()> {
        if self.save {
            std::fs::create_dir_all("target/navigation-lab")?;
            b.save(format!(
                "target/navigation-lab/{}-{name}.png",
                self.level + 1
            ))?;
        }
        Ok(())
    }
    pub fn frame(&mut self, r: Option<Rect>) -> Result<RgbaImage> {
        ensure!(!self.collected, "map capture after collect");
        self.reads += 1;
        let b = self
            .read()
            .inspect_err(|_| self.cancel.store(true, Ordering::Release))?;
        if let Some(replay) = &mut self.replay {
            replay.image("map", &b);
        }
        if self.reads == 3 {
            self.save_frame(&b, "start")?;
        }
        if let Some([x, y, w, h]) = r {
            Ok(image::imageops::crop_imm(&b, x, y, w, h).to_image())
        } else {
            Ok(b)
        }
    }
    pub fn prompt(&mut self) -> Result<RgbaImage> {
        ensure!(self.collected, "full client scan before collection");
        self.scans += 1;
        let b = self.read()?;
        if let Some(replay) = &mut self.replay {
            replay.image("scan", &b);
        }
        if self.scans == 1 {
            self.save_frame(&b, "prompt")?;
        }
        Ok(b)
    }
    fn ack(&mut self, bytes: &[u8]) -> Result<()> {
        self.child.stdin.as_mut().unwrap().write_all(bytes)?;
        let mut answer = [0u8];
        self.child
            .stdout
            .as_mut()
            .unwrap()
            .read_exact(&mut answer)?;
        ensure!(answer == [1], "stage rejected input");
        Ok(())
    }
    pub fn key(&mut self, key: u16, up: bool) -> Result<()> {
        if !up {
            if key == 90 {
                ensure!(!self.collected, "duplicate collect");
                self.collected = true;
            } else if self.collected {
                ensure!(self.scans >= 2, "direction before confirmation");
            }
            self.input.push(key);
        }
        self.ack(&[if up { 2 } else { 1 }, key as u8])?;
        if let Some(replay) = &mut self.replay {
            replay.record(if up { "up" } else { "down" }, key.into());
        }
        // Render progress independently for the viewer. This frame is never
        // returned to the detector and cannot affect its decision.
        if self.replay.is_some() && self.collected && !up && key != 90 {
            let display = self.read()?;
            if let Some(replay) = &mut self.replay {
                replay.image("display", &display);
            }
        }
        Ok(())
    }
    fn finish(&mut self) -> Result<()> {
        let b = self.read()?;
        self.save_frame(&b, "done")?;
        self.ack(&[3])?;
        ensure!(self.child.wait()?.success(), "stage validation failed");
        if let Some(replay) = self.replay.take() {
            replay.export()?;
        }
        Ok(())
    }
}
impl Drop for Bridge {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.wait();
    }
}

#[test]
#[ignore = "optional offline StageBridge.exe built by minimap-lab/build.ps1"]
fn seven_stages_through_real_controller_and_scheduler() {
    let Some(path) = std::env::var_os("NAV_STAGE") else {
        eprintln!("NAV_STAGE unset, skipping external lab");
        return;
    };
    let _lock = workflow::scheduler::TEST_LOCK.lock();
    let win = HiddenWindow::create(Default::default());
    let binding = Arc::new(WindowBinding::for_hidden_window(win.0, win.0));
    keys::OBSERVER.with_borrow_mut(|slot| *slot = Some(observe));
    let seed = std::env::var("NAV_SEED")
        .ok()
        .and_then(|v| v.parse::<i32>().ok())
        .unwrap_or(101);
    for level in 0..7 {
        let cancel = Arc::new(AtomicBool::default());
        let child = Command::new(&path)
            .arg(level.to_string())
            .arg((seed + level).to_string())
            .creation_flags(0x0800_0000) // CREATE_NO_WINDOW
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let lab = Bridge {
            child,
            cancel: cancel.clone(),
            collected: false,
            scans: 0,
            level,
            reads: 0,
            input: vec![],
            save: std::env::var_os("NAV_WRITE_PREVIEWS").is_some(),
            replay: (level == 6 && std::env::var_os("NAV_REPLAY").is_some()).then(Replay::default),
        };
        SIM.with_borrow_mut(|s| s.lab = Some(lab));
        let (tx, rx) = mpsc::channel();
        let task = Task {
            repeat_count: 0,
            steps: vec![Step::new(Action::Keys {
                value: "F".into(),
                text: false,
                interval_ms: 0,
            })],
            ..Default::default()
        };
        let id = task.id;
        let tasks = Tasks {
            book: Default::default(),
            commands: tx.clone(),
        };
        tasks.book.write().tasks.push(task);
        let gate = Arc::new(OutputGate::default());
        let mut engine = AutomationEngine::spawn(
            rx,
            tx,
            tasks.book.clone(),
            Default::default(),
            Default::default(),
            Default::default(),
            binding.clone(),
            Default::default(),
            Default::default(),
            Default::default(),
            gate.clone(),
        )
        .unwrap();
        let mut worker = Worker {
            tasks,
            run_id: keys::owner(),
            frames: 0,
            options: Options {
                collect: Some(90),
                follow: Some(id),
                ..Default::default()
            },
            gate: gate.clone(),
            binding: binding.clone(),
            snap: binding.snapshot().unwrap(),
            cancel,
            epoch: 0,
            escape: crate::hook::escape_epoch(),
            state: Default::default(),
            vision: Default::default(),
            roi: None,
            last_preview: None,
            step_px: None,
            target: None,
        };
        let result = worker.run(false);
        engine.join();
        let mut lab = SIM.with_borrow_mut(|s| s.lab.take().unwrap());
        let state = worker.state.lock();
        println!(
            "lab={} seed={} steps={} frames={} scans={} input={:?} result={result:?}",
            level + 1,
            seed + level,
            state.steps,
            lab.reads,
            lab.scans,
            lab.input
        );
        assert!(
            result.is_ok(),
            "{result:?} last={:?} prompt={:?}",
            state.scene,
            state.prompts
        );
        assert!(lab.collected && lab.scans == 2 && state.sent == 4);
        let view = workflow::scheduler::RUNTIME.write().remove(&id).unwrap();
        assert_eq!(view.runs, 1);
        // Relay only actual F messages received by the isolated scheduler HWND.
        for up in [false, true] {
            let msg = win.key_message().unwrap();
            assert_eq!(msg.message, if up { 0x101 } else { 0x100 });
            assert_eq!(msg.wParam.0, 70);
            lab.key(msg.wParam.0 as u16, up).unwrap();
        }
        assert!(win.key_message().is_none() && !keys::unreleased() && !gate.automatic_paused());
        lab.finish().unwrap();
    }
    keys::OBSERVER.with_borrow_mut(|slot| *slot = None);
    crate::logging::flush_navigation();
}
