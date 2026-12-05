use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, Once, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

const SAMPLE_TTL: Duration = Duration::from_millis(900);
const POLL_INTERVAL: Duration = Duration::from_secs(1);
const RETRY_INTERVAL: Duration = Duration::from_secs(30);

static ACTIVE: AtomicBool = AtomicBool::new(false);
static LATEST_BITS: AtomicU64 = AtomicU64::new(f64::NAN.to_bits());

struct Wake {
    lock: Mutex<()>,
    cv: Condvar,
}

static WAKE: OnceLock<Wake> = OnceLock::new();

fn wake() -> &'static Wake {
    WAKE.get_or_init(|| Wake {
        lock: Mutex::new(()),
        cv: Condvar::new(),
    })
}

#[derive(Default)]
struct SamplerState {
    probe: Option<platform::Probe>,
    retry_at: Option<Instant>,
    sampled_at: Option<Instant>,
    celsius: Option<f64>,
}

static SAMPLER: OnceLock<Mutex<SamplerState>> = OnceLock::new();

fn sampler() -> &'static Mutex<SamplerState> {
    SAMPLER.get_or_init(|| Mutex::new(SamplerState::default()))
}

pub fn spawn() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        thread::Builder::new()
            .name("meng-cputemp".into())
            .spawn(|| {
                let w = wake();
                loop {
                    if !ACTIVE.load(Ordering::Acquire) {
                        let Ok(guard) = w.lock.lock() else {
                            thread::sleep(POLL_INTERVAL);
                            continue;
                        };
                        let _guard = w
                            .cv
                            .wait_while(guard, |_| !ACTIVE.load(Ordering::Acquire));
                        continue;
                    }
                    let _ = refresh(SAMPLE_TTL);
                    let Ok(guard) = w.lock.lock() else {
                        thread::sleep(POLL_INTERVAL);
                        continue;
                    };
                    let _ = w.cv.wait_timeout(guard, POLL_INTERVAL);
                }
            })
            .ok();
    });
}

pub fn set_active(active: bool) {
    let prev = ACTIVE.swap(active, Ordering::SeqCst);
    if active != prev {
        if let Ok(_guard) = wake().lock.lock() {
            wake().cv.notify_all();
        }
    }
}

/// Fast, lock-free read of the latest cached CPU temperature.
pub fn celsius() -> Option<f64> {
    let val = f64::from_bits(LATEST_BITS.load(Ordering::Acquire));
    val.is_finite().then_some(val)
}

/// Returns the cached CPU temperature if fresh, or samples PDH on demand.
pub fn sample_now() -> Option<f64> {
    refresh(SAMPLE_TTL)
}

fn rounded(v: Option<f64>) -> Option<i64> {
    v.filter(|x| x.is_finite()).map(|x| x.round() as i64)
}

fn refresh(ttl: Duration) -> Option<f64> {
    let mut state = sampler()
        .lock()
        .unwrap_or_else(|err| err.into_inner());
    if state
        .sampled_at
        .is_some_and(|at| at.elapsed() < ttl)
    {
        return state.celsius;
    }

    if state.probe.is_none() {
        let can_try = state
            .retry_at
            .map(|at| at.elapsed() >= RETRY_INTERVAL)
            .unwrap_or(true);
        if can_try {
            match platform::Probe::open() {
                Some(probe) => {
                    state.probe = Some(probe);
                    state.retry_at = None;
                }
                None => {
                    state.retry_at = Some(Instant::now());
                }
            }
        }
    }

    let prev_rounded = rounded(state.celsius);
    let next = state
        .probe
        .as_ref()
        .and_then(|probe| probe.celsius())
        .filter(|v| v.is_finite());
    state.celsius = next;
    state.sampled_at = Some(Instant::now());
    let bits = next.unwrap_or(f64::NAN).to_bits();
    LATEST_BITS.store(bits, Ordering::Release);
    let changed = rounded(next) != prev_rounded;
    drop(state);

    if changed {
        crate::taskbar::notify();
    }
    next
}

#[cfg(windows)]
mod platform {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    #[link(name = "pdh")]
    extern "system" {
        fn PdhOpenQueryW(data_source: *const u16, user_data: usize, query: *mut isize) -> u32;
        fn PdhAddEnglishCounterW(
            query: isize,
            path: *const u16,
            user_data: usize,
            counter: *mut isize,
        ) -> u32;
        fn PdhCollectQueryData(query: isize) -> u32;
        fn PdhGetFormattedCounterArrayW(
            counter: isize,
            format: u32,
            buffer_size: *mut u32,
            item_count: *mut u32,
            item_buffer: *mut u8,
        ) -> u32;
        fn PdhCloseQuery(query: isize) -> u32;
    }

    const PDH_FMT_DOUBLE: u32 = 0x0000_0200;
    const PDH_MORE_DATA: u32 = 0x8000_07D2;
    const PDH_CSTATUS_VALID_DATA: u32 = 0;
    const PDH_CSTATUS_NEW_DATA: u32 = 1;

    #[repr(C)]
    struct FmtValue {
        status: u32,
        _pad: u32,
        value: f64,
    }

    #[repr(C)]
    struct Item {
        name: *const u16,
        value: FmtValue,
    }

    pub struct Probe {
        query: isize,
        counter: isize,
    }

    impl Drop for Probe {
        fn drop(&mut self) {
            unsafe {
                PdhCloseQuery(self.query);
            }
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn read_wide(ptr: *const u16) -> String {
        if ptr.is_null() {
            return String::new();
        }
        let mut len = 0usize;
        unsafe {
            while *ptr.add(len) != 0 && len < 256 {
                len += 1;
            }
            OsString::from_wide(std::slice::from_raw_parts(ptr, len))
                .to_string_lossy()
                .into_owned()
        }
    }

    fn to_celsius(raw: f64) -> Option<f64> {
        let deci_kelvin = raw / 10.0 - 273.15;
        if (5.0..=125.0).contains(&deci_kelvin) {
            return Some(deci_kelvin);
        }
        let kelvin = raw - 273.15;
        if (5.0..=125.0).contains(&kelvin) {
            return Some(kelvin);
        }
        None
    }

    fn rank_zone(name: &str) -> u8 {
        let name = name.to_ascii_lowercase();
        if name.contains("package")
            || name.contains("cpu")
            || name.contains("core")
            || name.contains("tctl")
            || name.contains("tdie")
        {
            2
        } else {
            1
        }
    }

    impl Probe {
        pub fn open() -> Option<Self> {
            const PATHS: [&str; 2] = [
                r"\Thermal Zone Information(*)\High Precision Temperature",
                r"\Thermal Zone Information(*)\Temperature",
            ];
            unsafe {
                let mut query = 0isize;
                if PdhOpenQueryW(std::ptr::null(), 0, &mut query) != 0 {
                    return None;
                }
                for path in PATHS {
                    let path = wide(path);
                    let mut counter = 0isize;
                    if PdhAddEnglishCounterW(query, path.as_ptr(), 0, &mut counter) == 0 {
                        let _ = PdhCollectQueryData(query);
                        return Some(Self { query, counter });
                    }
                }
                PdhCloseQuery(query);
                None
            }
        }

        pub fn celsius(&self) -> Option<f64> {
            unsafe {
                if PdhCollectQueryData(self.query) != 0 {
                    return None;
                }
                let mut size = 0u32;
                let mut count = 0u32;
                let first = PdhGetFormattedCounterArrayW(
                    self.counter,
                    PDH_FMT_DOUBLE,
                    &mut size,
                    &mut count,
                    std::ptr::null_mut(),
                );
                if size == 0 || (first != 0 && first != PDH_MORE_DATA) {
                    return None;
                }
                let words = (size as usize).div_ceil(8);
                let mut raw = vec![0u64; words.max(1)];
                let status = PdhGetFormattedCounterArrayW(
                    self.counter,
                    PDH_FMT_DOUBLE,
                    &mut size,
                    &mut count,
                    raw.as_mut_ptr() as *mut u8,
                );
                if status != 0 || count == 0 {
                    return None;
                }
                let items =
                    std::slice::from_raw_parts(raw.as_ptr() as *const Item, count as usize);
                let mut best: Option<(u8, f64)> = None;
                for item in items {
                    if item.value.status != PDH_CSTATUS_VALID_DATA
                        && item.value.status != PDH_CSTATUS_NEW_DATA
                    {
                        continue;
                    }
                    let Some(celsius) = to_celsius(item.value.value) else {
                        continue;
                    };
                    let rank = rank_zone(&read_wide(item.name));
                    let replace = match best {
                        Some((prev_rank, prev_temp)) => {
                            rank > prev_rank || (rank == prev_rank && celsius > prev_temp)
                        }
                        None => true,
                    };
                    if replace {
                        best = Some((rank, celsius));
                    }
                }
                best.map(|(_, celsius)| celsius)
            }
        }
    }
}

#[cfg(not(windows))]
mod platform {
    pub struct Probe;

    impl Probe {
        pub fn open() -> Option<Self> {
            None
        }

        pub fn celsius(&self) -> Option<f64> {
            None
        }
    }
}
