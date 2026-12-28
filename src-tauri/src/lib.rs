use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs;
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};
use sysinfo::{Networks, System};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::window::Color;
use tauri::{
    AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, PhysicalPosition, RunEvent, State,
    WebviewWindow, Wry,
};

mod cputemp;
mod fps;
mod gpu;
mod instance;
mod journal;
mod overlay;
mod settings;
mod taskbar;
mod trayicon;
mod windows;
mod xlsx;

const NO_FPS_W: f64 = 198.0;
const FPS_W: f64 = 227.0;
const EXP_H: f64 = 67.0;
const COL_W: f64 = 12.0;
const SNAP_PX: i32 = 16;
const ANIM_MS: u64 = 240;
const ANIM_STEP_MS: u64 = 12;

#[derive(Clone, Copy)]
enum Dock {
    Left,
    Right,
}

#[derive(Clone, Copy)]
struct Drag {
    offset_x: i32,
    offset_y: i32,
}

struct FpsMenus {
    tray_lock: MenuItem<Wry>,
    ball_lock: MenuItem<Wry>,
    tray_visible: MenuItem<Wry>,
    ball_visible: MenuItem<Wry>,
    popup: Menu<Wry>,
}

struct MeterState {
    sys: Mutex<System>,
    networks: Mutex<Networks>,
    last_net_at: Mutex<Instant>,
    drag: Mutex<Option<Drag>>,
    dock: Mutex<Option<Dock>>,
    expanded: Mutex<bool>,
    hover: Mutex<bool>,
    hover_gen: Mutex<u64>,
    anim_id: Mutex<u64>,
    menu_open: Mutex<bool>,
    settings: Mutex<settings::Settings>,
    fps: Mutex<fps::Meter>,
    menus: Mutex<Option<FpsMenus>>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Stats {
    mem_percent: f64,
    up_bps: f64,
    down_bps: f64,
    cpu_c: Option<f64>,
    gpu_c: Option<f64>,
    fps: Option<f64>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct OverlayReadout {
    cpu_c: Option<f64>,
    gpu_c: Option<f64>,
    fps: Option<f64>,
}

#[derive(Serialize, Deserialize, Clone)]
struct Layout {
    x: i32,
    y: i32,
    dock: Option<String>,
}

#[cfg(windows)]
mod wininput {
    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[link(name = "user32")]
    extern "system" {
        fn GetAsyncKeyState(v_key: i32) -> i16;
        fn GetCursorPos(point: *mut Point) -> i32;
    }

    pub fn left_down() -> bool {
        unsafe { GetAsyncKeyState(0x01) < 0 }
    }

    pub fn cursor_pos() -> Option<(i32, i32)> {
        let mut pt = Point { x: 0, y: 0 };
        let ok = unsafe { GetCursorPos(&mut pt) };
        (ok != 0).then_some((pt.x, pt.y))
    }
}

#[cfg(not(windows))]
mod wininput {
    pub fn left_down() -> bool {
        false
    }

    pub fn cursor_pos() -> Option<(i32, i32)> {
        None
    }
}

pub(crate) struct HostReading {
    mem_percent: f64,
    cpu_c: Option<f64>,
    gpu_c: Option<f64>,
}

pub(crate) fn host_reading(app: &AppHandle) -> Option<HostReading> {
    let state = app.state::<MeterState>();
    let mem_percent = {
        let mut sys = state.sys.lock().ok()?;
        memory_percent(&mut sys)
    };
    Some(HostReading {
        mem_percent,
        cpu_c: cputemp::sample_now(),
        gpu_c: gpu::sample_now(),
    })
}

fn memory_percent(sys: &mut System) -> f64 {
    sys.refresh_memory();
    let total = sys.total_memory() as f64;
    let avail = sys.available_memory() as f64;
    if total > 0.0 {
        ((total - avail) / total) * 100.0
    } else {
        0.0
    }
}

pub(crate) fn skip_iface(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.contains("loopback")
        || n.contains("teredo")
        || n.contains("isatap")
        || n.contains("bluetooth")
        || n == "lo"
}

fn main_window(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window("main")
}

fn on_main(app: &AppHandle, f: impl FnOnce() + Send + 'static) {
    let _ = app.run_on_main_thread(f);
}

fn layout_path(app: &AppHandle) -> Option<std::path::PathBuf> {
    let dir = app.path().app_config_dir().ok()?;
    Some(dir.join("layout.json"))
}

fn save_layout(app: &AppHandle, state: &MeterState) {
    let Some(win) = main_window(app) else {
        return;
    };
    let Ok(pos) = win.outer_position() else {
        return;
    };
    let dock = state.dock.lock().ok().and_then(|g| {
        (*g).map(|d| match d {
            Dock::Left => "left".to_string(),
            Dock::Right => "right".to_string(),
        })
    });
    let layout = Layout {
        x: pos.x,
        y: pos.y,
        dock,
    };
    if let Some(path) = layout_path(app) {
        if let Some(dir) = path.parent() {
            let _ = fs::create_dir_all(dir);
        }
        if let Ok(bytes) = serde_json::to_vec(&layout) {
            let _ = fs::write(path, bytes);
        }
    }
}

fn load_layout(app: &AppHandle) -> Option<Layout> {
    let path = layout_path(app)?;
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn show_fps(state: &MeterState) -> bool {
    state
        .settings
        .lock()
        .ok()
        .map(|settings| settings.show_fps)
        .unwrap_or(true)
}

fn expanded_size(state: &MeterState) -> (f64, f64) {
    (if show_fps(state) { FPS_W } else { NO_FPS_W }, EXP_H)
}

fn overlay_locked(state: &MeterState) -> bool {
    state
        .settings
        .lock()
        .ok()
        .map(|settings| settings.overlay_locked)
        .unwrap_or(true)
}

fn lock_label(locked: bool) -> &'static str {
    if locked {
        "解锁悬浮组件"
    } else {
        "锁定悬浮组件"
    }
}

fn overlay_visible(state: &MeterState) -> bool {
    state
        .settings
        .lock()
        .ok()
        .map(|settings| settings.overlay_visible)
        .unwrap_or(true)
}

fn visible_label(visible: bool) -> &'static str {
    if visible {
        "隐藏悬浮组件"
    } else {
        "显示悬浮组件"
    }
}

fn sync_overlay_menus(state: &MeterState) {
    let lock = lock_label(overlay_locked(state));
    let visible = visible_label(overlay_visible(state));
    let Ok(menus) = state.menus.lock() else {
        return;
    };
    let Some(menus) = menus.as_ref() else {
        return;
    };
    let _ = menus.tray_lock.set_text(lock);
    let _ = menus.ball_lock.set_text(lock);
    let _ = menus.tray_visible.set_text(visible);
    let _ = menus.ball_visible.set_text(visible);
}

fn sync_samplers(state: &MeterState, settings: &settings::Settings) {
    if !settings.configured {
        cputemp::set_active(false);
        gpu::set_active(false);
        if let Ok(mut meter) = state.fps.lock() {
            meter.set_active(false);
        }
        return;
    }
    let overlay_cpu = settings.overlay_visible && (settings.overlay_cpu || !settings.overlay_locked);
    let overlay_gpu = settings.overlay_visible && (settings.overlay_gpu || !settings.overlay_locked);
    let overlay_fps = settings.overlay_visible && (settings.overlay_fps || !settings.overlay_locked);

    cputemp::set_active(settings.floating || settings.taskbar_temp || overlay_cpu);
    gpu::set_active(settings.taskbar_gpu || overlay_gpu);
    if let Ok(mut meter) = state.fps.lock() {
        meter.set_active((settings.floating && settings.show_fps) || overlay_fps);
    }
}

fn publish_settings(
    app: &AppHandle,
    state: &MeterState,
    settings: settings::Settings,
) -> Result<(), String> {
    settings::save(app, &settings)?;
    let prev = state.settings.lock().ok().map(|mut guard| {
        let old = guard.clone();
        *guard = settings.clone();
        old
    });
    let prev_ref = prev.as_ref().filter(|p| p.configured);
    settings::apply(app, prev_ref, &settings);
    sync_samplers(state, &settings);
    sync_overlay_menus(state);
    emit_fps_display(app, settings.show_fps);
    let _ = app.emit("overlay-lock", settings.overlay_locked);
    let _ = app.emit("overlay-visible", settings.overlay_visible);
    Ok(())
}

fn emit_fps_display(app: &AppHandle, show: bool) {
    if let Some(win) = main_window(app) {
        let mode = if show { "on" } else { "off" };
        let _ = win.eval(format!("document.documentElement.dataset.fps='{mode}'"));
    }
    let _ = app.emit("fps-display", show);
}

fn menu_anchor(win: &WebviewWindow) -> Option<LogicalPosition<f64>> {
    let cursor = win.cursor_position().ok()?;
    let origin = win.outer_position().ok()?;
    let size = win.outer_size().ok()?;
    let scale = win.scale_factor().unwrap_or(1.0).max(0.01);
    let width = size.width as f64 / scale;
    let height = size.height as f64 / scale;
    let x = ((cursor.x - origin.x as f64) / scale).clamp(0.0, width);
    Some(LogicalPosition::new(x, height))
}

fn ease_out_cubic(t: f64) -> f64 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
}

fn lerp_i(a: i32, b: i32, t: f64) -> i32 {
    (a as f64 + (b as f64 - a as f64) * t).round() as i32
}

fn bump_anim(state: &MeterState) -> u64 {
    if let Ok(mut g) = state.anim_id.lock() {
        *g += 1;
        *g
    } else {
        0
    }
}

fn emit_mode(win: &WebviewWindow, expanded: bool, dock: Option<Dock>) {
    let mode = match (expanded, dock) {
        (false, Some(Dock::Left)) => "collapsed-left",
        (false, Some(Dock::Right)) => "collapsed-right",
        _ => "expanded",
    };
    let _ = win.emit("mode", mode);
}

fn apply_mode(app: &AppHandle, state: &MeterState, expanded: bool) {
    if let Ok(mut g) = state.expanded.lock() {
        *g = expanded;
    }
    let Some(win) = main_window(app) else {
        return;
    };
    let scale = win.scale_factor().unwrap_or(1.0);
    let dock = state.dock.lock().ok().and_then(|g| *g);
    let Ok(pos) = win.outer_position() else {
        return;
    };
    let Ok(size) = win.outer_size() else {
        return;
    };

    let (exp_w, exp_h) = expanded_size(state);
    let full_w = (exp_w * scale).round() as i32;
    let full_h = (exp_h * scale).round() as i32;
    let peek = (COL_W * scale).round() as i32;
    let cy = pos.y + size.height as i32 / 2;
    let mut new_y = cy - full_h / 2;

    let monitor = win.current_monitor().ok().flatten();
    if let Some(m) = &monitor {
        let top = m.position().y;
        let bottom = top + m.size().height as i32;
        new_y = new_y.clamp(top, (bottom - full_h).max(top));
    }

    let new_x = match (expanded, dock) {
        (false, Some(Dock::Right)) => monitor
            .as_ref()
            .map(|m| m.position().x + m.size().width as i32 - peek)
            .unwrap_or(pos.x + size.width as i32 - peek),
        (false, Some(Dock::Left)) => monitor
            .as_ref()
            .map(|m| m.position().x - (full_w - peek))
            .unwrap_or(pos.x),
        (true, Some(Dock::Right)) => monitor
            .as_ref()
            .map(|m| m.position().x + m.size().width as i32 - full_w)
            .unwrap_or(pos.x + size.width as i32 - full_w),
        (true, Some(Dock::Left)) => monitor.as_ref().map(|m| m.position().x).unwrap_or(pos.x),
        _ => pos.x,
    };

    let _ = win.set_size(LogicalSize::new(exp_w, exp_h));
    let id = bump_anim(state);
    let from_x = pos.x;
    let from_y = pos.y;
    let animate = dock.is_some() && ((from_x - new_x).abs() > 2 || (from_y - new_y).abs() > 2);

    if !animate {
        if from_x != new_x || from_y != new_y {
            let _ = win.set_position(PhysicalPosition::new(new_x, new_y));
        }
        emit_mode(&win, expanded, dock);
        return;
    }

    if expanded {
        emit_mode(&win, true, dock);
    }

    let app2 = app.clone();
    thread::spawn(move || {
        let frames = (ANIM_MS / ANIM_STEP_MS).max(1);
        for i in 1..=frames {
            thread::sleep(Duration::from_millis(ANIM_STEP_MS));
            let st = app2.state::<MeterState>();
            if st.anim_id.lock().ok().map(|g| *g) != Some(id) {
                return;
            }
            let t = ease_out_cubic(i as f64 / frames as f64);
            let x = lerp_i(from_x, new_x, t);
            let y = lerp_i(from_y, new_y, t);
            let app3 = app2.clone();
            on_main(&app2, move || {
                if let Some(win) = main_window(&app3) {
                    let _ = win.set_position(PhysicalPosition::new(x, y));
                }
            });
        }
        let app3 = app2.clone();
        on_main(&app2, move || {
            let st = app3.state::<MeterState>();
            if st.anim_id.lock().ok().map(|g| *g) != Some(id) {
                return;
            }
            if let Some(win) = main_window(&app3) {
                let _ = win.set_position(PhysicalPosition::new(new_x, new_y));
                emit_mode(&win, expanded, dock);
            }
        });
    });
}

fn snap_if_needed(app: &AppHandle, state: &MeterState) {
    let Some(win) = main_window(app) else {
        return;
    };
    let Ok(pos) = win.outer_position() else {
        return;
    };
    let Ok(size) = win.outer_size() else {
        return;
    };
    let Some(m) = win.current_monitor().ok().flatten() else {
        return;
    };
    let mx = m.position().x;
    let mw = m.size().width as i32;
    let right = pos.x + size.width as i32;
    let mon_right = mx + mw;
    let hovering = state.hover.lock().ok().map(|g| *g).unwrap_or(false);

    if pos.x - mx <= SNAP_PX {
        if let Ok(mut g) = state.dock.lock() {
            *g = Some(Dock::Left);
        }
        apply_mode(app, state, hovering);
    } else if mon_right - right <= SNAP_PX {
        if let Ok(mut g) = state.dock.lock() {
            *g = Some(Dock::Right);
        }
        apply_mode(app, state, hovering);
    } else {
        if let Ok(mut g) = state.dock.lock() {
            *g = None;
        }
        apply_mode(app, state, true);
    }
}

#[tauri::command]
fn get_stats(state: State<MeterState>) -> Stats {
    let mem_percent = {
        let mut sys = state.sys.lock().unwrap();
        memory_percent(&mut sys)
    };

    let mut nets = state.networks.lock().unwrap();
    nets.refresh(true);

    let mut last_at = state.last_net_at.lock().unwrap();
    let dt = last_at.elapsed().as_secs_f64().max(0.05);
    *last_at = Instant::now();

    let mut down = 0u64;
    let mut up = 0u64;
    for (name, data) in nets.iter() {
        if skip_iface(name) {
            continue;
        }
        down += data.received();
        up += data.transmitted();
    }

    let cpu_c = cputemp::celsius().or_else(cputemp::sample_now);

    let fps = if show_fps(&state) {
        state
            .fps
            .lock()
            .ok()
            .and_then(|meter| meter.frames_per_sec())
    } else {
        None
    };

    Stats {
        mem_percent,
        up_bps: up as f64 / dt,
        down_bps: down as f64 / dt,
        cpu_c,
        gpu_c: gpu::selected_celsius(),
        fps,
    }
}

#[tauri::command]
fn get_overlay_stats(state: State<MeterState>) -> OverlayReadout {
    overlay_readout(&state, true, true, true)
}

#[tauri::command]
fn get_mode(state: State<MeterState>) -> String {
    let expanded = state.expanded.lock().ok().map(|g| *g).unwrap_or(true);
    let dock = state.dock.lock().ok().and_then(|g| *g);
    match (expanded, dock) {
        (false, Some(Dock::Left)) => "collapsed-left".into(),
        (false, Some(Dock::Right)) => "collapsed-right".into(),
        _ => "expanded".into(),
    }
}

fn cursor_inside(win: &WebviewWindow, state: &MeterState) -> bool {
    let Ok(pos) = win.outer_position() else {
        return false;
    };
    let Ok(size) = win.outer_size() else {
        return false;
    };
    let Ok(cursor) = win.cursor_position() else {
        return false;
    };
    let scale = win.scale_factor().unwrap_or(1.0);
    let peek = (COL_W * scale).round() as i32;
    let pad = 8;
    let expanded = state.expanded.lock().ok().map(|g| *g).unwrap_or(true);
    let dock = state.dock.lock().ok().and_then(|g| *g);
    let x = cursor.x as i32;
    let y = cursor.y as i32;
    let (x0, x1) = if !expanded {
        match dock {
            Some(Dock::Right) => (pos.x - pad, pos.x + peek + pad),
            Some(Dock::Left) => {
                let right = pos.x + size.width as i32;
                (right - peek - pad, right + pad)
            }
            None => (pos.x - pad, pos.x + size.width as i32 + pad),
        }
    } else {
        (pos.x - pad, pos.x + size.width as i32 + pad)
    };
    x >= x0 && x < x1 && y >= pos.y - pad && y < pos.y + size.height as i32 + pad
}

fn menu_open(state: &MeterState) -> bool {
    state
        .menu_open
        .lock()
        .ok()
        .map(|open| *open)
        .unwrap_or(false)
}

fn bump_hover_gen(state: &MeterState) -> u64 {
    if let Ok(mut g) = state.hover_gen.lock() {
        *g = g.wrapping_add(1);
        *g
    } else {
        0
    }
}

fn apply_hover(app: &AppHandle, state: &MeterState, hover: bool) {
    if menu_open(state) {
        if let Ok(mut g) = state.hover.lock() {
            *g = true;
        }
        bump_hover_gen(state);
        return;
    }
    let prev = state.hover.lock().ok().map(|mut g| {
        let old = *g;
        *g = hover;
        old
    });
    let gen = bump_hover_gen(state);
    if state.drag.lock().ok().and_then(|g| *g).is_some() {
        return;
    }
    let docked = state.dock.lock().ok().and_then(|g| *g).is_some();
    if !docked {
        let is_expanded = state.expanded.lock().ok().map(|g| *g).unwrap_or(true);
        if !is_expanded {
            apply_mode(app, state, true);
        }
        return;
    }
    if hover {
        let is_expanded = state.expanded.lock().ok().map(|g| *g).unwrap_or(false);
        if !is_expanded || prev != Some(true) {
            apply_mode(app, state, true);
        }
        return;
    }

    let app2 = app.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(400));
        let app3 = app2.clone();
        on_main(&app2, move || {
            let st = app3.state::<MeterState>();
            if st.hover_gen.lock().ok().map(|g| *g) != Some(gen) {
                return;
            }
            if st.hover.lock().ok().map(|g| *g).unwrap_or(true) {
                return;
            }
            if menu_open(&st) {
                return;
            }
            if st.drag.lock().ok().and_then(|g| *g).is_some() {
                return;
            }
            if st.dock.lock().ok().and_then(|g| *g).is_none() {
                return;
            }
            apply_mode(&app3, &st, false);
            save_layout(&app3, &st);
        });
    });
}

fn overlay_readout(
    state: &MeterState,
    need_cpu: bool,
    need_gpu: bool,
    need_fps: bool,
) -> OverlayReadout {
    OverlayReadout {
        cpu_c: if need_cpu { cputemp::celsius() } else { None },
        gpu_c: if need_gpu {
            gpu::selected_celsius()
        } else {
            None
        },
        fps: if need_fps {
            state
                .fps
                .lock()
                .ok()
                .and_then(|meter| meter.frames_per_sec())
        } else {
            None
        },
    }
}

fn spawn_overlay_pump(app: AppHandle) {
    thread::Builder::new()
        .name("meng-overlay-pump".into())
        .spawn(move || loop {
            thread::sleep(Duration::from_millis(500));
            let st = app.state::<MeterState>();
            let (configured, visible, locked, cpu_on, gpu_on, fps_on) = st
                .settings
                .lock()
                .map(|s| {
                    (
                        s.configured,
                        s.overlay_visible,
                        s.overlay_locked,
                        s.overlay_cpu,
                        s.overlay_gpu,
                        s.overlay_fps,
                    )
                })
                .unwrap_or((false, false, true, false, false, false));
            if !configured || !visible {
                continue;
            }
            let show_cpu = cpu_on || !locked;
            let show_gpu = gpu_on || !locked;
            let show_fps = fps_on || !locked;
            if !show_cpu && !show_gpu && !show_fps {
                continue;
            }
            let readout = overlay_readout(&st, show_cpu, show_gpu, show_fps);
            for (shown, label) in [
                (show_cpu, "overlay-cpu"),
                (show_gpu, "overlay-gpu"),
                (show_fps, "overlay-fps"),
            ] {
                if shown {
                    let _ = app.emit_to(label, "overlay-stats", &readout);
                }
            }
        })
        .ok();
}

fn spawn_hover_watcher(app: AppHandle) {
    thread::Builder::new()
        .name("meng-hover".into())
        .spawn(move || {
            thread::sleep(Duration::from_millis(800));
            loop {
                let st = app.state::<MeterState>();
                let floating = st
                    .settings
                    .lock()
                    .ok()
                    .map(|s| s.configured && s.floating)
                    .unwrap_or(false);
                let docked = st.dock.lock().ok().and_then(|g| *g).is_some();
                if !floating || !docked {
                    thread::sleep(Duration::from_millis(300));
                    continue;
                }
                thread::sleep(Duration::from_millis(80));
                if st.drag.lock().ok().and_then(|g| *g).is_some() || menu_open(&st) {
                    continue;
                }
                let app2 = app.clone();
                on_main(&app, move || {
                    let Some(win) = main_window(&app2) else {
                        return;
                    };
                    let st = app2.state::<MeterState>();
                    if st.drag.lock().ok().and_then(|g| *g).is_some()
                        || menu_open(&st)
                        || st.dock.lock().ok().and_then(|g| *g).is_none()
                    {
                        return;
                    }
                    let inside = cursor_inside(&win, &st);
                    let prev = st.hover.lock().ok().map(|g| *g).unwrap_or(false);
                    if inside != prev {
                        apply_hover(&app2, &st, inside);
                    }
                });
            }
        })
        .ok();
}

#[tauri::command]
fn begin_drag(app: AppHandle, state: State<MeterState>) {
    if let Ok(mut g) = state.dock.lock() {
        *g = None;
    }
    apply_mode(&app, &state, true);

    let Some(win) = main_window(&app) else {
        return;
    };
    let Ok(cursor) = win.cursor_position() else {
        return;
    };
    let Ok(pos) = win.outer_position() else {
        return;
    };
    if let Ok(mut g) = state.drag.lock() {
        *g = Some(Drag {
            offset_x: cursor.x as i32 - pos.x,
            offset_y: cursor.y as i32 - pos.y,
        });
    }

    let app2 = app.clone();
    let mut last_cursor = Some((cursor.x as i32, cursor.y as i32));
    thread::spawn(move || {
        loop {
            thread::sleep(Duration::from_millis(8));
            if !wininput::left_down() {
                break;
            }
            if let Some(cur) = wininput::cursor_pos() {
                if last_cursor == Some(cur) {
                    continue;
                }
                last_cursor = Some(cur);
            }

            let app3 = app2.clone();
            on_main(&app2, move || {
                let Some(win) = main_window(&app3) else {
                    return;
                };
                let st = app3.state::<MeterState>();
                let drag = match st.drag.lock().ok().and_then(|g| *g) {
                    Some(d) => d,
                    None => return,
                };
                if let Ok(cursor) = win.cursor_position() {
                    let x = cursor.x as i32 - drag.offset_x;
                    let y = cursor.y as i32 - drag.offset_y;
                    let _ = win.set_position(PhysicalPosition::new(x, y));
                }
            });
        }

        let app3 = app2.clone();
        on_main(&app2, move || {
            let st = app3.state::<MeterState>();
            if let Ok(mut g) = st.drag.lock() {
                *g = None;
            }
            snap_if_needed(&app3, &st);
            save_layout(&app3, &st);
        });
    });
}

fn tray_tooltip(percent: f64) -> String {
    format!("Meng meter  内存 {:.0}%", percent.clamp(0.0, 100.0))
}

fn spawn_tray_updater(app: AppHandle) {
    thread::Builder::new()
        .name("meng-tray".into())
        .spawn(move || {
            let mut history = VecDeque::with_capacity(trayicon::SAMPLES);
            let mut last_tooltip = String::new();
            loop {
                let percent = app
                    .state::<MeterState>()
                    .sys
                    .lock()
                    .ok()
                    .map(|mut sys| memory_percent(&mut sys))
                    .unwrap_or(0.0);
                if history.len() == trayicon::SAMPLES {
                    history.pop_front();
                }
                history.push_back(percent);
                let samples: Vec<f64> = history.iter().copied().collect();
                if let Some(tray) = app.tray_by_id(trayicon::ID) {
                    let _ = tray.set_icon(Some(trayicon::render(&samples)));
                    let tip = tray_tooltip(percent);
                    if tip != last_tooltip {
                        let _ = tray.set_tooltip(Some(tip.clone()));
                        last_tooltip = tip;
                    }
                }
                thread::sleep(Duration::from_millis(1000));
            }
        })
        .ok();
}

#[tauri::command]
fn open_ball_menu(app: AppHandle) {
    thread::spawn(move || {
        let state = app.state::<MeterState>();
        let popup = {
            let menus = state.menus.lock().ok();
            menus.and_then(|menus| menus.as_ref().map(|menus| menus.popup.clone()))
        };
        let Some(popup) = popup else {
            return;
        };
        let Some(win) = main_window(&app) else {
            return;
        };
        if let Ok(mut hover) = state.hover.lock() {
            *hover = true;
        }
        if let Ok(mut open) = state.menu_open.lock() {
            *open = true;
        }
        let _ = win.set_always_on_top(false);
        let opened = match menu_anchor(&win) {
            Some(anchor) => win.popup_menu_at(&popup, anchor),
            None => win.popup_menu(&popup),
        };
        let _ = opened;
        if let Ok(mut open) = state.menu_open.lock() {
            *open = false;
        }
        let floating = state
            .settings
            .lock()
            .ok()
            .map(|settings| settings.floating)
            .unwrap_or(false);
        if floating {
            let _ = win.set_always_on_top(true);
        }
        let inside = cursor_inside(&win, &state);
        apply_hover(&app, &state, inside);
    });
}

#[tauri::command]
fn set_hover(app: AppHandle, state: State<MeterState>, hover: bool) {
    apply_hover(&app, &state, hover);
}

#[tauri::command]
fn get_settings(state: State<MeterState>) -> settings::Settings {
    state.settings.lock().map(|g| g.clone()).unwrap_or_default()
}

fn apply_save_settings(
    app: &AppHandle,
    state: &MeterState,
    mut settings: settings::Settings,
) -> Result<settings::Settings, String> {
    settings.configured = true;
    settings.log_keep_days = settings::normalize_keep_days(settings.log_keep_days);
    let prev = state.settings.lock().ok().map(|g| g.clone());
    let resize_ball = settings.floating
        && prev
            .as_ref()
            .is_none_or(|p| !p.configured || !p.floating || p.show_fps != settings.show_fps);
    publish_settings(app, state, settings.clone())?;
    if resize_ball {
        apply_mode(app, state, true);
    }
    Ok(settings)
}

#[tauri::command]
async fn save_settings(
    app: AppHandle,
    settings: settings::Settings,
) -> Result<settings::Settings, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<MeterState>();
        apply_save_settings(&app, &state, settings)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
async fn close_settings(app: AppHandle) {
    let _ = tauri::async_runtime::spawn_blocking(move || {
        windows::release(&app, "settings");
        let state = app.state::<MeterState>();
        let floating = state
            .settings
            .lock()
            .ok()
            .map(|settings| settings.floating)
            .unwrap_or(false);
        if floating {
            apply_mode(&app, &state, true);
            maybe_collapse_later(app.clone());
        }
    })
    .await;
}

#[tauri::command]
fn open_log_dir(app: AppHandle) -> Result<(), String> {
    journal::open_dir(&app)
}

#[tauri::command]
fn list_gpus() -> Vec<gpu::GpuInfo> {
    gpu::list()
}

#[tauri::command]
fn get_overlay(
    app: AppHandle,
    state: State<MeterState>,
    kind: String,
) -> Option<overlay::OverlayView> {
    let (locked, shown) = state
        .settings
        .lock()
        .map(|settings| (settings.overlay_locked, overlay_shown(&settings, &kind)))
        .unwrap_or((true, false));
    overlay::view(&app, &kind, locked, shown)
}

fn overlay_shown(settings: &settings::Settings, kind: &str) -> bool {
    match kind {
        "gpu" => settings.overlay_gpu,
        "fps" => settings.overlay_fps,
        _ => settings.overlay_cpu,
    }
}

#[tauri::command]
fn save_overlay_style(
    app: AppHandle,
    kind: String,
    color: String,
    opacity: f64,
) -> Result<(), String> {
    overlay::save_style(&app, &kind, &color, opacity)
}

#[tauri::command]
fn overlay_begin_drag(app: AppHandle, kind: String) {
    overlay::begin_drag(app, kind);
}

#[tauri::command]
fn overlay_begin_resize(app: AppHandle, kind: String, corner: String) {
    overlay::begin_resize(app, kind, corner);
}

fn apply_overlay_locked(
    app: &AppHandle,
    state: &MeterState,
    locked: bool,
) -> Result<(), String> {
    let mut next = state.settings.lock().map(|g| g.clone()).unwrap_or_default();
    next.overlay_locked = locked;
    settings::save(app, &next)?;
    if let Ok(mut guard) = state.settings.lock() {
        *guard = next.clone();
    }
    sync_overlay_menus(state);
    overlay::apply(app, &next);
    sync_samplers(state, &next);
    let _ = app.emit("overlay-lock", next.overlay_locked);
    Ok(())
}

#[tauri::command]
async fn set_overlay_locked(app: AppHandle, locked: bool) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<MeterState>();
        apply_overlay_locked(&app, &state, locked)
    })
    .await
    .map_err(|e| e.to_string())?
}

fn apply_overlay_visible(
    app: &AppHandle,
    state: &MeterState,
    visible: bool,
) -> Result<(), String> {
    let mut next = state.settings.lock().map(|g| g.clone()).unwrap_or_default();
    next.overlay_visible = visible;
    settings::save(app, &next)?;
    if let Ok(mut guard) = state.settings.lock() {
        *guard = next.clone();
    }
    sync_overlay_menus(state);
    overlay::apply(app, &next);
    sync_samplers(state, &next);
    let _ = app.emit("overlay-visible", next.overlay_visible);
    Ok(())
}

#[tauri::command]
async fn set_overlay_visible(app: AppHandle, visible: bool) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<MeterState>();
        apply_overlay_visible(&app, &state, visible)
    })
    .await
    .map_err(|e| e.to_string())?
}

#[derive(Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct OverlayShown {
    kind: String,
    shown: bool,
}

fn apply_overlay_shown(
    app: &AppHandle,
    state: &MeterState,
    kind: String,
    shown: bool,
) -> Result<(), String> {
    if !matches!(kind.as_str(), "cpu" | "gpu" | "fps") {
        return Err("未知悬浮组件".into());
    }
    let mut next = state.settings.lock().map(|g| g.clone()).unwrap_or_default();
    match kind.as_str() {
        "gpu" => next.overlay_gpu = shown,
        "fps" => next.overlay_fps = shown,
        _ => next.overlay_cpu = shown,
    }
    settings::save(app, &next)?;
    if let Ok(mut guard) = state.settings.lock() {
        *guard = next.clone();
    }
    overlay::apply(app, &next);
    sync_samplers(state, &next);
    let _ = app.emit("overlay-shown", OverlayShown { kind, shown });
    Ok(())
}

#[tauri::command]
async fn set_overlay_shown(app: AppHandle, kind: String, shown: bool) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<MeterState>();
        apply_overlay_shown(&app, &state, kind, shown)
    })
    .await
    .map_err(|e| e.to_string())?
}

fn open_settings(app: &AppHandle) {
    let Some((win, created)) = windows::ensure(app, "settings") else {
        return;
    };
    if created {
        bind_settings_window(app, &win);
    }
    let _ = win.show();
    let _ = win.unminimize();
    let _ = win.set_focus();
}

fn open_settings_async(app: AppHandle) {
    thread::spawn(move || open_settings(&app));
}

pub(crate) fn apply_floating(app: &AppHandle, enabled: bool) {
    let state = app.state::<MeterState>();
    if !enabled {
        bump_anim(&state);
        bump_hover_gen(&state);
        if let Ok(mut g) = state.drag.lock() {
            *g = None;
        }
        if let Ok(mut g) = state.hover.lock() {
            *g = false;
        }
        if let Ok(mut g) = state.menu_open.lock() {
            *g = false;
        }
        windows::release(app, "main");
        return;
    }
    let Some((win, created)) = windows::ensure(app, "main") else {
        return;
    };
    if created {
        if let Some(layout) = load_layout(app) {
            if let Ok(mut g) = state.dock.lock() {
                *g = match layout.dock.as_deref() {
                    Some("left") => Some(Dock::Left),
                    Some("right") => Some(Dock::Right),
                    _ => None,
                };
            }
            let _ = win.set_position(PhysicalPosition::new(layout.x, layout.y));
        }
        let (width, height) = expanded_size(&state);
        let _ = win.set_size(LogicalSize::new(width, height));
    }
    let _ = win.set_background_color(Some(Color(0, 0, 0, 0)));
    let _ = win.show();
    let _ = win.set_always_on_top(true);
    let _ = app.emit_to("main", "floating-visible", true);
}

fn maybe_collapse_later(app: AppHandle) {
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(1600));
        let app3 = app.clone();
        on_main(&app, move || {
            let st = app3.state::<MeterState>();
            if !st.settings.lock().ok().map(|g| g.floating).unwrap_or(false) {
                return;
            }
            if st.hover.lock().ok().map(|g| *g).unwrap_or(false) {
                return;
            }
            if st.dock.lock().ok().and_then(|g| *g).is_none() {
                return;
            }
            apply_mode(&app3, &st, false);
        });
    });
}

fn bind_settings_window(app: &AppHandle, win: &WebviewWindow) {
    let handle = app.clone();
    win.on_window_event(move |event| {
        if let tauri::WindowEvent::CloseRequested { api, .. } = event {
            let configured = handle
                .state::<MeterState>()
                .settings
                .lock()
                .ok()
                .map(|g| g.configured)
                .unwrap_or(false);
            if !configured {
                api.prevent_close();
                handle.exit(0);
                return;
            }
            windows::mark_closing("settings");
        }
    });
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    instance::acquire();
    let mut sys = System::new();
    sys.refresh_memory();
    let mut networks = Networks::new_with_refreshed_list();
    networks.refresh(true);

    let app = tauri::Builder::default()
        .manage(MeterState {
            sys: Mutex::new(sys),
            networks: Mutex::new(networks),
            last_net_at: Mutex::new(Instant::now()),
            drag: Mutex::new(None),
            dock: Mutex::new(None),
            expanded: Mutex::new(true),
            hover: Mutex::new(false),
            hover_gen: Mutex::new(0),
            anim_id: Mutex::new(0),
            menu_open: Mutex::new(false),
            settings: Mutex::new(settings::Settings::default()),
            fps: Mutex::new(fps::Meter::new()),
            menus: Mutex::new(None),
        })
        .invoke_handler(tauri::generate_handler![
            get_stats,
            get_overlay_stats,
            get_mode,
            begin_drag,
            set_hover,
            get_settings,
            save_settings,
            close_settings,
            open_log_dir,
            open_ball_menu,
            list_gpus,
            get_overlay,
            save_overlay_style,
            overlay_begin_drag,
            overlay_begin_resize,
            set_overlay_locked,
            set_overlay_shown,
            set_overlay_visible
        ])
        .setup(|app| {
            let loaded = settings::load(app.handle());
            if let Ok(mut g) = app.state::<MeterState>().settings.lock() {
                *g = loaded.clone();
            }

            let lock = lock_label(loaded.overlay_locked);
            let visible = visible_label(loaded.overlay_visible);
            let settings_item = MenuItem::with_id(app, "settings", "设置", true, None::<&str>)?;
            let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
            let tray_visible =
                MenuItem::with_id(app, "overlay-visible", visible, true, None::<&str>)?;
            let tray_lock = MenuItem::with_id(app, "overlay-lock", lock, true, None::<&str>)?;
            let ball_settings = MenuItem::with_id(app, "settings", "设置", true, None::<&str>)?;
            let ball_quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
            let ball_visible =
                MenuItem::with_id(app, "overlay-visible", visible, true, None::<&str>)?;
            let ball_lock = MenuItem::with_id(app, "overlay-lock", lock, true, None::<&str>)?;
            let popup = Menu::with_items(
                app,
                &[&ball_settings, &ball_visible, &ball_lock, &ball_quit],
            )?;
            if let Ok(mut menus) = app.state::<MeterState>().menus.lock() {
                *menus = Some(FpsMenus {
                    tray_lock: tray_lock.clone(),
                    ball_lock,
                    tray_visible: tray_visible.clone(),
                    ball_visible,
                    popup,
                });
            }
            let menu = Menu::with_items(app, &[&settings_item, &tray_visible, &tray_lock, &quit])?;
            let percent = app
                .state::<MeterState>()
                .sys
                .lock()
                .ok()
                .map(|mut sys| memory_percent(&mut sys))
                .unwrap_or(0.0);
            let _ = TrayIconBuilder::with_id(trayicon::ID)
                .icon(trayicon::render(&[percent]))
                .menu(&menu)
                .show_menu_on_left_click(false)
                .tooltip(tray_tooltip(percent))
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        open_settings_async(tray.app_handle().clone());
                    }
                })
                .on_menu_event(|app, event| match event.id.as_ref() {
                    "quit" => app.exit(0),
                    "settings" => open_settings_async(app.clone()),
                    "overlay-lock" => {
                        let handle = app.clone();
                        thread::spawn(move || {
                            let st = handle.state::<MeterState>();
                            let locked = overlay_locked(&st);
                            let _ = apply_overlay_locked(&handle, &st, !locked);
                        });
                    }
                    "overlay-visible" => {
                        let handle = app.clone();
                        thread::spawn(move || {
                            let st = handle.state::<MeterState>();
                            let visible = overlay_visible(&st);
                            let _ = apply_overlay_visible(&handle, &st, !visible);
                        });
                    }
                    _ => {}
                })
                .build(app);
            spawn_tray_updater(app.handle().clone());
            let focus_app = app.handle().clone();
            instance::listen(move || {
                open_settings(&focus_app);
            });

            let state = app.state::<MeterState>();
            if let Some(layout) = load_layout(app.handle()) {
                if let Ok(mut g) = state.dock.lock() {
                    *g = match layout.dock.as_deref() {
                        Some("left") => Some(Dock::Left),
                        Some("right") => Some(Dock::Right),
                        _ => None,
                    };
                }
            }

            spawn_hover_watcher(app.handle().clone());
            spawn_overlay_pump(app.handle().clone());
            journal::spawn(app.handle().clone());
            cputemp::spawn();
            gpu::spawn();
            taskbar::spawn(app.handle().clone());

            if loaded.configured {
                settings::apply(app.handle(), None, &loaded);
                sync_samplers(&state, &loaded);
                if loaded.floating {
                    emit_fps_display(app.handle(), loaded.show_fps);
                    apply_mode(app.handle(), &state, true);
                    maybe_collapse_later(app.handle().clone());
                }
            } else {
                open_settings(app.handle());
            }
            Ok(())
        })
        .build(tauri::generate_context!())
        .expect("error while building tauri application");

    app.run(|handle, event| match event {
        RunEvent::ExitRequested {
            code: None, api, ..
        } => {
            api.prevent_exit();
        }
        RunEvent::WindowEvent {
            label,
            event: tauri::WindowEvent::Destroyed,
            ..
        } => {
            windows::on_destroyed(&label);
        }
        RunEvent::Exit => {
            taskbar::shutdown();
            if let Ok(mut meter) = handle.state::<MeterState>().fps.lock() {
                meter.stop();
            }
        }
        _ => {}
    });
}
