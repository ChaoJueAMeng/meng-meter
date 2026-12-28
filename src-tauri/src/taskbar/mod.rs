use tauri::AppHandle;

#[cfg(windows)]
mod detect;
#[cfg(windows)]
mod ffi;
#[cfg(windows)]
mod render;

#[cfg(windows)]
use std::sync::atomic::AtomicBool;

#[cfg(windows)]
static ALLOW_HIDE: AtomicBool = AtomicBool::new(false);

pub fn set_sources(cpu: bool, gpu: bool) {
    #[cfg(windows)]
    platform::set_sources(cpu, gpu);
    #[cfg(not(windows))]
    {
        let _ = (cpu, gpu);
    }
}

pub fn notify() {
    #[cfg(windows)]
    platform::notify();
}

pub fn shutdown() {
    #[cfg(windows)]
    platform::shutdown();
}

pub fn spawn(_app: AppHandle) {
    #[cfg(windows)]
    platform::spawn();
}

#[cfg(windows)]
mod platform {
    use super::detect::{
        background_is_light, keep_visible, measure, system_uses_light_theme, Spot, ThemeCache,
    };
    use super::ffi::*;
    use super::render::{
        create_font, fit_fonts, layout_columns, mm_to_px, move_window, paint, rounded_celsius,
        same_pixels, temp_text, text_color, Col, Dib, FontCache, Frame, Layout, Measured,
        ThemeHandle,
    };
    use super::ALLOW_HIDE;
    use crate::winutil::{self, wide};
    use std::cell::Cell;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::OnceLock;
    use std::thread;
    use std::time::{Duration, Instant};

    static CPU_ON: AtomicBool = AtomicBool::new(false);
    static GPU_ON: AtomicBool = AtomicBool::new(false);
    static SHUTDOWN: AtomicBool = AtomicBool::new(false);
    static WAKE_REQUESTED: AtomicBool = AtomicBool::new(false);
    static WAKE_EVENT: OnceLock<isize> = OnceLock::new();
    static TASKBAR_CREATED_MSG: OnceLock<u32> = OnceLock::new();

    thread_local! {
        static NEEDS_TICK: Cell<bool> = const { Cell::new(false) };
        static THEME_DIRTY: Cell<bool> = const { Cell::new(true) };
        static UXTHEME_DIRTY: Cell<bool> = const { Cell::new(false) };
        static FOLLOWUP_AT: Cell<Option<Instant>> = const { Cell::new(None) };
    }

    const IDLE_POLL_MS: u32 = 400;
    const DRAG_POLL_MS: u32 = 80;
    const FOLLOWUP_DELAY: Duration = Duration::from_millis(80);
    const THEME_TTL: Duration = Duration::from_secs(5);

    fn wake_event() -> isize {
        *WAKE_EVENT.get_or_init(|| unsafe {
            CreateEventW(std::ptr::null(), 0, 0, std::ptr::null())
        })
    }

    fn taskbar_created_msg() -> u32 {
        *TASKBAR_CREATED_MSG.get_or_init(|| unsafe {
            let name = wide("TaskbarCreated");
            RegisterWindowMessageW(name.as_ptr())
        })
    }

    pub fn notify() {
        WAKE_REQUESTED.store(true, Ordering::Release);
        let ev = wake_event();
        if ev != 0 {
            unsafe {
                SetEvent(ev);
            }
        }
    }

    pub fn set_sources(cpu: bool, gpu: bool) {
        let prev_cpu = CPU_ON.swap(cpu, Ordering::SeqCst);
        let prev_gpu = GPU_ON.swap(gpu, Ordering::SeqCst);
        if prev_cpu != cpu || prev_gpu != gpu {
            notify();
        }
    }

    pub fn shutdown() {
        SHUTDOWN.store(true, Ordering::SeqCst);
        notify();
    }

    pub fn spawn() {
        let _ = wake_event();
        thread::Builder::new()
            .name("meng-taskbar".into())
            .spawn(run)
            .ok();
    }

    fn run() {
        let _ = taskbar_created_msg();
        let event = wake_event();
        let mut live = Live::default();
        let mut next_tick = Instant::now();
        loop {
            drain_messages();
            if SHUTDOWN.load(Ordering::Acquire) {
                break;
            }
            let active = CPU_ON.load(Ordering::Acquire) || GPU_ON.load(Ordering::Acquire);
            if !active {
                NEEDS_TICK.set(false);
                WAKE_REQUESTED.store(false, Ordering::Release);
                live.unhook();
                live.destroy();
                drain_messages();
                if CPU_ON.load(Ordering::Acquire)
                    || GPU_ON.load(Ordering::Acquire)
                    || SHUTDOWN.load(Ordering::Acquire)
                {
                    next_tick = Instant::now();
                    continue;
                }
                let _ = wait_messages(event, INFINITE);
                next_tick = Instant::now();
                continue;
            }
            live.ensure_hook();
            let now = Instant::now();
            let followup_due = FOLLOWUP_AT.with(|cell| match cell.get() {
                Some(deadline) if now >= deadline => {
                    cell.set(None);
                    true
                }
                _ => false,
            });
            let due = now >= next_tick
                || followup_due
                || NEEDS_TICK.replace(false)
                || WAKE_REQUESTED.swap(false, Ordering::AcqRel);
            if due {
                live.tick();
                // Immediately service any messages that arrived during tick().
                drain_messages();
                if SHUTDOWN.load(Ordering::Acquire) {
                    break;
                }
                let interval = if winutil::primary_button_down() {
                    Duration::from_millis(DRAG_POLL_MS as u64)
                } else {
                    Duration::from_millis(IDLE_POLL_MS as u64)
                };
                next_tick = Instant::now() + interval;
            }
            if NEEDS_TICK.get() || WAKE_REQUESTED.load(Ordering::Acquire) {
                continue;
            }
            let timeout = next_wait_ms(next_tick);
            let wait = wait_messages(event, timeout);
            if wait == WAIT_OBJECT_0 {
                next_tick = Instant::now();
            }
        }
        live.unhook();
        live.destroy();
    }

    fn next_wait_ms(next_tick: Instant) -> u32 {
        let now = Instant::now();
        let mut target = next_tick;
        FOLLOWUP_AT.with(|cell| {
            if let Some(deadline) = cell.get() {
                if deadline < target {
                    target = deadline;
                }
            }
        });
        if now >= target {
            0
        } else {
            let rem = target.saturating_duration_since(now).as_millis() as u32;
            rem.clamp(1, IDLE_POLL_MS)
        }
    }

    fn wait_messages(event: isize, timeout_ms: u32) -> u32 {
        if timeout_ms == 0 {
            return 0x0000_0102;
        }
        unsafe {
            if event != 0 {
                let handles = [event];
                MsgWaitForMultipleObjectsEx(
                    1,
                    handles.as_ptr(),
                    timeout_ms,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                )
            } else {
                MsgWaitForMultipleObjectsEx(
                    0,
                    std::ptr::null(),
                    timeout_ms,
                    QS_ALLINPUT,
                    MWMO_INPUTAVAILABLE,
                )
            }
        }
    }

    #[derive(Default)]
    struct Live {
        hwnd: isize,
        shown: bool,
        fg_hook: isize,
        frame: Option<Frame>,
        measured: Option<Measured>,
        fonts: Option<FontCache>,
        dib: Option<(i32, i32, Dib)>,
        uxtheme: Option<ThemeHandle>,
        theme: Option<ThemeCache>,
    }

    impl Drop for Live {
        fn drop(&mut self) {
            self.unhook();
            self.destroy();
        }
    }

    impl Live {
        fn ensure_hook(&mut self) {
            if self.fg_hook != 0 {
                return;
            }
            unsafe {
                self.fg_hook = SetWinEventHook(
                    EVENT_SYSTEM_FOREGROUND,
                    EVENT_SYSTEM_FOREGROUND,
                    0,
                    win_event_proc,
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                );
            }
        }

        fn unhook(&mut self) {
            if self.fg_hook != 0 {
                unsafe {
                    UnhookWinEvent(self.fg_hook);
                }
                self.fg_hook = 0;
            }
            FOLLOWUP_AT.with(|cell| cell.set(None));
        }

        fn tick(&mut self) {
            self.forget_dead_window();
            let Some(spot) = measure() else {
                self.hide();
                return;
            };
            let light = self.is_light_theme(&spot);
            let mut cols = Vec::with_capacity(2);
            if GPU_ON.load(Ordering::Acquire) {
                let shown = rounded_celsius(crate::gpu::selected_celsius());
                cols.push(Col {
                    text: temp_text(shown),
                    label: "GPU温度".to_string(),
                    color: text_color(shown, light),
                });
            }
            if CPU_ON.load(Ordering::Acquire) {
                let shown = rounded_celsius(crate::cputemp::celsius());
                cols.push(Col {
                    text: temp_text(shown),
                    label: "CPU温度".to_string(),
                    color: text_color(shown, light),
                });
            }
            if cols.is_empty() {
                self.hide();
                return;
            }
            let layout = self.layout_for(&cols, spot.dpi, spot.h);
            let frame = Frame {
                cols,
                x: spot
                    .tray_left
                    .saturating_sub(layout.w)
                    .saturating_sub(mm_to_px(spot.dpi, 1)),
                y: spot.y,
                w: layout.w,
                h: spot.h,
                dpi: spot.dpi,
            };
            if self.hwnd == 0 {
                self.hwnd = create_window(frame.x, frame.y, frame.w, frame.h, spot.taskbar);
                if self.hwnd == 0 {
                    return;
                }
            }
            if self
                .frame
                .as_ref()
                .is_some_and(|prev| same_pixels(prev, &frame))
            {
                if self
                    .frame
                    .as_ref()
                    .is_some_and(|prev| prev.x != frame.x || prev.y != frame.y)
                {
                    move_window(self.hwnd, frame.x, frame.y);
                }
                self.frame = Some(frame);
                self.reveal(spot.taskbar, spot.foreground);
                return;
            }
            let hwnd = self.hwnd;
            let (temp_font, label_font) = self.fonts_for(layout.temp_px, layout.label_px, frame.dpi);
            let uxtheme = self.uxtheme_for(hwnd);
            let ok = {
                let Some(dib) = self.dib_for(frame.w, frame.h) else {
                    return;
                };
                paint(hwnd, dib, uxtheme, &frame, &layout, temp_font, label_font)
            };
            if ok {
                self.frame = Some(frame);
                self.reveal(spot.taskbar, spot.foreground);
            }
        }

        fn is_light_theme(&mut self, spot: &Spot) -> bool {
            let dirty = THEME_DIRTY.replace(false);
            if !dirty {
                if let Some(cache) = &self.theme {
                    if cache.checked_at.elapsed() < THEME_TTL {
                        return cache.light;
                    }
                }
            }
            let light = system_uses_light_theme().unwrap_or_else(|| {
                background_is_light(spot.tray_left.saturating_add(8), spot.y, spot.h)
            });
            self.theme = Some(ThemeCache {
                light,
                checked_at: Instant::now(),
            });
            light
        }

        fn fonts_for(&mut self, temp_px: i32, label_px: i32, dpi: i32) -> (isize, isize) {
            let reuse = self
                .fonts
                .as_ref()
                .is_some_and(|f| f.temp_px == temp_px && f.label_px == label_px && f.dpi == dpi);
            if !reuse {
                self.fonts = Some(FontCache {
                    temp_px,
                    label_px,
                    dpi,
                    temp_font: create_font(temp_px, dpi, FW_SEMIBOLD),
                    label_font: create_font(label_px, dpi, FW_NORMAL),
                });
            }
            let cache = self.fonts.as_ref().unwrap();
            (cache.temp_font, cache.label_font)
        }

        fn dib_for(&mut self, w: i32, h: i32) -> Option<&Dib> {
            let reuse = self
                .dib
                .as_ref()
                .is_some_and(|(dw, dh, _)| *dw == w && *dh == h);
            if !reuse {
                self.dib = Dib::new(w, h).map(|dib| (w, h, dib));
            }
            self.dib.as_ref().map(|(_, _, dib)| dib)
        }

        fn uxtheme_for(&mut self, hwnd: isize) -> isize {
            let dirty = UXTHEME_DIRTY.replace(false);
            let reuse = !dirty && self.uxtheme.as_ref().is_some_and(|t| t.hwnd == hwnd);
            if !reuse {
                self.uxtheme = None;
                if let Some(api) = theme_api() {
                    let class = wide("TASKBAND");
                    let handle = unsafe { (api.open)(hwnd, class.as_ptr()) };
                    if handle != 0 {
                        self.uxtheme = Some(ThemeHandle { hwnd, handle });
                    }
                }
            }
            self.uxtheme.as_ref().map(|t| t.handle).unwrap_or(0)
        }

        fn forget_dead_window(&mut self) {
            if self.hwnd != 0 && unsafe { IsWindow(self.hwnd) } == 0 {
                self.hwnd = 0;
                self.shown = false;
                self.frame = None;
                self.uxtheme = None;
            }
        }

        fn layout_for(&mut self, cols: &[Col], dpi: i32, tray_h: i32) -> Layout {
            let key: Vec<(String, String)> = cols
                .iter()
                .map(|col| (col.text.clone(), col.label.clone()))
                .collect();
            if let Some(prev) = &self.measured {
                if prev.cols == key && prev.dpi == dpi && prev.tray_h == tray_h {
                    return prev.layout.clone();
                }
            }
            let spec = fit_fonts(dpi, tray_h);
            let (temp_font, label_font) = self.fonts_for(spec.temp_px, spec.label_px, dpi);
            let layout = layout_columns(cols, dpi, spec, temp_font, label_font);
            self.measured = Some(Measured {
                cols: key,
                dpi,
                tray_h,
                layout: layout.clone(),
            });
            layout
        }

        fn hide(&mut self) {
            if self.hwnd == 0 || !self.shown {
                return;
            }
            ALLOW_HIDE.store(true, Ordering::SeqCst);
            unsafe { ShowWindow(self.hwnd, SW_HIDE) };
            ALLOW_HIDE.store(false, Ordering::SeqCst);
            self.shown = false;
        }

        fn reveal(&mut self, taskbar: isize, foreground: isize) {
            if self.hwnd == 0 {
                return;
            }
            if !self.shown {
                unsafe { ShowWindow(self.hwnd, SW_SHOWNOACTIVATE) };
                self.shown = true;
            }
            keep_visible(self.hwnd, taskbar, foreground);
        }

        fn destroy(&mut self) {
            if self.hwnd != 0 {
                unsafe {
                    if IsWindow(self.hwnd) != 0 {
                        ALLOW_HIDE.store(true, Ordering::SeqCst);
                        DestroyWindow(self.hwnd);
                        ALLOW_HIDE.store(false, Ordering::SeqCst);
                    }
                }
                self.hwnd = 0;
            }
            self.shown = false;
            self.frame = None;
            self.measured = None;
            self.fonts = None;
            self.dib = None;
            self.uxtheme = None;
        }
    }

    fn create_window(x: i32, y: i32, w: i32, h: i32, taskbar: isize) -> isize {
        if !ensure_class() {
            return 0;
        }
        unsafe {
            let class = wide(CLASS_NAME);
            let title = wide("");
            let ex = WS_EX_LAYERED
                | WS_EX_TOOLWINDOW
                | WS_EX_TOPMOST
                | WS_EX_TRANSPARENT
                | WS_EX_NOACTIVATE;
            let style = WS_POPUP | WS_CLIPSIBLINGS | WS_CLIPCHILDREN;
            // Own by Shell_TrayWnd so DWM atomically keeps us above the taskbar with zero
            // flicker during tray drags; our MsgWaitForMultipleObjectsEx(MWMO_INPUTAVAILABLE)
            // loop services inter-thread messages in <0.1ms so explorer.exe never stalls.
            let hwnd = CreateWindowExW(
                ex,
                class.as_ptr(),
                title.as_ptr(),
                style,
                x,
                y,
                w,
                h,
                taskbar,
                0,
                GetModuleHandleW(std::ptr::null()),
                std::ptr::null(),
            );
            if hwnd != 0 && taskbar != 0 {
                SetWindowLongPtrW(hwnd, GWLP_HWNDPARENT, taskbar);
            }
            hwnd
        }
    }

    fn ensure_class() -> bool {
        static READY: AtomicBool = AtomicBool::new(false);
        if READY.load(Ordering::SeqCst) {
            return true;
        }
        if register_class() {
            READY.store(true, Ordering::SeqCst);
            true
        } else {
            false
        }
    }

    fn register_class() -> bool {
        unsafe {
            let class = wide(CLASS_NAME);
            let wc = WndClassEx {
                size: std::mem::size_of::<WndClassEx>() as u32,
                style: 0,
                wnd_proc: wnd_proc as *const () as isize,
                cls_extra: 0,
                wnd_extra: 0,
                instance: GetModuleHandleW(std::ptr::null()),
                icon: 0,
                cursor: 0,
                background: 0,
                menu: std::ptr::null(),
                class: class.as_ptr(),
                icon_sm: 0,
            };
            if RegisterClassExW(&wc) != 0 {
                return true;
            }
            GetLastError() == ERROR_CLASS_ALREADY_EXISTS
        }
    }

    fn drain_messages() {
        unsafe {
            let mut msg = MsgBuf { bytes: [0; 64] };
            while PeekMessageW(std::ptr::from_mut(&mut msg).cast(), 0, 0, 0, PM_REMOVE) != 0 {
                TranslateMessage(std::ptr::from_ref(&msg).cast());
                DispatchMessageW(std::ptr::from_ref(&msg).cast());
            }
        }
    }

    unsafe extern "system" fn win_event_proc(
        _hook: isize,
        _event: u32,
        _hwnd: isize,
        _id_object: i32,
        _id_child: i32,
        _event_thread: u32,
        _event_time: u32,
    ) {
        NEEDS_TICK.set(true);
        FOLLOWUP_AT.with(|cell| cell.set(Some(Instant::now() + FOLLOWUP_DELAY)));
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: isize,
        msg: u32,
        wparam: usize,
        lparam: isize,
    ) -> isize {
        if msg == WM_SETTINGCHANGE {
            THEME_DIRTY.set(true);
            UXTHEME_DIRTY.set(true);
            NEEDS_TICK.set(true);
        } else if msg == WM_THEMECHANGED {
            UXTHEME_DIRTY.set(true);
            NEEDS_TICK.set(true);
        } else if msg == WM_DISPLAYCHANGE
            || msg == WM_DPICHANGED
            || (taskbar_created_msg() != 0 && msg == taskbar_created_msg())
        {
            NEEDS_TICK.set(true);
        }
        if !ALLOW_HIDE.load(Ordering::SeqCst) {
            match msg {
                WM_WINDOWPOSCHANGING if lparam != 0 => {
                    let pos = &mut *(lparam as *mut WindowPos);
                    if pos.flags & SWP_HIDEWINDOW != 0 {
                        pos.flags = (pos.flags & !SWP_HIDEWINDOW) | SWP_SHOWWINDOW;
                    }
                    if pos.x <= -30_000 || pos.y <= -30_000 {
                        pos.flags |= SWP_NOMOVE | SWP_NOSIZE;
                    }
                }
                WM_SHOWWINDOW if wparam == 0 => return 0,
                WM_SYSCOMMAND if wparam & 0xFFF0 == SC_MINIMIZE => return 0,
                _ => {}
            }
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}
