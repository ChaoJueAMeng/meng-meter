use crate::winutil;
use crate::xlsx::{self, Row, Stamp};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use sysinfo::Networks;
use tauri::{AppHandle, Manager};

const INTERVAL: Duration = Duration::from_secs(60);
const MAX_PENDING_ROWS: usize = 2_880;

type DayKey = (i32, u32, u32);

struct ShutdownCtrl {
    stop: Mutex<bool>,
    cv: Condvar,
    worker: Mutex<Option<JoinHandle<()>>>,
}

static SHUTDOWN: OnceLock<ShutdownCtrl> = OnceLock::new();

fn shutdown_ctrl() -> &'static ShutdownCtrl {
    SHUTDOWN.get_or_init(|| ShutdownCtrl {
        stop: Mutex::new(false),
        cv: Condvar::new(),
        worker: Mutex::new(None),
    })
}

#[derive(Clone)]
struct DayCache {
    date: DayKey,
    rows: Vec<Row>,
    len: u64,
    modified: Option<SystemTime>,
}

#[derive(Default)]
struct PendingLog {
    pending: BTreeMap<DayKey, Vec<Row>>,
    cached: Option<DayCache>,
}

impl PendingLog {
    fn is_empty(&self) -> bool {
        self.pending.values().all(Vec::is_empty)
    }

    fn total_pending(&self) -> usize {
        self.pending.values().map(Vec::len).sum()
    }

    fn record(&mut self, dir: &Path, row: Row) -> Result<(), String> {
        let date = (row.stamp.year, row.stamp.month, row.stamp.day);
        while self.total_pending() >= MAX_PENDING_ROWS {
            let Some(&oldest_date) = self.pending.keys().next() else {
                break;
            };
            let remove_key = if let Some(list) = self.pending.get_mut(&oldest_date) {
                if !list.is_empty() {
                    list.remove(0);
                }
                list.is_empty()
            } else {
                true
            };
            if remove_key {
                self.pending.remove(&oldest_date);
            }
        }
        self.pending.entry(date).or_default().push(row);
        self.flush(dir)
    }

    fn flush(&mut self, dir: &Path) -> Result<(), String> {
        let dates: Vec<DayKey> = self.pending.keys().copied().collect();
        let mut last_err = None;
        for date in dates {
            let rows_to_add = match self.pending.get(&date) {
                Some(list) if !list.is_empty() => list.as_slice(),
                _ => {
                    self.pending.remove(&date);
                    continue;
                }
            };
            match flush_day(dir, date, rows_to_add, &mut self.cached) {
                Ok(()) => {
                    self.pending.remove(&date);
                }
                Err(err) => {
                    last_err = Some(err);
                }
            }
        }
        match last_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }
}

pub(crate) fn spawn(app: AppHandle) {
    let ctrl = shutdown_ctrl();
    let mut slot = winutil::lock_unpoison(&ctrl.worker);
    if slot.is_some() {
        return;
    }
    *winutil::lock_unpoison(&ctrl.stop) = false;
    let handle = thread::Builder::new()
        .name("meng-journal".into())
        .spawn(move || {
            let mut nets = Networks::new_with_refreshed_list();
            let mut last = Instant::now();
            let mut was_enabled = log_prefs(&app).0;
            let mut last_pruned_day = current_day();
            let mut pending = PendingLog::default();
            let _ = prune_current(&app);
            let ctrl = shutdown_ctrl();
            loop {
                let stopping = {
                    let guard = winutil::lock_unpoison(&ctrl.stop);
                    if *guard {
                        true
                    } else {
                        let (guard, _) = ctrl
                            .cv
                            .wait_timeout(guard, INTERVAL)
                            .unwrap_or_else(|err| err.into_inner());
                        *guard
                    }
                };
                if stopping {
                    if !pending.is_empty() {
                        if let Ok(dir) = log_dir(&app) {
                            let _ = pending.flush(&dir);
                        }
                    }
                    break;
                }
                let (enabled, _) = log_prefs(&app);
                if enabled {
                    let dt = last.elapsed().as_secs_f64().max(0.05);
                    nets.refresh(true);
                    last = Instant::now();
                    if was_enabled {
                        let (up, down) = rates(&nets, dt);
                        if let Some(reading) = super::host_reading(&app) {
                            if let Ok(dir) = log_dir(&app) {
                                let row = make_row(local_stamp(), &reading, up, down);
                                let _ = pending.record(&dir, row);
                            }
                        }
                    } else if !pending.is_empty() {
                        if let Ok(dir) = log_dir(&app) {
                            let _ = pending.flush(&dir);
                        }
                    }
                    was_enabled = true;
                } else {
                    if !pending.is_empty() {
                        if let Ok(dir) = log_dir(&app) {
                            let _ = pending.flush(&dir);
                        }
                    }
                    was_enabled = false;
                }
                let today = current_day();
                if today.is_some() && today != last_pruned_day {
                    let _ = prune_current(&app);
                    last_pruned_day = today;
                }
            }
        })
        .ok();
    *slot = handle;
}

pub(crate) fn shutdown() {
    let ctrl = shutdown_ctrl();
    {
        let mut stop = winutil::lock_unpoison(&ctrl.stop);
        *stop = true;
        ctrl.cv.notify_all();
    }
    let worker = winutil::lock_unpoison(&ctrl.worker).take();
    if let Some(handle) = worker {
        let _ = handle.join();
    }
}

fn current_day() -> Option<i32> {
    let stamp = local_stamp();
    days_from_civil(stamp.year, stamp.month, stamp.day)
}

pub(crate) fn prune(app: &AppHandle, keep_days: u16) -> Result<(), String> {
    if super::settings::normalize_keep_days(keep_days) == super::settings::KEEP_FOREVER {
        return Ok(());
    }
    let dir = log_dir(app)?;
    let stamp = local_stamp();
    let today = days_from_civil(stamp.year, stamp.month, stamp.day).ok_or("无法读取本地日期")?;
    prune_dir(&dir, today, keep_days)
}

fn prune_dir(dir: &Path, today: i32, keep_days: u16) -> Result<(), String> {
    if super::settings::normalize_keep_days(keep_days) == super::settings::KEEP_FOREVER {
        return Ok(());
    }
    for entry in fs::read_dir(dir).map_err(|err| err.to_string())?.flatten() {
        if !entry
            .file_type()
            .map(|kind| kind.is_file())
            .unwrap_or(false)
        {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Some(day) = parse_log_day(&name) else {
            continue;
        };
        if is_expired(today, day, keep_days) {
            let _ = fs::remove_file(entry.path());
        }
    }
    Ok(())
}

pub(crate) fn open_dir(app: &AppHandle) -> Result<(), String> {
    reveal(&log_dir(app)?)
}

fn prune_current(app: &AppHandle) -> Result<(), String> {
    let (_, keep_days) = log_prefs(app);
    prune(app, keep_days)
}

fn log_prefs(app: &AppHandle) -> (bool, u16) {
    app.state::<super::MeterState>()
        .settings
        .lock()
        .map(|settings| (settings.log_enabled, settings.log_keep_days))
        .unwrap_or((true, 7))
}

fn log_dir(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = app.path().app_log_dir().map_err(|err| err.to_string())?;
    fs::create_dir_all(&dir).map_err(|err| err.to_string())?;
    Ok(dir)
}

fn rates(nets: &Networks, dt: f64) -> (f64, f64) {
    let mut down = 0u64;
    let mut up = 0u64;
    for (name, data) in nets.iter() {
        if super::skip_iface(name) {
            continue;
        }
        down += data.received();
        up += data.transmitted();
    }
    let dt = dt.max(0.05);
    (up as f64 / dt, down as f64 / dt)
}

fn make_row(stamp: Stamp, reading: &super::HostReading, up: f64, down: f64) -> Row {
    Row {
        stamp,
        mem_percent: reading.mem_percent.is_finite().then_some(reading.mem_percent),
        up_bps: round_bps(up),
        down_bps: round_bps(down),
        cpu_c: reading.cpu_c.filter(|item| item.is_finite()),
        gpu_c: reading.gpu_c.filter(|item| item.is_finite()),
    }
}

fn round_bps(value: f64) -> u64 {
    if !value.is_finite() || value <= 0.0 {
        return 0;
    }
    let rounded = value.round();
    if rounded >= u64::MAX as f64 {
        u64::MAX
    } else {
        rounded as u64
    }
}

fn log_path(dir: &Path, date: DayKey) -> PathBuf {
    dir.join(format!("{:04}-{:02}-{:02}.xlsx", date.0, date.1, date.2))
}

fn file_stamp(path: &Path) -> Option<(u64, Option<SystemTime>)> {
    let meta = fs::metadata(path).ok()?;
    Some((meta.len(), meta.modified().ok()))
}

fn backup_corrupt(dir: &Path, date: DayKey, path: &Path) {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let backup = dir.join(format!(
        "{:04}-{:02}-{:02}.corrupt.{ts}.xlsx",
        date.0, date.1, date.2
    ));
    let _ = fs::rename(path, backup);
}

fn flush_day(
    dir: &Path,
    date: DayKey,
    pending: &[Row],
    cached: &mut Option<DayCache>,
) -> Result<(), String> {
    let path = log_path(dir, date);
    let disk_meta = file_stamp(&path);
    let cache_hit = cached.as_ref().is_some_and(|c| {
        c.date == date
            && disk_meta
                .as_ref()
                .is_some_and(|(len, mtime)| *len == c.len && *mtime == c.modified)
    });

    let mut rows = if cache_hit {
        cached.as_ref().map(|c| c.rows.clone()).unwrap_or_default()
    } else {
        match fs::read(&path) {
            Ok(bytes) if !bytes.is_empty() => match xlsx::read_rows(&bytes) {
                Ok(parsed) => parsed,
                Err(_) => {
                    backup_corrupt(dir, date, &path);
                    Vec::new()
                }
            },
            Ok(_) => Vec::new(),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(err) => return Err(err.to_string()),
        }
    };

    rows.extend_from_slice(pending);
    let bytes = xlsx::write_rows(&rows)?;
    winutil::atomic_write(&path, &bytes)?;

    if let Some((len, modified)) = file_stamp(&path) {
        *cached = Some(DayCache {
            date,
            rows,
            len,
            modified,
        });
    } else if cached.as_ref().is_some_and(|c| c.date == date) {
        *cached = None;
    }
    Ok(())
}

#[cfg(windows)]
fn reveal(dir: &Path) -> Result<(), String> {
    std::process::Command::new("explorer")
        .arg(dir)
        .spawn()
        .map_err(|err| format!("无法打开日志文件夹 ({err})"))?;
    Ok(())
}

#[cfg(not(windows))]
fn reveal(dir: &Path) -> Result<(), String> {
    let _ = dir;
    Err("无法打开日志文件夹".into())
}

#[cfg(windows)]
fn local_stamp() -> Stamp {
    #[repr(C)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn GetLocalTime(out: *mut SystemTime);
    }

    unsafe {
        let mut raw = std::mem::zeroed::<SystemTime>();
        GetLocalTime(&mut raw);
        Stamp {
            year: i32::from(raw.year),
            month: u32::from(raw.month),
            day: u32::from(raw.day),
            hour: u32::from(raw.hour),
            minute: u32::from(raw.minute),
            second: u32::from(raw.second),
        }
    }
}

#[cfg(not(windows))]
fn local_stamp() -> Stamp {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i32;
    let rem = (secs % 86_400) as u32;
    let (year, month, day) = civil_from_days(days);
    Stamp {
        year,
        month,
        day,
        hour: rem / 3600,
        minute: (rem % 3600) / 60,
        second: rem % 60,
    }
}

pub(crate) fn civil_from_days(z: i32) -> (i32, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i32 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

pub(crate) fn days_from_civil(mut year: i32, month: u32, day: u32) -> Option<i32> {
    if !valid_ymd(year, month, day) {
        return None;
    }
    year -= i32::from(month <= 2);
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = (year - era * 400) as u32;
    let doy = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe as i32 - 719_468)
}

fn valid_ymd(year: i32, month: u32, day: u32) -> bool {
    let max = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap(year) => 29,
        2 => 28,
        _ => return false,
    };
    (1..=max).contains(&day)
}

fn leap(year: i32) -> bool {
    year % 4 == 0 && (year % 100 != 0 || year % 400 == 0)
}

fn parse_log_day(name: &str) -> Option<i32> {
    let stem = name
        .strip_suffix(".xlsx")
        .or_else(|| name.strip_suffix(".csv"))?;
    let (year, rest) = stem.split_once('-')?;
    let (month, day) = rest.split_once('-')?;
    if year.len() != 4 || month.len() != 2 || day.len() != 2 {
        return None;
    }
    days_from_civil(year.parse().ok()?, month.parse().ok()?, day.parse().ok()?)
}

fn is_expired(today: i32, file_day: i32, keep_days: u16) -> bool {
    let span = super::settings::normalize_keep_days(keep_days);
    if span == super::settings::KEEP_FOREVER {
        return false;
    }
    file_day < today - (i32::from(span) - 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_row(year: i32, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> Row {
        Row {
            stamp: Stamp {
                year,
                month,
                day,
                hour,
                minute,
                second,
            },
            mem_percent: Some(61.5),
            up_bps: 100,
            down_bps: 200,
            cpu_c: Some(55.0),
            gpu_c: Some(45.5),
        }
    }

    #[test]
    fn unix_epoch_and_leap_day() {
        assert_eq!(days_from_civil(1970, 1, 1), Some(0));
        assert_eq!(days_from_civil(2026, 2, 31), None);
        let leap = days_from_civil(2024, 3, 1).unwrap() - days_from_civil(2024, 2, 28).unwrap();
        let plain = days_from_civil(2025, 3, 1).unwrap() - days_from_civil(2025, 2, 28).unwrap();
        assert_eq!(leap, 2);
        assert_eq!(plain, 1);
    }

    #[test]
    fn retention_keeps_inclusive_calendar_days() {
        let today = days_from_civil(2026, 10, 24).unwrap();
        assert!(!is_expired(
            today,
            days_from_civil(2026, 10, 18).unwrap(),
            7
        ));
        assert!(is_expired(today, days_from_civil(2026, 10, 17).unwrap(), 7));
        assert!(!is_expired(
            today,
            days_from_civil(2026, 9, 25).unwrap(),
            30
        ));
        assert!(is_expired(today, days_from_civil(2026, 9, 24).unwrap(), 30));
        assert!(!is_expired(
            today,
            days_from_civil(2025, 10, 25).unwrap(),
            365
        ));
        assert!(is_expired(
            today,
            days_from_civil(2025, 10, 24).unwrap(),
            365
        ));
        assert!(!is_expired(
            today,
            days_from_civil(2000, 1, 1).unwrap(),
            0
        ));
        assert!(is_expired(today, today - 7, 14));
        assert!(!is_expired(today, today - 6, 14));

        let leap_today = days_from_civil(2024, 3, 1).unwrap();
        assert!(!is_expired(
            leap_today,
            days_from_civil(2024, 2, 24).unwrap(),
            7
        ));
        assert!(is_expired(
            leap_today,
            days_from_civil(2024, 2, 23).unwrap(),
            7
        ));
    }

    #[test]
    fn log_names_must_be_real_dates() {
        assert!(parse_log_day("2026-10-24.xlsx").is_some());
        assert!(parse_log_day("2026-10-24.csv").is_some());
        assert_eq!(parse_log_day("2026-02-31.xlsx"), None);
        assert_eq!(parse_log_day("2026-02-31.csv"), None);
        assert_eq!(parse_log_day("2026-10-24.txt"), None);
        assert_eq!(parse_log_day(".2026-10-24.123.xlsx.tmp"), None);
        assert_eq!(parse_log_day("2026-10-24.corrupt.123.xlsx"), None);
        assert_eq!(parse_log_day("notes.xlsx"), None);
        assert_eq!(parse_log_day("notes.csv"), None);
        assert_eq!(parse_log_day("2026-1-02.xlsx"), None);
    }

    #[test]
    fn prune_dir_handles_xlsx_csv_and_forever() {
        let dir = std::env::temp_dir().join(format!(
            "meng-meter-prune-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let files = [
            "2025-10-24.csv",
            "2025-10-25.csv",
            "2025-10-24.xlsx",
            "2025-10-25.xlsx",
            "2026-10-24.xlsx",
            "notes.xlsx",
        ];
        for name in files {
            fs::write(dir.join(name), b"x").unwrap();
        }

        let today = days_from_civil(2026, 10, 24).unwrap();
        prune_dir(&dir, today, 0).unwrap();
        for name in files {
            assert!(dir.join(name).exists(), "{name} should stay when forever");
        }

        prune_dir(&dir, today, 365).unwrap();
        assert!(!dir.join("2025-10-24.csv").exists());
        assert!(!dir.join("2025-10-24.xlsx").exists());
        assert!(dir.join("2025-10-25.csv").exists());
        assert!(dir.join("2025-10-25.xlsx").exists());
        assert!(dir.join("2026-10-24.xlsx").exists());
        assert!(dir.join("notes.xlsx").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pending_log_appends_and_survives_restart() {
        let dir = std::env::temp_dir().join(format!(
            "meng-meter-append-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let row1 = Row {
            stamp: Stamp {
                year: 2026,
                month: 12,
                day: 28,
                hour: 0,
                minute: 0,
                second: 41,
            },
            mem_percent: Some(74.8),
            up_bps: 1071,
            down_bps: 31382,
            cpu_c: Some(78.2),
            gpu_c: Some(52.0),
        };
        let row2 = sample_row(2026, 12, 28, 12, 34, 56);

        let mut pending1 = PendingLog::default();
        pending1.record(&dir, row1.clone()).unwrap();
        assert!(pending1.is_empty());

        // Simulate app restart with a fresh PendingLog
        let mut pending2 = PendingLog::default();
        pending2.record(&dir, row2.clone()).unwrap();
        assert!(pending2.is_empty());

        let bytes = fs::read(dir.join("2026-12-28.xlsx")).unwrap();
        let parsed = xlsx::read_rows(&bytes).unwrap();
        assert_eq!(parsed, vec![row1, row2]);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_xlsx_is_backed_up_and_logging_recovers() {
        let dir = std::env::temp_dir().join(format!(
            "meng-meter-corrupt-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        fs::write(dir.join("2026-12-28.xlsx"), b"not a zip file").unwrap();

        let row = sample_row(2026, 12, 28, 9, 0, 0);
        let mut pending = PendingLog::default();
        pending.record(&dir, row.clone()).unwrap();
        assert!(pending.is_empty());

        let bytes = fs::read(dir.join("2026-12-28.xlsx")).unwrap();
        let parsed = xlsx::read_rows(&bytes).unwrap();
        assert_eq!(parsed, vec![row]);

        let backups: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".corrupt."))
            .collect();
        assert_eq!(backups.len(), 1);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pending_log_keeps_multi_day_rows_until_flushed() {
        let dir = std::env::temp_dir().join(format!(
            "meng-meter-multiday-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        // Create a directory at yesterday's file path to force flush_day failure
        let yesterday_path = dir.join("2026-12-27.xlsx");
        fs::create_dir_all(&yesterday_path).unwrap();

        let mut pending = PendingLog::default();
        let row_y = sample_row(2026, 12, 27, 23, 59, 0);
        let row_t = sample_row(2026, 12, 28, 0, 1, 0);

        assert!(pending.record(&dir, row_y.clone()).is_err());
        // Recording today's row flushes today but keeps yesterday's pending row intact
        assert!(pending.record(&dir, row_t.clone()).is_err());
        assert_eq!(
            xlsx::read_rows(&fs::read(dir.join("2026-12-28.xlsx")).unwrap()).unwrap(),
            vec![row_t]
        );
        assert_eq!(pending.total_pending(), 1);

        // Unlock yesterday's path and flush
        fs::remove_dir(&yesterday_path).unwrap();
        pending.flush(&dir).unwrap();
        assert!(pending.is_empty());
        assert_eq!(
            xlsx::read_rows(&fs::read(&yesterday_path).unwrap()).unwrap(),
            vec![row_y]
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
