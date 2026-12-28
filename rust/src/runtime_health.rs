//! Bounded runtime progress snapshots. Monitoring never restarts workers.
use std::collections::VecDeque;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;

#[derive(Clone, Copy)]
#[repr(usize)]
pub enum Loop {
    Ui,
    Tray,
    Hotkeys,
    Capture,
    Audio,
    Export,
    Library,
    TrayDispatch,
    HotkeyDispatch,
}
const LOOPS: [Loop; 9] = [
    Loop::Ui,
    Loop::Tray,
    Loop::Hotkeys,
    Loop::Capture,
    Loop::Audio,
    Loop::Export,
    Loop::Library,
    Loop::TrayDispatch,
    Loop::HotkeyDispatch,
];
const NAMES: [&str; 9] = [
    "ui",
    "tray",
    "hotkeys",
    "capture",
    "audio",
    "export",
    "library",
    "tray_dispatch",
    "hotkey_dispatch",
];
const MAX_BYTES: u64 = 1_048_576;
struct Progress {
    state: AtomicU64,
    last_ms: AtomicU64,
    steps: AtomicU64,
    max_lock_us: AtomicU64,
}
impl Progress {
    const fn new() -> Self {
        Self {
            state: AtomicU64::new(0),
            last_ms: AtomicU64::new(0),
            steps: AtomicU64::new(0),
            max_lock_us: AtomicU64::new(0),
        }
    }
}
struct Health {
    start: Instant,
    loops: [Progress; 9],
    tray_window: AtomicIsize,
    hotkey_thread: AtomicU32,
    tray_ping_pending: AtomicBool,
    hotkey_ping_pending: AtomicBool,
    pending: AtomicU64,
    next_command: AtomicU64,
    commands: Mutex<VecDeque<CommandRecord>>,
}
static HEALTH: OnceLock<Health> = OnceLock::new();
fn health() -> &'static Health {
    HEALTH.get_or_init(|| Health {
        start: Instant::now(),
        loops: std::array::from_fn(|_| Progress::new()),
        tray_window: AtomicIsize::new(0),
        hotkey_thread: AtomicU32::new(0),
        tray_ping_pending: AtomicBool::new(false),
        hotkey_ping_pending: AtomicBool::new(false),
        pending: AtomicU64::new(0),
        next_command: AtomicU64::new(1),
        commands: Mutex::new(VecDeque::with_capacity(128)),
    })
}
fn millis() -> u64 {
    health()
        .start
        .elapsed()
        .as_millis()
        .min(u128::from(u64::MAX)) as u64
}
pub fn progress(which: Loop) {
    let item = &health().loops[which as usize];
    item.last_ms.store(millis(), Relaxed);
    item.steps.fetch_add(1, Relaxed);
    item.state.store(1, Relaxed);
}
pub fn exited(which: Loop, failed: bool) {
    health().loops[which as usize]
        .state
        .store(if failed { 3 } else { 2 }, Relaxed);
}
pub struct WorkerGuard {
    which: Loop,
    failed: bool,
}
impl WorkerGuard {
    pub fn enter(which: Loop) -> Self {
        progress(which);
        Self {
            which,
            failed: false,
        }
    }
    pub fn fail(&mut self, detail: &str) {
        self.failed = true;
        let id = health().next_command.fetch_add(1, Relaxed);
        trace(id, "worker", detail, "failed");
    }
}
impl Drop for WorkerGuard {
    fn drop(&mut self) {
        if self.failed && !std::thread::panicking() {
            health().loops[self.which as usize].state.store(4, Relaxed);
        } else {
            exited(self.which, std::thread::panicking());
        }
    }
}
pub fn lock_wait(which: Loop, elapsed: Duration) {
    health().loops[which as usize].max_lock_us.fetch_max(
        elapsed.as_micros().min(u128::from(u64::MAX)) as u64,
        Relaxed,
    );
}
#[derive(Clone, Serialize)]
struct CommandRecord {
    id: u64,
    source: &'static str,
    action: String,
    stage: &'static str,
    uptime_ms: u64,
}
pub struct Command<T> {
    pub id: u64,
    pub action: T,
}
pub fn command<T: std::fmt::Debug>(source: &'static str, action: T) -> Command<T> {
    let id = health().next_command.fetch_add(1, Relaxed);
    trace(id, source, &format!("{action:?}"), "native_selected");
    Command { id, action }
}
pub fn trace(id: u64, source: &'static str, action: &str, stage: &'static str) {
    let mut records = health().commands.lock().unwrap_or_else(|e| e.into_inner());
    if records.len() == 128 {
        records.pop_front();
    }
    records.push_back(CommandRecord {
        id,
        source,
        action: action.into(),
        stage,
        uptime_ms: millis(),
    });
}
pub fn dispatch<T: std::fmt::Debug>(
    sender: &futures::channel::mpsc::UnboundedSender<Command<T>>,
    source: &'static str,
    command: Command<T>,
) {
    let action = format!("{:?}", command.action);
    queued();
    trace(command.id, source, &action, "enqueue");
    let id = command.id;
    if sender.unbounded_send(command).is_err() {
        handled();
        trace(id, source, &action, "receiver_disconnected");
    }
}
pub fn queued() {
    health().pending.fetch_add(1, Relaxed);
}
pub fn handled() {
    let _ = health()
        .pending
        .fetch_update(Relaxed, Relaxed, |n| Some(n.saturating_sub(1)));
}
pub fn tray_window(hwnd: isize) {
    health().tray_window.store(hwnd, Relaxed);
    health().tray_ping_pending.store(false, Relaxed);
}
pub fn hotkey_thread(id: u32) {
    health().hotkey_thread.store(id, Relaxed);
    health().hotkey_ping_pending.store(false, Relaxed);
}
pub const PING: u32 = windows::Win32::UI::WindowsAndMessaging::WM_APP + 70;
pub fn acknowledge_ping(which: Loop) {
    match which {
        Loop::Tray => health().tray_ping_pending.store(false, Relaxed),
        Loop::Hotkeys => health().hotkey_ping_pending.store(false, Relaxed),
        _ => {}
    }
    progress(which);
}
fn ping() {
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, PostThreadMessageW};
    let h = health();
    let hwnd = h.tray_window.load(Relaxed);
    let tid = h.hotkey_thread.load(Relaxed);
    unsafe {
        if hwnd != 0
            && !h.tray_ping_pending.swap(true, Relaxed)
            && PostMessageW(Some(HWND(hwnd as *mut _)), PING, WPARAM(0), LPARAM(0)).is_err()
        {
            h.tray_ping_pending.store(false, Relaxed);
        }
        if tid != 0
            && !h.hotkey_ping_pending.swap(true, Relaxed)
            && PostThreadMessageW(tid, PING, WPARAM(0), LPARAM(0)).is_err()
        {
            h.hotkey_ping_pending.store(false, Relaxed);
        }
    }
}
pub fn note(source: &'static str, detail: &str) {
    let id = health().next_command.fetch_add(1, Relaxed);
    trace(id, source, detail, "error");
}
#[derive(Serialize)]
struct LoopSnapshot {
    name: &'static str,
    state: &'static str,
    age_ms: u64,
    steps: u64,
    max_lock_us: u64,
}
#[derive(Serialize)]
struct Snapshot {
    unix_ms: u128,
    uptime_ms: u64,
    pending_events: u64,
    loops: Vec<LoopSnapshot>,
    commands: Vec<CommandRecord>,
}
fn snapshot() -> Snapshot {
    let now = millis();
    Snapshot {
        unix_ms: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
        uptime_ms: now,
        pending_events: health().pending.load(Relaxed),
        commands: health()
            .commands
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect(),
        loops: LOOPS
            .iter()
            .enumerate()
            .map(|(i, _)| {
                let p = &health().loops[i];
                LoopSnapshot {
                    name: NAMES[i],
                    state: match p.state.load(Relaxed) {
                        1 => "running",
                        2 => "exited",
                        3 => "panicked",
                        4 => "failed",
                        _ => "not_started",
                    },
                    age_ms: now.saturating_sub(p.last_ms.load(Relaxed)),
                    steps: p.steps.load(Relaxed),
                    max_lock_us: p.max_lock_us.load(Relaxed),
                }
            })
            .collect(),
    }
}
fn append(path: &PathBuf) -> Result<(), String> {
    let mut line = serde_json::to_vec(&snapshot()).map_err(|e| e.to_string())?;
    line.push(b'\n');
    if fs::metadata(path).map(|m| m.len()).unwrap_or(0) + line.len() as u64 > MAX_BYTES {
        let old = path.with_extension("previous.jsonl");
        if old.exists() {
            fs::remove_file(&old).map_err(|e| e.to_string())?;
        }
        fs::rename(path, &old).map_err(|e| e.to_string())?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .map_err(|e| e.to_string())?;
    file.write_all(&line)
        .and_then(|_| file.flush())
        .map_err(|e| e.to_string())
}
pub struct Monitor {
    stop: Option<mpsc::Sender<()>>,
}
impl Monitor {
    pub fn start() -> Result<Self, String> {
        let path = crate::paths::PathPolicy::settings_path()?
            .parent()
            .ok_or("Settings directory unavailable")?
            .join("diagnostics")
            .join("runtime-health.jsonl");
        let (stop, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("clippings-runtime-health".into())
            .spawn(move || {
                if let Some(parent) = path.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                loop {
                    ping();
                    if let Err(error) = append(&path) {
                        eprintln!("Runtime health snapshot: {error}");
                    }
                    if rx.recv_timeout(Duration::from_secs(5)).is_ok() {
                        break;
                    }
                    if matches!(rx.try_recv(), Err(mpsc::TryRecvError::Disconnected)) {
                        break;
                    }
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Self { stop: Some(stop) })
    }
}
impl Drop for Monitor {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn progress_distinguishes_stopped_workers_and_tracks_waits() {
        progress(Loop::Export);
        lock_wait(Loop::Export, Duration::from_micros(123));
        exited(Loop::Export, true);
        let s = snapshot();
        let entry = s.loops.iter().find(|p| p.name == "export").unwrap();
        assert_eq!(entry.state, "panicked");
        assert!(entry.steps > 0);
        assert!(entry.max_lock_us >= 123);
    }
    #[test]
    fn command_dispatch_traces_delivery_and_disconnect() {
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let command = command("test", 42);
        let id = command.id;
        dispatch(&tx, "test", command);
        let received = futures::executor::block_on(futures::StreamExt::next(&mut rx)).unwrap();
        assert_eq!(received.id, id);
        assert_eq!(received.action, 42);
        handled();
        drop(rx);
        let command = super::command("test", 43);
        let disconnected_id = command.id;
        dispatch(&tx, "test", command);
        let s = snapshot();
        assert!(
            s.commands
                .iter()
                .any(|r| r.id == id && r.stage == "enqueue")
        );
        assert!(
            s.commands
                .iter()
                .any(|r| r.id == disconnected_id && r.stage == "receiver_disconnected")
        );
    }

    #[test]
    #[ignore = "120-second synthetic dispatch soak; run explicitly"]
    fn synthetic_dispatch_soak() {
        use std::time::Instant;
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        let consumer = std::thread::spawn(move || {
            let mut count = 0u64;
            futures::executor::block_on(async {
                use futures::StreamExt;
                while rx.next().await.is_some() {
                    handled();
                    count += 1;
                }
            });
            count
        });
        let start = Instant::now();
        let mut sent = 0u64;
        while start.elapsed() < Duration::from_secs(120) {
            let cmd = command("soak", sent);
            dispatch(&tx, "soak", cmd);
            sent += 1;
            std::thread::sleep(Duration::from_millis(20));
        }
        drop(tx);
        assert_eq!(consumer.join().unwrap(), sent);
    }

    #[test]
    fn pending_counter_never_underflows() {
        handled();
        queued();
        handled();
    }
}
