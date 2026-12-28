use serde::Serialize;
use std::collections::{HashMap, VecDeque};
#[cfg(windows)]
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const WINDOW_SECS: f64 = 1.0;
const STALE_SECS: f64 = 1.5;
const MAX_FPS: f64 = 1000.0;
const MAX_SAMPLES: usize = 1024;
const MAX_CHAINS: usize = 64;

const STATUS_IDLE: u8 = 0;
const STATUS_RUNNING: u8 = 1;
const STATUS_PERMISSION_DENIED: u8 = 2;
const STATUS_ERROR: u8 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum FpsStatus {
    Idle,
    Running,
    PermissionDenied,
    Error,
}

#[derive(Clone, Copy, Eq, PartialEq, Hash)]
struct Chain {
    pid: u32,
    swap: u64,
}

struct Bridge {
    frames: Mutex<HashMap<Chain, VecDeque<i64>>>,
    freq: AtomicI64,
    running: AtomicBool,
    status: AtomicU8,
    last_fg_pid: AtomicU32,
}

struct FlusherSignal {
    lock: Mutex<bool>,
    cv: Condvar,
}

impl FlusherSignal {
    fn signal_stop(&self) {
        let mut guard = crate::winutil::lock_unpoison(&self.lock);
        *guard = true;
        self.cv.notify_all();
    }
}

pub struct Meter {
    bridge: Arc<Bridge>,
    active: bool,
    signal: Option<Arc<FlusherSignal>>,
    threads: Vec<JoinHandle<()>>,
}

pub fn invalidate_pid_cache() {
    #[cfg(windows)]
    unsafe {
        fps_invalidate_pid_cache();
    }
}

impl Meter {
    pub fn new() -> Self {
        Self {
            bridge: Arc::new(Bridge {
                frames: Mutex::new(HashMap::new()),
                freq: AtomicI64::new(0),
                running: AtomicBool::new(false),
                status: AtomicU8::new(STATUS_IDLE),
                last_fg_pid: AtomicU32::new(0),
            }),
            active: false,
            signal: None,
            threads: Vec::new(),
        }
    }

    pub fn set_active(&mut self, active: bool) {
        if active == self.active {
            return;
        }
        if active {
            self.start_inner();
        } else {
            self.stop();
        }
    }

    pub fn status(&self) -> FpsStatus {
        match self.bridge.status.load(Ordering::Acquire) {
            STATUS_RUNNING => FpsStatus::Running,
            STATUS_PERMISSION_DENIED => FpsStatus::PermissionDenied,
            STATUS_ERROR => FpsStatus::Error,
            _ => FpsStatus::Idle,
        }
    }

    #[cfg(windows)]
    fn start_inner(&mut self) {
        self.bridge.running.store(false, Ordering::Release);
        self.bridge.status.store(STATUS_IDLE, Ordering::Release);
        self.bridge.last_fg_pid.store(0, Ordering::Release);
        if let Ok(mut frames) = self.bridge.frames.lock() {
            frames.clear();
        }
        let signal = Arc::new(FlusherSignal {
            lock: Mutex::new(false),
            cv: Condvar::new(),
        });
        let raw = Arc::as_ptr(&self.bridge) as usize;
        let held = Arc::clone(&self.bridge);
        let etw_sig = Arc::clone(&signal);
        let etw = thread::Builder::new()
            .name("meng-fps-etw".into())
            .spawn(move || {
                let rc = unsafe { fps_run(on_ready, on_present, raw as *mut c_void) };
                held.running.store(false, Ordering::Release);
                match rc {
                    0 => {
                        if held.status.load(Ordering::Acquire) == STATUS_RUNNING {
                            held.status.store(STATUS_IDLE, Ordering::Release);
                        }
                    }
                    2 => {
                        held.status
                            .store(STATUS_PERMISSION_DENIED, Ordering::Release);
                    }
                    _ => {
                        held.status.store(STATUS_ERROR, Ordering::Release);
                    }
                }
                etw_sig.signal_stop();
            })
            .ok();
        let sig = Arc::clone(&signal);
        let flusher = thread::Builder::new()
            .name("meng-fps-flush".into())
            .spawn(move || {
                let Ok(mut guard) = sig.lock.lock() else {
                    return;
                };
                loop {
                    if *guard {
                        break;
                    }
                    let (next_guard, _) = match sig
                        .cv
                        .wait_timeout(guard, Duration::from_millis(200))
                    {
                        Ok(pair) => pair,
                        Err(_) => break,
                    };
                    guard = next_guard;
                    if *guard {
                        break;
                    }
                    drop(guard);
                    unsafe { fps_flush() };
                    guard = match sig.lock.lock() {
                        Ok(g) => g,
                        Err(_) => break,
                    };
                }
            })
            .ok();
        self.signal = Some(signal);
        self.threads.clear();
        if let Some(t) = etw {
            self.threads.push(t);
        }
        if let Some(t) = flusher {
            self.threads.push(t);
        }
        self.active = true;
    }

    #[cfg(not(windows))]
    fn start_inner(&mut self) {
        self.active = true;
    }

    pub fn stop(&mut self) {
        if !self.active && self.threads.is_empty() {
            return;
        }
        self.active = false;
        self.bridge.running.store(false, Ordering::Release);
        self.bridge.status.store(STATUS_IDLE, Ordering::Release);
        self.bridge.last_fg_pid.store(0, Ordering::Release);
        if let Some(sig) = self.signal.take() {
            sig.signal_stop();
        }
        #[cfg(windows)]
        unsafe {
            fps_stop();
        }
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
        if let Ok(mut frames) = self.bridge.frames.lock() {
            frames.clear();
        }
    }

    pub fn frames_per_sec(&self) -> Option<f64> {
        if !self.active || !self.bridge.running.load(Ordering::Acquire) {
            return None;
        }
        Some(best_fps(&self.bridge))
    }
}

impl Drop for Meter {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(windows)]
fn qpc_now() -> Option<i64> {
    let mut now = 0i64;
    let ok = unsafe { QueryPerformanceCounter(&mut now) };
    (ok != 0).then_some(now)
}

#[cfg(not(windows))]
fn qpc_now() -> Option<i64> {
    None
}

#[cfg(windows)]
fn qpc_freq() -> i64 {
    let mut freq = 0i64;
    if unsafe { QueryPerformanceFrequency(&mut freq) } != 0 {
        freq
    } else {
        0
    }
}

#[cfg(windows)]
fn active_target_fg_pid(bridge: &Bridge) -> Option<u32> {
    let raw = unsafe { fps_foreground_pid() };
    if raw != 0 {
        bridge.last_fg_pid.store(raw, Ordering::Relaxed);
        Some(raw)
    } else {
        let prev = bridge.last_fg_pid.load(Ordering::Relaxed);
        (prev != 0).then_some(prev)
    }
}

#[cfg(not(windows))]
fn active_target_fg_pid(_bridge: &Bridge) -> Option<u32> {
    None
}

#[cfg(windows)]
fn pid_matches_fg(pid: u32, fg_pid: u32) -> bool {
    unsafe { fps_is_same_or_descendant(pid, fg_pid) != 0 }
}

#[cfg(not(windows))]
fn pid_matches_fg(pid: u32, fg_pid: u32) -> bool {
    pid == fg_pid
}

fn best_fps(bridge: &Bridge) -> f64 {
    let freq = bridge.freq.load(Ordering::Acquire);
    if freq <= 0 {
        return 0.0;
    }
    let Some(now) = qpc_now() else {
        return 0.0;
    };
    let fg_pid = active_target_fg_pid(bridge);
    let Ok(mut frames) = bridge.frames.lock() else {
        return 0.0;
    };
    compute_best_fps(&mut frames, now, freq, fg_pid, pid_matches_fg)
}

fn compute_best_fps<F>(
    frames: &mut HashMap<Chain, VecDeque<i64>>,
    now: i64,
    freq: i64,
    target_fg_pid: Option<u32>,
    mut belongs_to_fg: F,
) -> f64
where
    F: FnMut(u32, u32) -> bool,
{
    let window = (WINDOW_SECS * freq as f64) as i64;
    let stale = (STALE_SECS * freq as f64) as i64;
    let mut fg_max_fps = 0.0_f64;
    let mut global_max_fps = 0.0_f64;
    frames.retain(|chain, times| {
        while times.front().is_some_and(|t| now - *t > stale + window) {
            times.pop_front();
        }
        if times.is_empty() {
            return false;
        }
        let fps = fps_of(times, now, freq, window, stale);
        if fps > 0.0 && fps <= MAX_FPS {
            if fps > global_max_fps {
                global_max_fps = fps;
            }
            if target_fg_pid.is_some_and(|fg| belongs_to_fg(chain.pid, fg)) && fps > fg_max_fps {
                fg_max_fps = fps;
            }
        }
        true
    });
    if fg_max_fps > 0.0 {
        fg_max_fps
    } else {
        global_max_fps
    }
}

fn fps_of(times: &VecDeque<i64>, now: i64, freq: i64, window: i64, stale: i64) -> f64 {
    let Some(&newest) = times.back() else {
        return 0.0;
    };
    if now - newest > stale {
        return 0.0;
    }
    let cutoff = newest - window;
    let mut oldest = newest;
    let mut count = 0u32;
    for &t in times.iter().rev() {
        if t < cutoff {
            break;
        }
        oldest = t;
        count += 1;
    }
    if count < 2 {
        return 0.0;
    }
    let elapsed = (newest - oldest) as f64 / freq as f64;
    if elapsed <= 0.0 {
        return 0.0;
    }
    (count - 1) as f64 / elapsed
}

#[cfg(windows)]
extern "C" fn on_ready(user: *mut c_void) {
    if user.is_null() {
        return;
    }
    let bridge = unsafe { &*(user as *const Bridge) };
    bridge.freq.store(qpc_freq(), Ordering::Release);
    bridge.status.store(STATUS_RUNNING, Ordering::Release);
    bridge.running.store(true, Ordering::Release);
}

#[cfg(windows)]
extern "C" fn on_present(pid: u32, swap: u64, qpc: i64, user: *mut c_void) {
    if user.is_null() || pid == 0 || qpc <= 0 {
        return;
    }
    let bridge = unsafe { &*(user as *const Bridge) };
    let Ok(mut frames) = bridge.frames.lock() else {
        return;
    };
    let key = Chain { pid, swap };
    if !frames.contains_key(&key) && frames.len() >= MAX_CHAINS {
        let freq = bridge.freq.load(Ordering::Acquire);
        if freq > 0 {
            let cutoff = qpc - ((STALE_SECS + WINDOW_SECS) * freq as f64) as i64;
            frames.retain(|_, times| times.back().is_some_and(|&t| t >= cutoff));
        }
        if frames.len() >= MAX_CHAINS {
            return;
        }
    }
    let times = frames.entry(key).or_default();
    if times.back().is_some_and(|last| qpc < *last) {
        times.clear();
    }
    times.push_back(qpc);
    if times.len() > MAX_SAMPLES {
        times.pop_front();
    }
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn QueryPerformanceCounter(value: *mut i64) -> i32;
    fn QueryPerformanceFrequency(value: *mut i64) -> i32;
}

#[cfg(windows)]
extern "C" {
    fn fps_run(
        on_ready: extern "C" fn(*mut c_void),
        on_present: extern "C" fn(u32, u64, i64, *mut c_void),
        user: *mut c_void,
    ) -> i32;
    fn fps_stop();
    fn fps_flush();
    fn fps_invalidate_pid_cache();
    fn fps_foreground_pid() -> u32;
    fn fps_is_same_or_descendant(pid: u32, ancestor_pid: u32) -> i32;
}

#[cfg(test)]
mod tests {
    use super::{compute_best_fps, Chain};
    use std::collections::{HashMap, VecDeque};

    fn synth_chain(now: i64, freq: i64, fps: i64) -> VecDeque<i64> {
        let mut chain = VecDeque::new();
        for i in 0..=fps {
            chain.push_back(now - freq + i * (freq / fps));
        }
        chain
    }

    #[test]
    fn compute_best_fps_picks_highest_valid_and_prunes_stale() {
        let freq = 10_000_000i64;
        let now = 100 * freq;
        let mut frames = HashMap::new();

        frames.insert(Chain { pid: 100, swap: 1 }, synth_chain(now, freq, 60));

        // Outlier > MAX_FPS (2000 FPS) should be ignored
        let mut chain_wild = VecDeque::new();
        chain_wild.push_back(now - freq / 2000);
        chain_wild.push_back(now);
        frames.insert(Chain { pid: 100, swap: 2 }, chain_wild);

        // Stale chain (> 2.5s old) should be pruned
        let mut stale = VecDeque::new();
        stale.push_back(now - 5 * freq);
        stale.push_back(now - 4 * freq);
        frames.insert(Chain { pid: 200, swap: 1 }, stale);

        let best = compute_best_fps(&mut frames, now, freq, None, |p, fg| p == fg);
        assert!((best - 60.0).abs() < 1.0, "got {best}");
        assert!(!frames.contains_key(&Chain { pid: 200, swap: 1 }));
    }

    #[test]
    fn foreground_process_tree_takes_priority_with_global_fallback() {
        let freq = 10_000_000i64;
        let now = 100 * freq;
        let mut frames = HashMap::new();

        // Background browser plays 60 FPS video; foreground game child GPU runs at 30 FPS
        frames.insert(Chain { pid: 100, swap: 1 }, synth_chain(now, freq, 60));
        frames.insert(Chain { pid: 204, swap: 1 }, synth_chain(now, freq, 30));

        // Foreground browser/game parent PID 200 owns child PID 204
        let fg_fps = compute_best_fps(&mut frames, now, freq, Some(200), |pid, fg| {
            pid == fg || (pid == 204 && fg == 200)
        });
        assert!((fg_fps - 30.0).abs() < 1.0, "expected ~30, got {fg_fps}");

        // Foreground app PID 300 has no active swapchain -> falls back to global max (60)
        let fallback_fps = compute_best_fps(&mut frames, now, freq, Some(300), |pid, fg| {
            pid == fg
        });
        assert!(
            (fallback_fps - 60.0).abs() < 1.0,
            "expected ~60 fallback, got {fallback_fps}"
        );
    }
}
