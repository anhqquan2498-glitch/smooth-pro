//! Hiding the Windows taskbar, and always being able to bring it back.
//!
//! Before anything is hidden the original state is written to a file. As long as that file
//! exists the taskbar is ours to restore: on exit, by the guard process, or on the next start.
use crate::util::data_dir;
use std::collections::HashMap;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::*;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Threading::{GetCurrentProcessId, WaitForSingleObject, CREATE_NO_WINDOW};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

fn note() -> PathBuf {
    data_dir().join("taskbar.txt")
}

/// Explorer's taskbars. The tray host of this app has the same class name and must not be touched.
pub fn explorer_bars() -> Vec<HWND> {
    let mut out = vec![];
    unsafe {
        for class in [w!("Shell_TrayWnd"), w!("Shell_SecondaryTrayWnd")] {
            let mut after = None;
            while let Ok(h) = FindWindowExW(None, after, class, None) {
                let mut pid = 0;
                GetWindowThreadProcessId(h, Some(&mut pid));
                if pid != GetCurrentProcessId() && crate::util::process_path(pid).is_some_and(|p| p.to_lowercase().ends_with("\\explorer.exe")) {
                    out.push(h);
                }
                after = Some(h);
            }
        }
    }
    out
}

fn data(h: HWND) -> APPBARDATA {
    APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: h, ..Default::default() }
}
fn set_state(state: u32) {
    if let Some(h) = explorer_bars().first() {
        let mut d = data(*h);
        d.lParam = LPARAM(state as isize);
        unsafe { SHAppBarMessage(ABM_SETSTATE, &mut d) };
    }
}

/// Whoever asks Explorer for something waits for its answer, and on some computers that takes very long. So a thread
/// of its own does the asking, one thing after the other, and the interface never stands still for it.
fn ask(what: impl FnOnce() + Send + 'static) {
    type Job = Box<dyn FnOnce() + Send>;
    static ASKER: OnceLock<Sender<Job>> = OnceLock::new();
    let asker = ASKER.get_or_init(|| {
        let (tx, rx) = channel::<Job>();
        crate::util::thread("taskbar", move || rx.into_iter().for_each(|job| job()));
        tx
    });
    let _ = asker.send(Box::new(what));
}
/// Wait until all that was asked so far is done, but not for longer than that.
pub fn finish(time: Duration) -> bool {
    let (tx, rx) = channel();
    ask(move || {
        let _ = tx.send(());
    });
    let since = Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_millis(5)) {
            Ok(()) => return true,
            Err(RecvTimeoutError::Timeout) if since.elapsed() < time => unsafe {
                // Explorer may be waiting for one of our windows itself. This lets them answer, and nothing else.
                let _ = PeekMessageW(&mut MSG::default(), None, 0, 0, PM_NOREMOVE | PM_QS_SENDMESSAGE);
            },
            Err(_) => return false,
        }
    }
}

/// It is being given back, so nobody may hide it again.
static RETURNED: AtomicBool = AtomicBool::new(false);

pub fn hidden() -> bool {
    note().exists()
}
pub fn hide() {
    ask(|| {
        // At sign-in Explorer can appear after us. Do not save a guessed state.
        if explorer_bars().is_empty() {
            return;
        }
        let state = (!hidden()).then(|| unsafe { SHAppBarMessage(ABM_GETSTATE, &mut data(HWND::default())) } as u32);
        if state.is_some_and(|s| smooth_core::store::write_atomic(&note(), s.to_string().as_bytes()).is_err()) {
            return;
        }
        RETURNED.store(false, SeqCst);
        // Out of sight first: that needs no answer.
        cover();
        if state.is_some() {
            set_state(ABS_AUTOHIDE);
            cover();
        }
    });
}
/// Hide what Explorer has shown again.
pub fn cover() {
    if RETURNED.load(SeqCst) || !hidden() {
        return;
    }
    for h in explorer_bars() {
        unsafe {
            if IsWindowVisible(h).as_bool() {
                // Not waiting: if Explorer hangs, the bar must not hang with it.
                let _ = ShowWindowAsync(h, SW_HIDE);
            }
        }
    }
}
/// After Explorer restarted: its new taskbar knows nothing of the old one.
pub fn cover_again() {
    cover();
    ask(|| {
        if !RETURNED.load(SeqCst) && hidden() {
            set_state(ABS_AUTOHIDE);
            cover();
        }
    });
}
/// Put everything back, without waiting for Explorer longer than that. The guard does what is not done by then.
pub fn give_back(time: Duration) {
    ask(restore);
    if !time.is_zero() {
        finish(time);
    }
}
/// Put everything back. Safe to call at any time, from any process, but it waits for Explorer.
pub fn restore() {
    let Ok(t) = std::fs::read_to_string(note()) else { return };
    let bars = explorer_bars();
    if bars.is_empty() {
        // Explorer is not running; it will start with a visible taskbar and the note stays for later.
        return;
    }
    RETURNED.store(true, SeqCst);
    let show = || {
        for h in &bars {
            unsafe {
                let _ = ShowWindowAsync(*h, SW_SHOWNA);
            }
        }
    };
    show();
    set_state(t.trim().parse().unwrap_or(ABS_ALWAYSONTOP));
    // Not before Explorer has answered. If it never does, there still is something for the guard to go by.
    let _ = std::fs::remove_file(note());
    // Another copy that is still running may have hidden it in the meantime.
    show();
}

/// A taskbar that hides itself can come back stuck in view, until the pointer passes over it.
/// Called once things have calmed down after `restore`.
pub fn settle() {
    let stuck = || unsafe {
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        explorer_bars().into_iter().any(|h| {
            let mut r = RECT::default();
            let mut m = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
            let ok = IsWindowVisible(h).as_bool() && GetWindowRect(h, &mut r).is_ok() && GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut m).as_bool();
            let s = m.rcMonitor;
            let inside = (r.right.min(s.right) - r.left.max(s.left)).max(0) * (r.bottom.min(s.bottom) - r.top.max(s.top)).max(0);
            // In use, or meant to be there: not stuck.
            ok && inside * 2 > (r.right - r.left) * (r.bottom - r.top) && !PtInRect(&r, p).as_bool()
        })
    };
    let state = unsafe { SHAppBarMessage(ABM_GETSTATE, &mut data(HWND::default())) } as u32;
    if state & ABS_AUTOHIDE != 0 && !hidden() && stuck() {
        set_state(ABS_ALWAYSONTOP);
        set_state(state);
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Bounds {
    edge: u32,
    rect: RECT,
}
impl Bounds {
    fn new(m: &crate::util::Monitor, top: bool, height: i32) -> Self {
        let y = if top { m.y } else { m.y + m.h - height };
        let rect = RECT { left: m.x, top: y, right: m.x + m.w, bottom: y + height };
        Self { edge: if top { ABE_TOP } else { ABE_BOTTOM }, rect }
    }

    fn reserved(self, work: RECT) -> bool {
        if self.edge == ABE_TOP {
            work.top >= self.rect.bottom
        } else {
            work.bottom <= self.rect.top
        }
    }

    /// The overlay is fixed to the monitor edge. Another appbar may already
    /// reserve part of that space, so only request the part still needed.
    fn fit(self, mut approved: RECT) -> Option<RECT> {
        if self.edge == ABE_TOP {
            approved.bottom = self.rect.bottom;
        } else {
            approved.top = self.rect.top;
        }
        (approved.right > approved.left && approved.bottom > approved.top).then_some(approved)
    }
}

/// Reserves a strip along the screen edge, so maximised windows do not go under the bar.
struct PendingStrip {
    hwnd: isize,
    message: u32,
    register: bool,
    bounds: Bounds,
    due: Instant,
    flag: Arc<AtomicBool>,
}

#[derive(Default)]
struct StripBatch {
    pending: HashMap<isize, PendingStrip>,
    scheduled: bool,
}

impl StripBatch {
    fn enqueue(&mut self, mut item: PendingStrip) -> bool {
        if let Some(prev) = self.pending.remove(&item.hwnd) {
            item.register |= prev.register;
            prev.flag.store(false, SeqCst);
        }
        self.pending.insert(item.hwnd, item);
        if self.scheduled {
            false
        } else {
            self.scheduled = true;
            true
        }
    }
}

fn strip_batch() -> &'static (Mutex<StripBatch>, Condvar) {
    static STRIP_BATCH: OnceLock<(Mutex<StripBatch>, Condvar)> = OnceLock::new();
    STRIP_BATCH.get_or_init(|| (Mutex::new(StripBatch::default()), Condvar::new()))
}

fn flush_strips() {
    let (lock, cvar) = strip_batch();
    loop {
        let mut drained = Vec::new();
        {
            let mut batch = match lock.lock() {
                Ok(b) => b,
                Err(_) => return,
            };
            let now = Instant::now();
            let Some(earliest) = batch.pending.values().map(|p| p.due).min() else {
                batch.scheduled = false;
                return;
            };
            if earliest > now {
                let _ = cvar.wait_timeout(batch, earliest - now);
                continue;
            }
            let cutoff = now + Duration::from_millis(30);
            let keys: Vec<isize> = batch.pending.iter().filter(|(_, p)| p.due <= cutoff).map(|(&k, _)| k).collect();
            for key in keys {
                if let Some(item) = batch.pending.remove(&key) {
                    drained.push(item);
                }
            }
        }
        let mut strips = Vec::new();
        let mut active_flags = Vec::new();
        for item in drained {
            if item.register {
                let mut d = data(crate::util::hwnd(item.hwnd));
                d.uCallbackMessage = item.message;
                unsafe { SHAppBarMessage(ABM_NEW, &mut d) };
            }
            if item.flag.load(SeqCst) {
                let r = item.bounds.rect;
                strips.push([item.hwnd as i64, item.bounds.edge as i64, r.left as i64, r.top as i64, r.right as i64, r.bottom as i64]);
                active_flags.push(item.flag);
            }
        }
        if !strips.is_empty() {
            crate::diag_log!("strip", "placing {} strip(s) in one helper", strips.len());
            send_out_batch(&strips);
        }
        for flag in active_flags {
            flag.store(false, SeqCst);
        }
    }
}

pub struct Strip {
    hwnd: isize,
    message: u32,
    wanted: Option<Bounds>,
    pending: Arc<AtomicBool>,
    check_at: Option<Instant>,
    retries: usize,
}
impl Strip {
    pub fn new(hwnd: isize, message: u32) -> Strip {
        Strip { hwnd, message, wanted: None, pending: Arc::default(), check_at: None, retries: 0 }
    }
    pub fn set(&mut self, m: &crate::util::Monitor, top: bool, height: i32) {
        let wanted = Bounds::new(m, top, height);
        if self.wanted == Some(wanted) {
            return;
        }
        self.retries = 0;
        let first = self.wanted.replace(wanted).is_none();
        let delay = if first { Duration::from_millis(25) } else { Duration::from_millis(120) };
        self.place(wanted, first, delay);
    }

    pub fn check(&mut self, m: &crate::util::Monitor) -> bool {
        let Some(wanted) = self.wanted else { return false };
        if self.pending.load(SeqCst) || self.check_at.is_some_and(|t| t > Instant::now()) {
            return false;
        }
        let screen = RECT { left: m.x, top: m.y, right: m.x + m.w, bottom: m.y + m.h };
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !unsafe { GetMonitorInfoW(HMONITOR(m.id as _), &mut info) }.as_bool() || info.rcMonitor != screen {
            return false;
        }
        if wanted.reserved(info.rcWork) {
            self.retries = 0;
            return self.check_at.take().is_some();
        }
        self.retries = (self.retries + 1).min(3);
        self.place(wanted, true, Duration::from_millis(50));
        false
    }

    fn place(&mut self, wanted: Bounds, register: bool, delay: Duration) {
        self.pending.store(false, SeqCst);
        self.pending = Arc::new(AtomicBool::new(true));
        self.check_at = Some(Instant::now() + Duration::from_millis([500, 1500, 5000, 15000][self.retries]));
        let item = PendingStrip { hwnd: self.hwnd, message: self.message, register, bounds: wanted, due: Instant::now() + delay, flag: self.pending.clone() };
        let (lock, cvar) = strip_batch();
        let schedule = match lock.lock() {
            Ok(mut batch) => batch.enqueue(item),
            Err(_) => false,
        };
        cvar.notify_all();
        if schedule {
            ask(flush_strips);
        }
    }
}
impl Drop for Strip {
    fn drop(&mut self) {
        self.pending.store(false, SeqCst);
        let (lock, cvar) = strip_batch();
        if let Ok(mut batch) = lock.lock() {
            batch.pending.remove(&self.hwnd);
        }
        cvar.notify_all();
        let h = self.hwnd;
        ask(move || {
            unsafe { SHAppBarMessage(ABM_REMOVE, &mut data(crate::util::hwnd(h))) };
        });
    }
}

pub const PLACE: &str = "--strip";

fn send_out_batch(strips: &[[i64; 6]]) {
    let Ok(exe) = std::env::current_exe() else { return };
    let mut cmd = Command::new(exe);
    cmd.arg(PLACE);
    for strip in strips {
        cmd.args(strip.map(|n| n.to_string()));
    }
    let Ok(mut child) = cmd.creation_flags(CREATE_NO_WINDOW.0).spawn() else { return };
    let waited = unsafe { WaitForSingleObject(HANDLE(child.as_raw_handle()), 3000) };
    if waited == WAIT_TIMEOUT {
        crate::diag_log!("strip", "helper timed out placing {} strip(s)", strips.len());
        let _ = child.kill();
    }
    let _ = child.wait();
}

fn parse_strip_batch(args: &[String]) -> Vec<(isize, Bounds)> {
    if args.is_empty() || !args.len().is_multiple_of(6) {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(args.len() / 6);
    for chunk in args.as_chunks::<6>().0 {
        let (Ok(h), Ok(edge)) = (chunk[0].parse::<isize>(), chunk[1].parse::<u32>()) else { continue };
        let (Ok(left), Ok(top), Ok(right), Ok(bottom)) = (chunk[2].parse(), chunk[3].parse(), chunk[4].parse(), chunk[5].parse()) else { continue };
        if h == 0 || !matches!(edge, ABE_TOP | ABE_BOTTOM) || left >= right || top >= bottom {
            continue;
        }
        out.push((h, Bounds { edge, rect: RECT { left, top, right, bottom } }));
    }
    out
}

pub fn place(args: &[String]) {
    for (h, wanted) in parse_strip_batch(args) {
        let mut d = data(crate::util::hwnd(h));
        d.uEdge = wanted.edge;
        d.rc = wanted.rect;
        if unsafe { SHAppBarMessage(ABM_QUERYPOS, &mut d) } == 0 {
            continue;
        }
        let Some(rect) = wanted.fit(d.rc) else { continue };
        d.rc = rect;
        unsafe { SHAppBarMessage(ABM_SETPOS, &mut d) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn strip_uses_physical_bounds_on_each_monitor_and_detects_lost_space() {
        let m = crate::util::Monitor { id: 1, x: -1920, y: -360, w: 1920, h: 1080, scale: 1.5, name: String::new(), primary: false };
        let screen = RECT { left: -1920, top: -360, right: 0, bottom: 720 };
        let top = Bounds::new(&m, true, 68);
        let bottom = Bounds::new(&m, false, 68);
        assert_eq!(top.rect, RECT { bottom: -292, ..screen });
        assert_eq!(bottom.rect, RECT { top: 652, ..screen });
        for bounds in [top, bottom] {
            assert!(!bounds.reserved(screen));
            assert_eq!(bounds.fit(screen), Some(bounds.rect));
        }
        let work = RECT { top: -292, bottom: 652, ..screen };
        assert!(top.reserved(work) && bottom.reserved(work));
        assert!(!top.reserved(RECT { top: -293, ..work }));
        assert!(!bottom.reserved(RECT { bottom: 653, ..work }));
        assert!(bottom.reserved(RECT { bottom: 640, ..work }));
        assert_eq!(top.fit(work), None);
        assert_eq!(bottom.fit(work), None);
        let partial = RECT { top: -358, bottom: 718, ..screen };
        assert_eq!(top.fit(partial), Some(RECT { bottom: -292, ..partial }));
        assert_eq!(bottom.fit(partial), Some(RECT { top: 652, ..partial }));
    }

    #[test]
    fn nobody_waits_for_an_explorer_that_does_not_answer() {
        let (tx, rx) = channel::<()>();
        let (done, order) = channel();
        let first = done.clone();
        ask(move || {
            let _ = rx.recv();
            let _ = first.send(1);
        });
        ask(move || {
            let _ = done.send(2);
        });
        assert!(!finish(Duration::from_millis(30)), "it is still busy, and we go on");
        drop(tx);
        assert!(finish(Duration::from_secs(5)));
        assert_eq!(order.iter().collect::<Vec<_>>(), [1, 2]);
    }

    #[test]
    fn parse_strip_batch_handles_multi_monitor_and_rejects_invalid() {
        let valid: Vec<String> = [
            "10", "3", "0", "1040", "1920", "1080",
            "20", "1", "-1920", "0", "0", "40",
            "0", "3", "0", "1040", "1920", "1080",
            "30", "9", "0", "1040", "1920", "1080",
            "40", "3", "100", "1040", "50", "1080",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let parsed = parse_strip_batch(&valid);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0], (10, Bounds { edge: ABE_BOTTOM, rect: RECT { left: 0, top: 1040, right: 1920, bottom: 1080 } }));
        assert_eq!(parsed[1], (20, Bounds { edge: ABE_TOP, rect: RECT { left: -1920, top: 0, right: 0, bottom: 40 } }));
        assert!(parse_strip_batch(&[]).is_empty());
        assert!(parse_strip_batch(&valid[..5]).is_empty());
    }

    #[test]
    fn strip_batch_coalesces_updates_and_preserves_register() {
        let mut batch = StripBatch::default();
        let flag1 = Arc::new(AtomicBool::new(true));
        let flag2 = Arc::new(AtomicBool::new(true));
        let now = Instant::now();
        let b1 = Bounds { edge: ABE_BOTTOM, rect: RECT { left: 0, top: 1040, right: 1920, bottom: 1080 } };
        let b2 = Bounds { edge: ABE_BOTTOM, rect: RECT { left: 0, top: 1020, right: 1920, bottom: 1080 } };
        assert!(batch.enqueue(PendingStrip { hwnd: 1, message: 100, register: true, bounds: b1, due: now, flag: flag1.clone() }));
        assert!(!batch.enqueue(PendingStrip { hwnd: 1, message: 100, register: false, bounds: b2, due: now, flag: flag2.clone() }));
        assert!(!flag1.load(SeqCst));
        assert!(flag2.load(SeqCst));
        assert_eq!(batch.pending.len(), 1);
        let item = batch.pending.get(&1).unwrap();
        assert!(item.register);
        assert_eq!(item.bounds, b2);
    }
}
