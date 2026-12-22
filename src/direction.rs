//! Only foreground arrows and explicit navigation actions use the Windows input stream.
use crate::window::{BoundWindow, KeyboardTarget};
use anyhow::{ensure, Result};
use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::UI::Input::KeyboardAndMouse::*;

pub const TAG: usize = 0x414b5244;
pub const LEFT: u16 = 37;
pub const UP: u16 = 38;
pub const RIGHT: u16 = 39;
pub const DOWN: u16 = 40;
pub const JUMP: u16 = 67;
pub fn arrow(vk: u16) -> bool {
    (LEFT..=DOWN).contains(&vk)
}
pub fn tap_ms(vk: u16) -> u32 {
    if arrow(vk) {
        55
    } else {
        fastrand::u32(30..=50)
    }
}
pub fn owner() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}
pub static VIRTUAL: AtomicBool = AtomicBool::new(false);
fn recipient(b: &BoundWindow) -> Option<(isize, u32)> {
    if !b.validate() {
        return None;
    }
    let t = b.keyboard_target(b.foreground_keyboard_focus()?)?;
    Some((t.hwnd.0 as isize, t.thread_id))
}
pub fn focused(b: &BoundWindow) -> bool {
    recipient(b).is_some()
}

#[cfg(test)]
type Observer = fn(u16, bool, bool) -> Result<()>;
#[cfg(test)]
thread_local! {
    // Explicit test observer. No test binary can call native SendInput.
    pub(crate) static OBSERVER: std::cell::RefCell<Option<Observer>> = const {std::cell::RefCell::new(None)};
}
fn system_enabled() -> bool {
    #[cfg(test)]
    {
        OBSERVER.with(|o| o.borrow().is_some())
    }
    #[cfg(not(test))]
    {
        true
    }
}
pub fn action_key(vk: u16) -> bool {
    vk != 27 && !arrow(vk) && crate::config::supported_combo_key(vk)
}
/// Resolve using the target layout once, including for releases after a layout change.
fn packet(vk: u16, thread_id: u32, virtual_key: bool) -> KEYBDINPUT {
    let mapping = crate::input::keyboard_flags(thread_id, vk);
    let scan = ((mapping >> 16) & 0xff) as u16;
    let virtual_key = virtual_key || scan == 0;
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if !virtual_key {
        flags |= KEYEVENTF_SCANCODE;
    }
    if mapping & (1 << 24) != 0 {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    KEYBDINPUT {
        wVk: VIRTUAL_KEY(if virtual_key { vk } else { 0 }),
        wScan: scan,
        dwFlags: flags,
        dwExtraInfo: TAG,
        ..Default::default()
    }
}
fn send(h: &Hold, up: bool) -> Result<()> {
    let vk = h.vk;
    let mut event = h.packet;
    if up {
        event.dwFlags |= KEYEVENTF_KEYUP;
    }
    #[cfg(test)]
    {
        let _ = event;
        OBSERVER.with(|o| match *o.borrow() {
            Some(observe) => observe(vk, up, h.packet.wVk.0 != 0),
            None => anyhow::bail!("离屏测试禁止系统输入"),
        })
    }
    #[cfg(not(test))]
    {
        let input = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: event },
        };
        use windows::Win32::Foundation::{GetLastError, SetLastError, WIN32_ERROR};
        unsafe {
            SetLastError(WIN32_ERROR(0));
        }
        let inserted = unsafe { SendInput(&[input], std::mem::size_of::<INPUT>() as i32) };
        let code = unsafe { GetLastError() }.0;
        ensure!(
            inserted == 1,
            "系统按键失败 VK={vk} up={up} error={code}，请检查前台和权限等级"
        );
        Ok(())
    }
}
struct Hold {
    owner: u64,
    vk: u16,
    target: BoundWindow,
    packet: KEYBDINPUT,
    focus: (isize, u32),
    passed_at_down: u64,
    started: Instant,
    ended: bool,
    interrupted: bool,
    retry: Option<Instant>,
}
static HELD: Mutex<Vec<Hold>> = Mutex::new(Vec::new());

fn trace(h: &Hold, action: &str, detail: &str) {
    crate::logging::navigation("direction", &format!(
        "owner={} root={:x} recipient={:x} vk={} scan={:02x} route={} event={action} elapsed_ms={} {detail}",
        h.owner,h.target.hwnd(),h.focus.0,h.vk,h.packet.wScan,if h.packet.wVk.0 != 0 {"virtual"} else {"scan"},h.started.elapsed().as_millis()));
}
fn emit(h: &Hold, up: bool, action: &str) -> Result<()> {
    let result = send(h, up);
    if let Err(e) = &result {
        trace(h, action, &format!("inserted=0 error={e:#}"));
    } else if action != "repeat" {
        trace(h, action, "inserted=1");
    }
    result
}
fn release(h: &mut Hold, why: &str) -> bool {
    if h.ended {
        return true;
    }
    // Only an independent passed-through down can take over. Our events
    // are excluded from the physical history by the keyboard hook.
    let stamp = crate::release_recovery::passed_input_stamp(h.vk);
    if stamp != h.passed_at_down && stamp & 1 != 0 && (cfg!(test) || crate::hook::key_is_down(h.vk))
    {
        trace(h, why, "handoff=physical");
    } else if !(0..3).any(|_| emit(h, true, why).is_ok()) {
        return false;
    }
    h.ended = true;
    true
}
pub fn sweep(shutdown: bool) {
    HELD.lock().retain_mut(|h| {
        let why = if shutdown {
            "shutdown_up"
        } else if h.retry.is_some() || h.interrupted {
            "retry_up"
        } else if !h.ended && recipient(&h.target) != Some(h.focus) {
            // Even if focus returns before the next sweep, a failed up must
            // be retried. Keep the route for the original owner's final up.
            h.interrupted = true;
            "focus_up"
        } else {
            return true;
        };
        if !h.ended {
            release(h, why);
        }
        // Preserve the original route until the matching owner consumes the up.
        // A scheduler which already returned an error may never call up again.
        if h.retry
            .is_some_and(|at| at.elapsed() >= Duration::from_secs(5))
        {
            if !h.ended {
                trace(h, "release_expired", "failed=true");
            }
            return false;
        }
        true
    });
}
pub fn pending() -> bool {
    HELD.lock().iter().any(|h| !h.ended || h.retry.is_some())
}
pub fn unreleased() -> bool {
    HELD.lock().iter().any(|h| !h.ended)
}
/// Manual chords must stay in the control where the chord started. Pin the
/// original recipient through the last check immediately before the event.
pub(crate) fn chord_down(
    owner: u64,
    b: &BoundWindow,
    vk: u16,
    target: KeyboardTarget,
) -> Result<bool> {
    if !arrow(vk) || !system_enabled() {
        return Ok(false);
    }
    start_hold(
        owner,
        b,
        vk,
        Some((target.hwnd.0 as isize, target.thread_id)),
    )
}

/// A down chooses its route once. A background message cannot turn into a system up.
pub fn down(owner: u64, b: &BoundWindow, vk: u16, require_system: bool) -> Result<bool> {
    if !arrow(vk) {
        if !require_system {
            return Ok(false);
        }
        ensure!(action_key(vk), "不支持的寻路操作键");
    }
    let focus = system_enabled().then(|| recipient(b)).flatten();
    ensure!(!require_system || focus.is_some(), FocusLost);
    start_hold(owner, b, vk, focus)
}
#[derive(Debug)]
pub(crate) struct FocusLost;
impl std::fmt::Display for FocusLost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("目标失去焦点，已松键")
    }
}
impl std::error::Error for FocusLost {}

#[derive(Debug)]
pub(crate) struct InputBusy(pub u16);
impl std::fmt::Display for InputBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("请先松开目标按键及修饰键")
    }
}
impl std::error::Error for InputBusy {}
pub(crate) fn input_busy(vk: u16) -> bool {
    !cfg!(test)
        && [vk, 16, 17, 18, 91, 92]
            .into_iter()
            .any(crate::hook::key_is_down)
}

fn start_hold(owner: u64, b: &BoundWindow, vk: u16, focus: Option<(isize, u32)>) -> Result<bool> {
    let mut holds = HELD.lock();
    holds.retain(|h| !(h.owner == owner && h.vk == vk && h.ended));
    let Some(focus) = focus else {
        return Ok(false);
    };
    ensure!(
        !holds.iter().any(|h| h.vk == vk && !h.ended),
        "目标按键仍在使用"
    );
    let passed_at_down = crate::release_recovery::passed_input_stamp(vk);
    ensure!(!input_busy(vk), InputBusy(vk));
    let h = Hold {
        owner,
        vk,
        target: b.clone(),
        focus,
        passed_at_down,
        packet: packet(vk, focus.1, VIRTUAL.load(Ordering::Acquire)),
        started: Instant::now(),
        ended: false,
        interrupted: false,
        retry: None,
    };
    ensure!(recipient(b) == Some(focus), FocusLost);
    emit(&h, false, "down")?;
    holds.push(h);
    drop(holds);
    crate::release_recovery::wake();
    Ok(true)
}
pub fn repeat(owner: u64, vk: u16) -> Result<bool> {
    if !arrow(vk) {
        return Ok(false);
    }
    let holds = HELD.lock();
    let Some(h) = holds.iter().find(|h| h.owner == owner && h.vk == vk) else {
        return Ok(false);
    };
    ensure!(
        !h.ended && !h.interrupted && h.retry.is_none() && recipient(&h.target) == Some(h.focus),
        "长按期间焦点已变化"
    );
    emit(h, false, "repeat")?;
    Ok(true)
}
pub fn up(owner: u64, vk: u16) -> Result<bool> {
    finish(owner, vk, false)
}

// Navigation must not count an interrupted arrow as part of a completed
// sequence. Ordinary schedulers still consume their matching up normally.
pub fn finish_navigation_key(owner: u64, vk: u16) -> Result<()> {
    ensure!(finish(owner, vk, true)?, "未找到待释放的按键");
    Ok(())
}

fn finish(owner: u64, vk: u16, require_complete: bool) -> Result<bool> {
    let mut holds = HELD.lock();
    let Some(i) = holds.iter().position(|h| h.owner == owner && h.vk == vk) else {
        return Ok(false);
    };
    let h = &mut holds[i];
    let lost_focus = require_complete && (h.interrupted || recipient(&h.target) != Some(h.focus));
    let already_ended = h.ended;
    if !release(h, "up") {
        holds[i].retry.get_or_insert_with(Instant::now);
        anyhow::bail!("系统松键失败，已安排重试");
    }
    // A handoff during a press is the same recoverable input conflict as
    // a key already held at down. Never count it as a completed answer.
    let interrupted = require_complete
        && (already_ended || crate::release_recovery::passed_input_stamp(vk) != h.passed_at_down);
    holds.swap_remove(i);
    ensure!(!lost_focus, FocusLost);
    ensure!(!interrupted, InputBusy(vk));
    Ok(true)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::{tests::HiddenWindow, AutomaticReceiver};
    use crate::window::WindowBinding;
    thread_local! {
        static EVENTS: std::cell::RefCell<Vec<(u16,bool,bool)>> = const { std::cell::RefCell::new(Vec::new()) };
        static FAIL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    fn record(k: u16, up: bool, mode: bool) -> Result<()> {
        ensure!(!(up && FAIL.get()), "simulated release error");
        EVENTS.with_borrow_mut(|v| v.push((k, up, mode)));
        Ok(())
    }
    #[test]
    fn workflow_taps_draw_a_new_duration_per_press() {
        fastrand::seed(731);
        for vk in [0x74, 0x56] {
            let samples = std::array::from_fn::<_, 256, _>(|_| tap_ms(vk));
            assert_eq!(samples.iter().min(), Some(&30));
            assert_eq!(samples.iter().max(), Some(&50));
        }
        for vk in [LEFT, UP, RIGHT, DOWN] {
            assert_eq!(tap_ms(vk), 55);
        }
    }

    #[test]
    fn route_is_owned_and_only_arrows_leave_message_path() {
        let root = HiddenWindow::create(Default::default());
        let child = HiddenWindow::create(root.0);
        let binding = WindowBinding::for_hidden_window(root.0, child.0);
        let snap = binding.snapshot().unwrap();
        let b = snap.target();
        let r = AutomaticReceiver::for_run(b);
        OBSERVER.with_borrow_mut(|o| *o = Some(record));
        for k in [65, JUMP, 90, 0x60, 0x70] {
            assert!((30..=50).contains(&tap_ms(k)));
            r.down(b, k, false).unwrap();
            r.up(b, k).unwrap();
            assert_eq!(child.key_message().unwrap().wParam.0, k as usize);
            assert_eq!(child.key_message().unwrap().wParam.0, k as usize);
        }
        assert!(EVENTS.with_borrow(|v| v.is_empty()));
        for k in [27, 17, 0, 255, u16::MAX] {
            assert!(down(owner(), b, k, true).is_err());
        }
        for k in [JUMP, 90, 32, 0x70, 0x2d] {
            let id = owner();
            assert!(down(id, b, k, true).unwrap());
            assert!(up(id, k).unwrap());
            let events = EVENTS.with_borrow_mut(std::mem::take);
            let mode = events[0].2;
            assert_eq!(events, [(k, false, mode), (k, true, mode)]);
        }
        for k in [LEFT, RIGHT, UP, DOWN] {
            r.down(b, k, false).unwrap();
            assert!(!up(owner(), k).unwrap());
            r.repeat(b, k).unwrap();
            r.up(b, k).unwrap();
            let events = EVENTS.with_borrow_mut(std::mem::take);
            let mode = events[0].2;
            assert_eq!(
                events,
                [(k, false, mode), (k, false, mode), (k, true, mode)]
            );
            assert_eq!(tap_ms(k), 55);
        }
        assert!(child.key_message().is_none());
        let chord = crate::input::ChordReceiver::focused(b).unwrap();
        chord.down(UP).unwrap();
        assert!(chord.repeat(UP).unwrap());
        chord.up(UP).unwrap();
        let events = EVENTS.with_borrow_mut(std::mem::take);
        assert_eq!(
            events.iter().map(|e| (e.0, e.1)).collect::<Vec<_>>(),
            [(UP, false), (UP, false), (UP, true)]
        );
        assert!(child.key_message().is_none());
        let back = BoundWindow::capture_for_test(root.0).unwrap();
        assert!(!down(owner(), &back, RIGHT, false).unwrap());
        assert!(down(owner(), &back, UP, true).is_err());
        let id = owner();
        assert!(down(id, b, LEFT, false).unwrap());
        FAIL.set(true);
        assert!(up(id, LEFT).is_err());
        assert!(down(owner(), b, LEFT, false).is_err());
        FAIL.set(false);
        sweep(false);
        assert!(up(id, LEFT).unwrap());
        assert_eq!(EVENTS.with_borrow_mut(std::mem::take).len(), 2);
        assert!(down(id, b, RIGHT, false).unwrap());
        crate::release_recovery::passed_input(RIGHT, true);
        assert!(up(id, RIGHT).unwrap());
        crate::release_recovery::passed_input(RIGHT, false);
        assert_eq!(EVENTS.with_borrow_mut(std::mem::take).len(), 1);
        // A stale history bit is not evidence of a new physical takeover.
        crate::release_recovery::passed_input(RIGHT, true);
        assert!(down(id, b, RIGHT, true).unwrap());
        finish_navigation_key(id, RIGHT).unwrap();
        crate::release_recovery::passed_input(RIGHT, false);
        assert_eq!(EVENTS.with_borrow_mut(std::mem::take).len(), 2);
        assert!(down(id, b, RIGHT, true).unwrap());
        crate::release_recovery::passed_input(RIGHT, true);
        let conflict = finish_navigation_key(id, RIGHT).unwrap_err();
        assert_eq!(conflict.downcast_ref::<InputBusy>().unwrap().0, RIGHT);
        crate::release_recovery::passed_input(RIGHT, false);
        assert_eq!(EVENTS.with_borrow_mut(std::mem::take).len(), 1);
        // Simulate losing focus during a press, then regaining focus while
        // the system is still refusing key-up. Repeats must not resume.
        assert!(down(id, b, LEFT, true).unwrap());
        let original = recipient(b).unwrap();
        let set_focus = |focus| {
            let mut holds = HELD.lock();
            holds.iter_mut().find(|h| h.owner == id).unwrap().focus = focus;
        };
        set_focus((0, 0));
        FAIL.set(true);
        sweep(false);
        set_focus(original);
        assert!(repeat(id, LEFT).is_err());
        FAIL.set(false);
        sweep(false);
        assert!(!unreleased());
        assert!(finish_navigation_key(id, LEFT)
            .unwrap_err()
            .is::<FocusLost>());
        assert_eq!(EVENTS.with_borrow_mut(std::mem::take).len(), 2);
        r.down(b, DOWN, false).unwrap();
        assert!(down(id, b, UP, true).unwrap());
        drop(child);
        sweep(false);
        assert!(r.repeat(b, DOWN).is_err());
        assert!(finish_navigation_key(id, UP).is_err());
        r.up(b, DOWN).unwrap();
        assert_eq!(EVENTS.with_borrow_mut(std::mem::take).len(), 4);
        assert!(!unreleased());
        OBSERVER.with_borrow_mut(|o| *o = None);
    }
    #[test]
    fn packets() {
        for (key, scan) in [(LEFT, 75), (UP, 72), (RIGHT, 77), (DOWN, 80), (JUMP, 46)] {
            for up in [false, true] {
                for mode in [false, true] {
                    let mut k = packet(key, 0, mode);
                    if up {
                        k.dwFlags |= KEYEVENTF_KEYUP;
                    }
                    if arrow(key) {
                        assert_eq!(k.wScan, scan);
                    } else {
                        assert_ne!(k.wScan, 0);
                    }
                    assert_eq!(k.wVk.0, if mode { key } else { 0 });
                    assert_eq!(
                        k.dwFlags.0,
                        u32::from(key != JUMP) + 2 * u32::from(up) + 8 * u32::from(!mode)
                    );
                    assert_eq!(k.dwExtraInfo, TAG);
                }
            }
        }
        for key in 1..255 {
            assert_eq!(arrow(key), [37, 38, 39, 40].contains(&key));
        }
    }
}
