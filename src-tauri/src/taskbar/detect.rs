use super::ffi::*;
use crate::winutil::wide;
use std::time::Instant;

pub(super) struct ThemeCache {
    pub(super) light: bool,
    pub(super) checked_at: Instant,
}

pub(super) struct Spot {
    pub(super) taskbar: isize,
    pub(super) foreground: isize,
    pub(super) tray_left: i32,
    pub(super) y: i32,
    pub(super) h: i32,
    pub(super) dpi: i32,
}

struct ClassBuf {
    buf: [u16; 128],
    len: usize,
}

impl ClassBuf {
    fn of(hwnd: isize) -> Self {
        let mut buf = [0u16; 128];
        if hwnd == 0 {
            return Self { buf, len: 0 };
        }
        let n = unsafe { GetClassNameW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
        let len = if n > 0 {
            (n as usize).min(buf.len())
        } else {
            0
        };
        Self { buf, len }
    }

    fn eq_ascii(&self, expected: &str) -> bool {
        let bytes = expected.as_bytes();
        self.len == bytes.len()
            && self.buf[..self.len]
                .iter()
                .zip(bytes.iter())
                .all(|(&unit, &byte)| unit == u16::from(byte))
    }
}

pub(super) fn measure() -> Option<Spot> {
    unsafe {
        let taskbar = FindWindowW(shell_tray_class(), std::ptr::null());
        if taskbar == 0 {
            return None;
        }
        let mut bar = Rect::zero();
        if GetWindowRect(taskbar, &mut bar) == 0 {
            return None;
        }
        let monitor = MonitorFromWindow(taskbar, MONITOR_DEFAULTTONEAREST);
        let mut info = MonitorInfo {
            cb_size: std::mem::size_of::<MonitorInfo>() as u32,
            rc_monitor: Rect::zero(),
            rc_work: Rect::zero(),
            flags: 0,
        };
        if GetMonitorInfoW(monitor, &mut info) == 0 {
            return None;
        }
        if !is_bottom_bar(&bar, &info.rc_monitor) {
            return None;
        }
        let foreground = GetForegroundWindow();
        if is_exclusive_fullscreen(taskbar, foreground, &info.rc_monitor) {
            return None;
        }
        let tray = FindWindowExW(taskbar, 0, tray_notify_class(), std::ptr::null());
        let mut tray_left = bar.right;
        if tray != 0 {
            let mut tray_rect = Rect::zero();
            if GetWindowRect(tray, &mut tray_rect) != 0 {
                tray_left = tray_rect.left;
            }
        }
        Some(Spot {
            taskbar,
            foreground,
            tray_left,
            y: bar.top,
            h: bar.bottom - bar.top,
            dpi: dpi_for(taskbar),
        })
    }
}

pub(super) fn system_uses_light_theme() -> Option<bool> {
    unsafe {
        let sub = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
        let mut key = 0isize;
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            sub.as_ptr(),
            0,
            KEY_QUERY_VALUE,
            &mut key,
        ) != 0
        {
            return None;
        }
        let name = wide("SystemUsesLightTheme");
        let mut data = 0u32;
        let mut size = 4u32;
        let mut kind = 0u32;
        let status = RegQueryValueExW(
            key,
            name.as_ptr(),
            std::ptr::null_mut(),
            &mut kind,
            &mut data as *mut u32 as *mut u8,
            &mut size,
        );
        RegCloseKey(key);
        if status != 0 || kind != REG_DWORD {
            None
        } else {
            Some(data != 0)
        }
    }
}

pub(super) fn background_is_light(x: i32, y: i32, h: i32) -> bool {
    unsafe {
        let hdc = GetDC(0);
        if hdc == 0 {
            return false;
        }
        let sample_y = y + (h / 5).max(2);
        let mut lum = 0.0;
        let mut n = 0.0;
        for dx in [4, 14, 28] {
            let px = GetPixel(hdc, x + dx, sample_y);
            if px == 0xFFFF_FFFF {
                continue;
            }
            let r = (px & 0xFF) as f64;
            let g = ((px >> 8) & 0xFF) as f64;
            let b = ((px >> 16) & 0xFF) as f64;
            lum += 0.299 * r + 0.587 * g + 0.114 * b;
            n += 1.0;
        }
        ReleaseDC(0, hdc);
        n > 0.0 && lum / n > 170.0
    }
}

pub(super) fn keep_visible(hwnd: isize, taskbar: isize, foreground: isize) {
    unsafe {
        if taskbar != 0 && GetWindowLongPtrW(hwnd, GWLP_HWNDPARENT) != taskbar {
            SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, taskbar);
        }
        let mut cloaked = 0u32;
        if DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, &mut cloaked, 4) == 0 && cloaked != 0 {
            let shown = 0u32;
            DwmSetWindowAttribute(hwnd, DWMWA_CLOAK, &shown, 4);
        }
        if IsIconic(hwnd) != 0 {
            let mut place = WindowPlacement {
                length: std::mem::size_of::<WindowPlacement>() as u32,
                flags: 0,
                show_cmd: SW_SHOWNOACTIVATE as u32,
                min_position: Point { x: 0, y: 0 },
                max_position: Point { x: 0, y: 0 },
                normal_position: Rect::zero(),
            };
            if GetWindowPlacement(hwnd, &mut place) != 0 {
                place.length = std::mem::size_of::<WindowPlacement>() as u32;
                place.show_cmd = SW_SHOWNOACTIVATE as u32;
                SetWindowPlacement(hwnd, &place);
            }
        } else if IsWindowVisible(hwnd) == 0 {
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        lift_above_taskbar(hwnd, taskbar, foreground);
    }
}

fn dpi_for(hwnd: isize) -> i32 {
    unsafe {
        if let Some(get_dpi) = dpi_fn() {
            let dpi = get_dpi(hwnd);
            if dpi >= 96 {
                return dpi as i32;
            }
        }
        let dc = GetDC(0);
        if dc == 0 {
            return 96;
        }
        let dpi = GetDeviceCaps(dc, LOGPIXELSY);
        ReleaseDC(0, dc);
        if dpi >= 96 {
            dpi
        } else {
            96
        }
    }
}

fn is_bottom_bar(bar: &Rect, monitor: &Rect) -> bool {
    let w = bar.right - bar.left;
    let h = bar.bottom - bar.top;
    w > h.saturating_mul(2)
        && (24..=180).contains(&h)
        && bar.bottom >= monitor.bottom - 6
        && bar.top < monitor.bottom - 16
}

fn rect_covers_monitor(rc: &Rect, monitor: &Rect) -> bool {
    let mw = monitor.right - monitor.left;
    let mh = monitor.bottom - monitor.top;
    (rc.right - rc.left) >= mw - 4
        && (rc.bottom - rc.top) >= mh - 4
        && rc.left <= monitor.left + 4
        && rc.top <= monitor.top + 4
        && rc.right >= monitor.right - 4
        && rc.bottom >= monitor.bottom - 4
}

fn rects_intersect(a: &Rect, b: &Rect) -> bool {
    a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top
}

fn is_exclusive_fullscreen(taskbar: isize, fg: isize, monitor: &Rect) -> bool {
    unsafe {
        if fg == 0 {
            return false;
        }
        let cls = ClassBuf::of(fg);
        if is_shell_class(&cls) {
            return false;
        }
        if IsWindowVisible(fg) == 0 || IsIconic(fg) != 0 {
            return false;
        }
        let ex = GetWindowLongPtrW(fg, GWL_EXSTYLE) as u32;
        if ex & (WS_EX_TOOLWINDOW | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE) != 0 {
            return false;
        }
        let mut fg_pid = 0u32;
        let mut tb_pid = 0u32;
        GetWindowThreadProcessId(fg, &mut fg_pid);
        GetWindowThreadProcessId(taskbar, &mut tb_pid);
        if fg_pid != 0 && fg_pid == tb_pid && !cls.eq_ascii("CabinetWClass") {
            return false;
        }
        let mut rc = Rect::zero();
        if GetWindowRect(fg, &mut rc) == 0 {
            return false;
        }
        let style = GetWindowLongPtrW(fg, GWL_STYLE) as u32;
        if style & WS_CAPTION != 0 {
            return false;
        }
        rect_covers_monitor(&rc, monitor)
    }
}

fn is_shell_class(cls: &ClassBuf) -> bool {
    const SHELL_CLASSES: [&str; 14] = [
        "Progman",
        "WorkerW",
        "Shell_TrayWnd",
        "Shell_SecondaryTrayWnd",
        "ForegroundStaging",
        "Windows.UI.Core.CoreWindow",
        "XamlExplorerHostIslandWindow",
        "TopLevelWindowForOverflowXamlIsland",
        "Xaml_WindowedPopupClass",
        "Windows.UI.Composition.DesktopWindowContentBridge",
        "NotifyIconOverflowWindow",
        "TrayNotifyWnd",
        "TaskListThumbnailWnd",
        "DummyDWMListenerWindow",
    ];
    SHELL_CLASSES.iter().any(|name| cls.eq_ascii(name))
}

fn lift_above_taskbar(hwnd: isize, taskbar: isize, fg: isize) {
    unsafe {
        if taskbar == 0 {
            return;
        }
        let fg_cls = if fg != 0 && fg != hwnd {
            Some(ClassBuf::of(fg))
        } else {
            None
        };
        if let Some(cls) = &fg_cls {
            if overlapping_classic_popup(hwnd, fg, cls) {
                return;
            }
        }
        let lost_topmost = (GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST) == 0;
        let taskbar_above = lost_topmost || window_is_above(taskbar, hwnd);
        let desktop_above = fg_cls
            .as_ref()
            .is_some_and(|cls| cls.eq_ascii("Progman") || cls.eq_ascii("WorkerW"))
            && window_is_above(fg, hwnd);
        if !taskbar_above && !desktop_above {
            return;
        }
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
    }
}

fn window_is_above(upper: isize, lower: isize) -> bool {
    if upper == 0 || lower == 0 || upper == lower {
        return false;
    }
    unsafe {
        let mut hwnd = GetWindow(lower, GW_HWNDPREV);
        let mut steps = 0;
        while hwnd != 0 && steps < 512 {
            if hwnd == upper {
                return true;
            }
            hwnd = GetWindow(hwnd, GW_HWNDPREV);
            steps += 1;
        }
        false
    }
}

/// Only yield Z-order to classic desktop-band popups (#32768 menus or Win10 overflow)
/// when they physically overlap our window. Win11 XAML flyouts/overflow islands sit
/// in a higher system Z-band and cannot be covered by a desktop-band topmost window,
/// so we must still lift above Shell_TrayWnd while they are active or during tray drag.
fn overlapping_classic_popup(hwnd: isize, fg: isize, fg_cls: &ClassBuf) -> bool {
    if !fg_cls.eq_ascii("#32768") && !fg_cls.eq_ascii("NotifyIconOverflowWindow") {
        return false;
    }
    unsafe {
        let mut our_rc = Rect::zero();
        let mut fg_rc = Rect::zero();
        if GetWindowRect(hwnd, &mut our_rc) == 0 || GetWindowRect(fg, &mut fg_rc) == 0 {
            return true;
        }
        rects_intersect(&our_rc, &fg_rc)
    }
}

#[cfg(test)]
mod tests {
    use super::{is_shell_class, rect_covers_monitor, rects_intersect, ClassBuf};
    use crate::taskbar::ffi::Rect;

    #[test]
    fn rects_intersect_detects_overlap_and_disjoint() {
        let bar = Rect {
            left: 1600,
            top: 1032,
            right: 1700,
            bottom: 1080,
        };
        let above_bar = Rect {
            left: 1600,
            top: 800,
            right: 1800,
            bottom: 1020,
        };
        let overlapping = Rect {
            left: 1650,
            top: 900,
            right: 1850,
            bottom: 1060,
        };
        assert!(!rects_intersect(&bar, &above_bar));
        assert!(rects_intersect(&bar, &overlapping));
    }

    #[test]
    fn fullscreen_check_ignores_left_or_top_secondary_monitor() {
        let primary = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let full_primary = Rect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let full_left_secondary = Rect {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        let full_top_secondary = Rect {
            left: 0,
            top: -1080,
            right: 1920,
            bottom: 0,
        };
        assert!(rect_covers_monitor(&full_primary, &primary));
        assert!(!rect_covers_monitor(&full_left_secondary, &primary));
        assert!(!rect_covers_monitor(&full_top_secondary, &primary));
    }

    #[test]
    fn stack_class_buffer_matches_shell_classes_without_allocating() {
        let mut buf = [0u16; 128];
        let src: Vec<u16> = "Shell_TrayWnd".encode_utf16().collect();
        buf[..src.len()].copy_from_slice(&src);
        let cls = ClassBuf {
            buf,
            len: src.len(),
        };
        assert!(cls.eq_ascii("Shell_TrayWnd"));
        assert!(!cls.eq_ascii("CabinetWClass"));
        assert!(is_shell_class(&cls));
    }
}
