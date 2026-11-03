use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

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
    freq: Mutex<i64>,
    running: AtomicBool,
}

struct RefreshCache {
    at: Instant,
    hz: Option<f64>,
}

pub struct Meter {
    bridge: Arc<Bridge>,
    refresh: Mutex<RefreshCache>,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl Meter {
    pub fn start() -> Self {
        let bridge = Arc::new(Bridge {
            frames: Mutex::new(HashMap::new()),
            freq: Mutex::new(0),
            running: AtomicBool::new(false),
        });
        let stop = Arc::new(AtomicBool::new(false));
        let raw = Arc::as_ptr(&bridge) as usize;
        let held = Arc::clone(&bridge);
        let etw = thread::spawn(move || {
            let _held = held;
            unsafe { fps_run(on_ready, on_present, raw as *mut c_void) };
        });
        let stop_s = Arc::clone(&stop);
        let flusher = thread::spawn(move || {
            while !stop_s.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(200));
                unsafe { fps_flush() };
            }
        });
        Self {
            bridge,
            refresh: Mutex::new(RefreshCache {
                at: Instant::now() - Duration::from_secs(60),
                hz: None,
            }),
            stop,
            threads: vec![etw, flusher],
        }
    }

    pub fn frames_per_sec(&self) -> Option<f64> {
        if !self.bridge.running.load(Ordering::Acquire) {
            return None;
        }
        Some(best_fps(&self.bridge))
    }

    pub fn refresh_hz(&self) -> Option<f64> {
        let mut cache = self.refresh.lock().ok()?;
        if cache.at.elapsed() < Duration::from_secs(5) {
            return cache.hz;
        }
        cache.at = Instant::now();
        cache.hz = read_refresh();
        cache.hz
    }
}

impl Drop for Meter {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        unsafe { fps_stop() };
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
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
    let freq = bridge.freq.lock().ok().map(|g| *g).unwrap_or(0);
    if freq <= 0 {
        return 0.0;
    }
    let Some(now) = qpc_now() else {
        return 0.0;
    };
    let Ok(mut frames) = bridge.frames.lock() else {
        return 0.0;
    };
    let window = (WINDOW_SECS * freq as f64) as i64;
    let stale = (STALE_SECS * freq as f64) as i64;
    let mut by_pid: HashMap<u32, f64> = HashMap::new();
    frames.retain(|chain, times| {
        while times.front().is_some_and(|t| now - *t > stale + window) {
            times.pop_front();
        }
        if times.is_empty() {
            return false;
        }
        let fps = fps_of(times, now, freq, window, stale);
        if fps > 0.0 {
            let entry = by_pid.entry(chain.pid).or_insert(0.0);
            if fps > *entry {
                *entry = fps;
            }
        }
        true
    });
    by_pid
        .into_values()
        .filter(|fps| *fps > 0.0 && *fps <= MAX_FPS)
        .fold(0.0_f64, f64::max)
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
    if let Ok(mut freq) = bridge.freq.lock() {
        *freq = qpc_freq();
    }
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

fn read_refresh() -> Option<f64> {
    let mut info = [0u8; 292];
    info[..4].copy_from_slice(&292u32.to_ne_bytes());
    let hr = unsafe { DwmGetCompositionTimingInfo(0, info.as_mut_ptr()) };
    if hr < 0 {
        return None;
    }
    let num = u32::from_ne_bytes(info[4..8].try_into().ok()?);
    let den = u32::from_ne_bytes(info[8..12].try_into().ok()?);
    if den == 0 {
        return None;
    }
    let hz = num as f64 / den as f64;
    (30.0..=1000.0).contains(&hz).then_some(hz)
}

#[link(name = "kernel32")]
extern "system" {
    fn QueryPerformanceCounter(value: *mut i64) -> i32;
    fn QueryPerformanceFrequency(value: *mut i64) -> i32;
}

#[link(name = "dwmapi")]
extern "system" {
    fn DwmGetCompositionTimingInfo(hwnd: isize, info: *mut u8) -> i32;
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
