use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ScreenRect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl ScreenRect {
    pub fn right(self) -> i32 {
        self.x.saturating_add(self.w)
    }

    pub fn bottom(self) -> i32 {
        self.y.saturating_add(self.h)
    }

    pub fn contains_point(self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }
}

pub(crate) fn clamp_origin(x: i32, y: i32, w: i32, h: i32, screen: ScreenRect) -> (i32, i32) {
    let max_x = (screen.x + screen.w - w).max(screen.x);
    let max_y = (screen.y + screen.h - h).max(screen.y);
    (x.clamp(screen.x, max_x), y.clamp(screen.y, max_y))
}

pub(crate) fn lock_unpoison<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|err| err.into_inner())
}

pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = path.parent().ok_or("无效的目标路径")?;
    fs::create_dir_all(dir).map_err(|err| err.to_string())?;
    let stem = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{stem}.{}.{seq}.tmp", std::process::id()));
    let write_res = (|| -> Result<(), String> {
        let mut file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&tmp)
            .map_err(|err| err.to_string())?;
        file.write_all(bytes).map_err(|err| err.to_string())?;
        file.flush().map_err(|err| err.to_string())?;
        file.sync_all().map_err(|err| err.to_string())?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(err.to_string());
    }
    Ok(())
}

pub(crate) fn program_files_dir() -> Option<PathBuf> {
    std::env::var_os("ProgramFiles").map(PathBuf::from)
}

#[cfg(windows)]
pub(crate) fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

#[cfg(windows)]
pub(crate) fn primary_button_down() -> bool {
    const SM_SWAPBUTTON: i32 = 23;
    const VK_LBUTTON: i32 = 0x01;
    const VK_RBUTTON: i32 = 0x02;
    unsafe {
        let vk = if GetSystemMetrics(SM_SWAPBUTTON) != 0 {
            VK_RBUTTON
        } else {
            VK_LBUTTON
        };
        GetAsyncKeyState(vk) < 0
    }
}

#[cfg(not(windows))]
pub(crate) fn primary_button_down() -> bool {
    false
}

#[cfg(windows)]
pub(crate) fn cursor_pos() -> Option<(i32, i32)> {
    let mut pt = Point { x: 0, y: 0 };
    let ok = unsafe { GetCursorPos(&mut pt) };
    (ok != 0).then_some((pt.x, pt.y))
}

#[cfg(not(windows))]
pub(crate) fn cursor_pos() -> Option<(i32, i32)> {
    None
}

#[cfg(windows)]
pub(crate) fn load_system_dll(name: &str) -> Option<isize> {
    const LOAD_LIBRARY_SEARCH_SYSTEM32: u32 = 0x0000_0800;
    let wname = wide(name);
    let lib = unsafe { LoadLibraryExW(wname.as_ptr(), 0, LOAD_LIBRARY_SEARCH_SYSTEM32) };
    if lib != 0 {
        return Some(lib);
    }
    let mut buf = [0u16; 260];
    let len = unsafe { GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    let mut full = Vec::with_capacity(len + 1 + wname.len());
    full.extend_from_slice(&buf[..len]);
    if full.last().copied() != Some(b'\\' as u16) {
        full.push(b'\\' as u16);
    }
    full.extend_from_slice(&wname);
    let lib = unsafe { LoadLibraryW(full.as_ptr()) };
    (lib != 0).then_some(lib)
}

#[cfg(windows)]
pub(crate) fn load_dll_path(path: &Path) -> Option<isize> {
    let text = path.to_str()?;
    let wpath = wide(text);
    let lib = unsafe { LoadLibraryW(wpath.as_ptr()) };
    (lib != 0).then_some(lib)
}

#[cfg(windows)]
#[repr(C)]
struct Point {
    x: i32,
    y: i32,
}

#[cfg(windows)]
#[link(name = "user32")]
extern "system" {
    fn GetAsyncKeyState(v_key: i32) -> i16;
    fn GetSystemMetrics(index: i32) -> i32;
    fn GetCursorPos(point: *mut Point) -> i32;
}

#[cfg(windows)]
#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryW(name: *const u16) -> isize;
    fn LoadLibraryExW(name: *const u16, file: isize, flags: u32) -> isize;
    fn GetSystemDirectoryW(buf: *mut u16, size: u32) -> u32;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_replaces_existing_file_cleanly() {
        let dir = std::env::temp_dir().join(format!(
            "meng-meter-atomic-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("config.json");

        atomic_write(&path, b"{\"v\":1}").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"{\"v\":1}");

        atomic_write(&path, b"{\"v\":2}").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"{\"v\":2}");

        let leftover: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftover.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn screen_rect_clamps_origin_inside_bounds() {
        let primary = ScreenRect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        };
        assert_eq!(clamp_origin(-50, -10, 200, 70, primary), (0, 0));
        assert_eq!(clamp_origin(1900, 1050, 200, 70, primary), (1720, 1010));
        assert_eq!(clamp_origin(500, 400, 200, 70, primary), (500, 400));
    }
}
