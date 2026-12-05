use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const WINDOW_SECS: f64 = 1.0;
const STALE_SECS: f64 = 1.5;
const MAX_FPS: f64 = 1000.0;
const MAX_SAMPLES: usize = 1024;

#[derive(Clone, Copy, Eq, PartialEq, Hash)]
struct Chain {
    pid: u32,
    swap: u64,
}

struct Bridge {
    frames: Mutex<HashMap<Chain, VecDeque<i64>>>,
    freq: AtomicI64,
    running: AtomicBool,
}

struct FlusherSignal {
    lock: Mutex<bool>,
    cv: Condvar,
}

pub struct Meter {
    bridge: Arc<Bridge>,
    active: bool,
    signal: Option<Arc<FlusherSignal>>,
    threads: Vec<JoinHandle<()>>,
}

impl Meter {
    pub fn new() -> Self {
        Self {
            bridge: Arc::new(Bridge {
                frames: Mutex::new(HashMap::new()),
                freq: AtomicI64::new(0),
                running: AtomicBool::new(false),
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

    fn start_inner(&mut self) {
        self.bridge.running.store(false, Ordering::Release);
        if let Ok(mut frames) = self.bridge.frames.lock() {
            frames.clear();
        }
        let signal = Arc::new(FlusherSignal {
            lock: Mutex::new(false),
            cv: Condvar::new(),
        });
        let raw = Arc::as_ptr(&self.bridge) as usize;
        let held = Arc::clone(&self.bridge);
        let etw = thread::Builder::new()
            .name("meng-fps-etw".into())
            .spawn(move || {
                let _held = held;
                unsafe { fps_run(on_ready, on_present, raw as *mut c_void) };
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

    pub fn stop(&mut self) {
        if !self.active && self.threads.is_empty() {
            return;
        }
        self.active = false;
        self.bridge.running.store(false, Ordering::Release);
        if let Some(sig) = self.signal.take() {
            if let Ok(mut guard) = sig.lock.lock() {
                *guard = true;
                sig.cv.notify_all();
            }
        }
        unsafe { fps_stop() };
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

fn qpc_now() -> Option<i64> {
    let mut now = 0i64;
    let ok = unsafe { QueryPerformanceCounter(&mut now) };
    (ok != 0).then_some(now)
}

fn qpc_freq() -> i64 {
    let mut freq = 0i64;
    if unsafe { QueryPerformanceFrequency(&mut freq) } != 0 {
        freq
    } else {
        0
    }
}

fn best_fps(bridge: &Bridge) -> f64 {
    let freq = bridge.freq.load(Ordering::Acquire);
    if freq <= 0 {
        return 0.0;
    }
    let Some(now) = qpc_now() else {
        return 0.0;
    };
    let Ok(mut frames) = bridge.frames.lock() else {
        return 0.0;
    };
    compute_best_fps(&mut frames, now, freq)
}

fn compute_best_fps(frames: &mut HashMap<Chain, VecDeque<i64>>, now: i64, freq: i64) -> f64 {
    let window = (WINDOW_SECS * freq as f64) as i64;
    let stale = (STALE_SECS * freq as f64) as i64;
    let mut max_fps = 0.0_f64;
    frames.retain(|_, times| {
        while times.front().is_some_and(|t| now - *t > stale + window) {
            times.pop_front();
        }
        if times.is_empty() {
            return false;
        }
        let fps = fps_of(times, now, freq, window, stale);
        if fps > max_fps && fps <= MAX_FPS {
            max_fps = fps;
        }
        true
    });
    max_fps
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

extern "C" fn on_ready(user: *mut c_void) {
    if user.is_null() {
        return;
    }
    let bridge = unsafe { &*(user as *const Bridge) };
    bridge.freq.store(qpc_freq(), Ordering::Release);
    bridge.running.store(true, Ordering::Release);
}

extern "C" fn on_present(pid: u32, swap: u64, qpc: i64, user: *mut c_void) {
    if user.is_null() || pid == 0 || qpc <= 0 {
        return;
    }
    let bridge = unsafe { &*(user as *const Bridge) };
    let Ok(mut frames) = bridge.frames.lock() else {
        return;
    };
    let times = frames.entry(Chain { pid, swap }).or_default();
    if times.back().is_some_and(|last| qpc < *last) {
        times.clear();
    }
    times.push_back(qpc);
    if times.len() > MAX_SAMPLES {
        times.pop_front();
    }
}

#[link(name = "kernel32")]
extern "system" {
    fn QueryPerformanceCounter(value: *mut i64) -> i32;
    fn QueryPerformanceFrequency(value: *mut i64) -> i32;
}

extern "C" {
    fn fps_run(
        on_ready: extern "C" fn(*mut c_void),
        on_present: extern "C" fn(u32, u64, i64, *mut c_void),
        user: *mut c_void,
    ) -> i32;
    fn fps_stop();
    fn fps_flush();
}

#[cfg(test)]
mod tests {
    use super::{compute_best_fps, Chain};
    use std::collections::{HashMap, VecDeque};

    #[test]
    fn compute_best_fps_picks_highest_valid_and_prunes_stale() {
        let freq = 10_000_000i64;
        let now = 100 * freq;
        let mut frames = HashMap::new();

        // 60 FPS swapchain
        let mut chain60 = VecDeque::new();
        for i in 0..=60 {
            chain60.push_back(now - freq + i * (freq / 60));
        }
        frames.insert(Chain { pid: 100, swap: 1 }, chain60);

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

        let best = compute_best_fps(&mut frames, now, freq);
        assert!((best - 60.0).abs() < 1.0, "got {best}");
        assert!(!frames.contains_key(&Chain { pid: 200, swap: 1 }));
    }
}
