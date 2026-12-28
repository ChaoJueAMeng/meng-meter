use crate::winutil;
use std::sync::OnceLock;

pub(super) const CLASS_NAME: &str = "MengMeterTaskbar";
pub(super) const HOT_CELSIUS: i64 = 95;
pub(super) const COLOR_DARK: u32 = 0x0033_3333;
pub(super) const COLOR_LIGHT: u32 = 0x00FF_FFFF;
pub(super) const COLOR_HOT: u32 = 0x0033_33FF;

pub(super) const DT_CENTER: u32 = 0x0001;
pub(super) const DT_VCENTER: u32 = 0x0004;
pub(super) const DT_SINGLELINE: u32 = 0x0020;
pub(super) const DT_NOPREFIX: u32 = 0x0800;
pub(super) const DT_NOCLIP: u32 = 0x0100;
pub(super) const DT_CALCRECT: u32 = 0x0400;
pub(super) const DT_DRAW: u32 = DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_NOCLIP;
pub(super) const DT_MEASURE: u32 = DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX;
pub(super) const DTT_TEXTCOLOR: u32 = 0x0001;
pub(super) const DTT_COMPOSITED: u32 = 0x2000;
pub(super) const FW_NORMAL: i32 = 400;
pub(super) const FW_SEMIBOLD: i32 = 600;
pub(super) const GB2312_CHARSET: u32 = 134;
pub(super) const DEFAULT_CHARSET: u32 = 1;
pub(super) const ANTIALIASED_QUALITY: u32 = 4;
pub(super) const SYSTEM_FONT: i32 = 13;
pub(super) const TRANSPARENT: i32 = 1;
pub(super) const LOGPIXELSY: i32 = 90;
pub(super) const ULW_ALPHA: u32 = 2;
pub(super) const AC_SRC_OVER: u8 = 0;
pub(super) const AC_SRC_ALPHA: u8 = 1;
pub(super) const WS_POPUP: u32 = 0x8000_0000;
pub(super) const WS_CLIPSIBLINGS: u32 = 0x0400_0000;
pub(super) const WS_CLIPCHILDREN: u32 = 0x0200_0000;
pub(super) const WS_EX_LAYERED: u32 = 0x0008_0000;
pub(super) const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
pub(super) const WS_EX_TOPMOST: u32 = 0x0000_0008;
pub(super) const WS_EX_TRANSPARENT: u32 = 0x0000_0020;
pub(super) const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
pub(super) const GWL_STYLE: i32 = -16;
pub(super) const GWL_EXSTYLE: i32 = -20;
pub(super) const GWLP_HWNDPARENT: i32 = -8;
pub(super) const WS_CAPTION: u32 = 0x00C0_0000;
pub(super) const HWND_TOPMOST: isize = -1;
pub(super) const SWP_NOSIZE: u32 = 0x0001;
pub(super) const SWP_NOMOVE: u32 = 0x0002;
pub(super) const SWP_NOZORDER: u32 = 0x0004;
pub(super) const SWP_NOACTIVATE: u32 = 0x0010;
pub(super) const SWP_SHOWWINDOW: u32 = 0x0040;
pub(super) const SWP_HIDEWINDOW: u32 = 0x0080;
pub(super) const SWP_NOOWNERZORDER: u32 = 0x0200;
pub(super) const GW_HWNDPREV: u32 = 3;
pub(super) const SW_HIDE: i32 = 0;
pub(super) const SW_SHOWNOACTIVATE: i32 = 8;
pub(super) const WM_SETTINGCHANGE: u32 = 0x001A;
pub(super) const WM_SHOWWINDOW: u32 = 0x0018;
pub(super) const WM_WINDOWPOSCHANGING: u32 = 0x0046;
pub(super) const WM_DISPLAYCHANGE: u32 = 0x007E;
pub(super) const WM_SYSCOMMAND: u32 = 0x0112;
pub(super) const WM_DPICHANGED: u32 = 0x02E0;
pub(super) const WM_THEMECHANGED: u32 = 0x031A;
pub(super) const SC_MINIMIZE: usize = 0xF020;
pub(super) const PM_REMOVE: u32 = 1;
pub(super) const QS_ALLINPUT: u32 = 0x04FF;
pub(super) const MWMO_INPUTAVAILABLE: u32 = 0x0004;
pub(super) const WAIT_OBJECT_0: u32 = 0;
pub(super) const INFINITE: u32 = 0xFFFF_FFFF;
pub(super) const EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
pub(super) const WINEVENT_OUTOFCONTEXT: u32 = 0x0000;
pub(super) const WINEVENT_SKIPOWNPROCESS: u32 = 0x0002;
pub(super) const DWMWA_CLOAK: u32 = 13;
pub(super) const DWMWA_CLOAKED: u32 = 14;
pub(super) const MONITOR_DEFAULTTONEAREST: u32 = 2;
pub(super) const HKEY_CURRENT_USER: isize = 0x8000_0001u32 as i32 as isize;
pub(super) const KEY_QUERY_VALUE: u32 = 0x0001;
pub(super) const REG_DWORD: u32 = 4;
pub(super) const ERROR_CLASS_ALREADY_EXISTS: u32 = 1410;

pub(super) type WinEventProc = unsafe extern "system" fn(
    hook: isize,
    event: u32,
    hwnd: isize,
    id_object: i32,
    id_child: i32,
    event_thread: u32,
    event_time: u32,
);

pub(super) type OpenTheme = unsafe extern "system" fn(hwnd: isize, class: *const u16) -> isize;
pub(super) type CloseTheme = unsafe extern "system" fn(theme: isize) -> i32;
pub(super) type DrawTheme = unsafe extern "system" fn(
    theme: isize,
    hdc: isize,
    part: i32,
    state: i32,
    text: *const u16,
    cch: i32,
    flags: u32,
    rect: *mut Rect,
    opts: *const DttOpts,
) -> i32;
pub(super) type GetDpiFn = unsafe extern "system" fn(isize) -> u32;

pub(super) struct ThemeApi {
    pub(super) open: OpenTheme,
    pub(super) close: CloseTheme,
    pub(super) draw: DrawTheme,
}

pub(super) fn theme_api() -> Option<&'static ThemeApi> {
    static API: OnceLock<Option<ThemeApi>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let lib = winutil::load_system_dll("uxtheme.dll")?;
        let open = GetProcAddress(lib, c"OpenThemeData".as_ptr().cast());
        let close = GetProcAddress(lib, c"CloseThemeData".as_ptr().cast());
        let draw = GetProcAddress(lib, c"DrawThemeTextEx".as_ptr().cast());
        if open.is_null() || close.is_null() || draw.is_null() {
            return None;
        }
        Some(ThemeApi {
            open: std::mem::transmute::<*mut (), OpenTheme>(open),
            close: std::mem::transmute::<*mut (), CloseTheme>(close),
            draw: std::mem::transmute::<*mut (), DrawTheme>(draw),
        })
    })
    .as_ref()
}

pub(super) fn dpi_fn() -> Option<GetDpiFn> {
    static FN: OnceLock<Option<GetDpiFn>> = OnceLock::new();
    *FN.get_or_init(|| unsafe {
        let module = GetModuleHandleW(winutil::wide("user32.dll").as_ptr());
        let ptr = GetProcAddress(module, c"GetDpiForWindow".as_ptr().cast());
        if ptr.is_null() {
            None
        } else {
            Some(std::mem::transmute::<*mut (), GetDpiFn>(ptr))
        }
    })
}

pub(super) fn shell_tray_class() -> *const u16 {
    static CLASS: OnceLock<Vec<u16>> = OnceLock::new();
    CLASS.get_or_init(|| winutil::wide("Shell_TrayWnd")).as_ptr()
}

pub(super) fn tray_notify_class() -> *const u16 {
    static CLASS: OnceLock<Vec<u16>> = OnceLock::new();
    CLASS.get_or_init(|| winutil::wide("TrayNotifyWnd")).as_ptr()
}

#[repr(C, align(16))]
pub(super) struct MsgBuf {
    pub(super) bytes: [u8; 64],
}

#[repr(C)]
pub(super) struct WndClassEx {
    pub(super) size: u32,
    pub(super) style: u32,
    pub(super) wnd_proc: isize,
    pub(super) cls_extra: i32,
    pub(super) wnd_extra: i32,
    pub(super) instance: isize,
    pub(super) icon: isize,
    pub(super) cursor: isize,
    pub(super) background: isize,
    pub(super) menu: *const u16,
    pub(super) class: *const u16,
    pub(super) icon_sm: isize,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct Rect {
    pub(super) left: i32,
    pub(super) top: i32,
    pub(super) right: i32,
    pub(super) bottom: i32,
}

impl Rect {
    pub(super) fn zero() -> Self {
        Self {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        }
    }
}

#[repr(C)]
pub(super) struct MonitorInfo {
    pub(super) cb_size: u32,
    pub(super) rc_monitor: Rect,
    pub(super) rc_work: Rect,
    pub(super) flags: u32,
}

#[repr(C)]
pub(super) struct Point {
    pub(super) x: i32,
    pub(super) y: i32,
}

#[repr(C)]
pub(super) struct WinSize {
    pub(super) cx: i32,
    pub(super) cy: i32,
}

#[repr(C)]
pub(super) struct Blend {
    pub(super) op: u8,
    pub(super) flags: u8,
    pub(super) alpha: u8,
    pub(super) format: u8,
}

#[repr(C)]
pub(super) struct WindowPlacement {
    pub(super) length: u32,
    pub(super) flags: u32,
    pub(super) show_cmd: u32,
    pub(super) min_position: Point,
    pub(super) max_position: Point,
    pub(super) normal_position: Rect,
}

#[repr(C)]
pub(super) struct WindowPos {
    pub(super) hwnd: isize,
    pub(super) hwnd_insert_after: isize,
    pub(super) x: i32,
    pub(super) y: i32,
    pub(super) cx: i32,
    pub(super) cy: i32,
    pub(super) flags: u32,
}

#[repr(C)]
pub(super) struct BitmapInfoHeader {
    pub(super) size: u32,
    pub(super) width: i32,
    pub(super) height: i32,
    pub(super) planes: u16,
    pub(super) bit_count: u16,
    pub(super) compression: u32,
    pub(super) size_image: u32,
    pub(super) x_pels: i32,
    pub(super) y_pels: i32,
    pub(super) clr_used: u32,
    pub(super) clr_important: u32,
}

#[repr(C)]
pub(super) struct DttOpts {
    pub(super) size: u32,
    pub(super) flags: u32,
    pub(super) text_color: u32,
    pub(super) border: u32,
    pub(super) shadow: u32,
    pub(super) shadow_type: i32,
    pub(super) shadow_x: i32,
    pub(super) shadow_y: i32,
    pub(super) border_size: i32,
    pub(super) font_prop: i32,
    pub(super) color_prop: i32,
    pub(super) state_id: i32,
    pub(super) apply_overlay: i32,
    pub(super) glow: i32,
    pub(super) callback: *const (),
    pub(super) param: isize,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<DttOpts>() == 72);
    assert!(std::mem::size_of::<WndClassEx>() == 80);
    assert!(std::mem::size_of::<BitmapInfoHeader>() == 40);
};

#[link(name = "user32")]
extern "system" {
    pub(super) fn FindWindowW(class: *const u16, title: *const u16) -> isize;
    pub(super) fn FindWindowExW(
        parent: isize,
        after: isize,
        class: *const u16,
        title: *const u16,
    ) -> isize;
    pub(super) fn GetWindowRect(hwnd: isize, rect: *mut Rect) -> i32;
    pub(super) fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
    pub(super) fn GetForegroundWindow() -> isize;
    pub(super) fn GetClassNameW(hwnd: isize, class: *mut u16, max: i32) -> i32;
    pub(super) fn IsWindowVisible(hwnd: isize) -> i32;
    pub(super) fn IsIconic(hwnd: isize) -> i32;
    pub(super) fn IsWindow(hwnd: isize) -> i32;
    pub(super) fn MonitorFromWindow(hwnd: isize, flags: u32) -> isize;
    pub(super) fn GetMonitorInfoW(monitor: isize, info: *mut MonitorInfo) -> i32;
    pub(super) fn GetDC(hwnd: isize) -> isize;
    pub(super) fn ReleaseDC(hwnd: isize, hdc: isize) -> i32;
    pub(super) fn GetPixel(hdc: isize, x: i32, y: i32) -> u32;
    pub(super) fn GetWindowLongPtrW(hwnd: isize, index: i32) -> isize;
    pub(super) fn SetWindowLongPtrW(hwnd: isize, index: i32, value: isize) -> isize;
    pub(super) fn SetWindowPos(
        hwnd: isize,
        insert_after: isize,
        x: i32,
        y: i32,
        cx: i32,
        cy: i32,
        flags: u32,
    ) -> i32;
    pub(super) fn GetWindow(hwnd: isize, cmd: u32) -> isize;
    pub(super) fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
    pub(super) fn GetWindowPlacement(hwnd: isize, place: *mut WindowPlacement) -> i32;
    pub(super) fn SetWindowPlacement(hwnd: isize, place: *const WindowPlacement) -> i32;
    pub(super) fn DefWindowProcW(hwnd: isize, msg: u32, wparam: usize, lparam: isize) -> isize;
    pub(super) fn RegisterClassExW(class: *const WndClassEx) -> u16;
    pub(super) fn RegisterWindowMessageW(name: *const u16) -> u32;
    pub(super) fn CreateWindowExW(
        ex: u32,
        class: *const u16,
        title: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: isize,
        menu: isize,
        instance: isize,
        param: *const u8,
    ) -> isize;
    pub(super) fn DestroyWindow(hwnd: isize) -> i32;
    pub(super) fn PeekMessageW(msg: *mut u8, hwnd: isize, min: u32, max: u32, remove: u32) -> i32;
    pub(super) fn TranslateMessage(msg: *const u8) -> i32;
    pub(super) fn DispatchMessageW(msg: *const u8) -> isize;
    pub(super) fn MsgWaitForMultipleObjectsEx(
        count: u32,
        handles: *const isize,
        millis: u32,
        wake_mask: u32,
        flags: u32,
    ) -> u32;
    pub(super) fn SetWinEventHook(
        event_min: u32,
        event_max: u32,
        hmod_win_event_proc: isize,
        pfn_win_event_proc: WinEventProc,
        id_process: u32,
        id_thread: u32,
        flags: u32,
    ) -> isize;
    pub(super) fn UnhookWinEvent(hook: isize) -> i32;
    pub(super) fn DrawTextW(hdc: isize, text: *const u16, cch: i32, rect: *mut Rect, format: u32)
        -> i32;
    pub(super) fn UpdateLayeredWindow(
        hwnd: isize,
        dst_dc: isize,
        dst: *const Point,
        size: *const WinSize,
        src_dc: isize,
        src: *const Point,
        key: u32,
        blend: *const Blend,
        flags: u32,
    ) -> i32;
}

#[link(name = "gdi32")]
extern "system" {
    pub(super) fn CreateCompatibleDC(hdc: isize) -> isize;
    pub(super) fn DeleteDC(hdc: isize) -> i32;
    pub(super) fn CreateDIBSection(
        hdc: isize,
        info: *const BitmapInfoHeader,
        usage: u32,
        bits: *mut *mut u8,
        section: isize,
        offset: u32,
    ) -> isize;
    pub(super) fn SelectObject(hdc: isize, object: isize) -> isize;
    pub(super) fn DeleteObject(object: isize) -> i32;
    pub(super) fn CreateFontW(
        height: i32,
        width: i32,
        escapement: i32,
        orientation: i32,
        weight: i32,
        italic: u32,
        underline: u32,
        strike: u32,
        charset: u32,
        out_precision: u32,
        clip_precision: u32,
        quality: u32,
        pitch: u32,
        face: *const u16,
    ) -> isize;
    pub(super) fn GetTextFaceW(hdc: isize, cch: i32, face: *mut u16) -> i32;
    pub(super) fn SetBkMode(hdc: isize, mode: i32) -> i32;
    pub(super) fn SetTextColor(hdc: isize, color: u32) -> u32;
    pub(super) fn GetDeviceCaps(hdc: isize, index: i32) -> i32;
    pub(super) fn GetStockObject(object: i32) -> isize;
}

#[link(name = "dwmapi")]
extern "system" {
    pub(super) fn DwmGetWindowAttribute(hwnd: isize, attr: u32, value: *mut u32, size: u32) -> i32;
    pub(super) fn DwmSetWindowAttribute(
        hwnd: isize,
        attr: u32,
        value: *const u32,
        size: u32,
    ) -> i32;
}

#[link(name = "advapi32")]
extern "system" {
    pub(super) fn RegOpenKeyExW(
        key: isize,
        sub: *const u16,
        options: u32,
        sam: u32,
        result: *mut isize,
    ) -> i32;
    pub(super) fn RegQueryValueExW(
        key: isize,
        name: *const u16,
        reserved: *mut u32,
        kind: *mut u32,
        data: *mut u8,
        size: *mut u32,
    ) -> i32;
    pub(super) fn RegCloseKey(key: isize) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    pub(super) fn GetModuleHandleW(name: *const u16) -> isize;
    pub(super) fn GetProcAddress(module: isize, name: *const u8) -> *mut ();
    pub(super) fn GetLastError() -> u32;
    pub(super) fn CreateEventW(
        attr: *const u8,
        manual_reset: i32,
        initial_state: i32,
        name: *const u16,
    ) -> isize;
    pub(super) fn SetEvent(event: isize) -> i32;
}
