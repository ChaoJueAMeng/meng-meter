use crate::winutil::{self, ScreenRect};
use crate::MeterState;
use serde::{Deserialize, Serialize};
use std::fs;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread;
use std::time::Duration;
use tauri::window::Color;
use tauri::{AppHandle, Emitter, LogicalPosition, LogicalSize, Manager, PhysicalPosition, WebviewWindow};

const NO_FPS_W: f64 = 198.0;
const FPS_W: f64 = 227.0;
const EXP_H: f64 = 67.0;
const COL_W: f64 = 12.0;
const SNAP_PX: i32 = 16;
const ANIM_MS: u64 = 240;
const ANIM_STEP_MS: u64 = 12;

static DRAGGING: AtomicBool = AtomicBool::new(false);
static MENU_OPENING: AtomicBool = AtomicBool::new(false);

struct HoverWake {
    seq: Mutex<u64>,
    cv: Condvar,
}

static HOVER_WAKE: OnceLock<HoverWake> = OnceLock::new();

fn hover_wake() -> &'static HoverWake {
    HOVER_WAKE.get_or_init(|| HoverWake {
        seq: Mutex::new(0),
        cv: Condvar::new(),
    })
}

pub(crate) fn wake_hover() {
    let wake = hover_wake();
    let mut seq = winutil::lock_unpoison(&wake.seq);
    *seq = seq.wrapping_add(1);
    wake.cv.notify_all();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Dock {
    Left,
    Right,
}

#[derive(Clone, Copy)]
pub(crate) struct Drag {
    pub(crate) offset_x: i32,
    pub(crate) offset_y: i32,
}

#[derive(Serialize, Deserialize, Clone)]
pub(crate) struct Layout {
    pub(crate) x: i32,
    pub(crate) y: i32,
    pub(crate) dock: Option<String>,
}

struct FlagGuard(&'static AtomicBool);

impl Drop for FlagGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

pub(crate) fn main_window(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window("main")
}

fn layout_path(app: &AppHandle) -> Option<std::path::PathBuf> {
    let dir = app.path().app_config_dir().ok()?;
    Some(dir.join("layout.json"))
}

pub(crate) fn save_layout(app: &AppHandle, state: &MeterState) {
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
        if let Ok(bytes) = serde_json::to_vec(&layout) {
            let _ = winutil::atomic_write(&path, &bytes);
        }
    }
}

pub(crate) fn load_layout(app: &AppHandle) -> Option<Layout> {
    let path = layout_path(app)?;
    let bytes = fs::read(path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub(crate) fn show_fps(state: &MeterState) -> bool {
    state
        .settings
        .lock()
        .ok()
        .map(|settings| settings.show_fps)
        .unwrap_or(true)
}

pub(crate) fn expanded_size(state: &MeterState) -> (f64, f64) {
    (if show_fps(state) { FPS_W } else { NO_FPS_W }, EXP_H)
}

fn monitor_rect(monitor: &tauri::Monitor) -> ScreenRect {
    let pos = monitor.position();
    let size = monitor.size();
    ScreenRect {
        x: pos.x,
        y: pos.y,
        w: size.width as i32,
        h: size.height as i32,
    }
}

fn all_monitor_rects(win: &WebviewWindow) -> Vec<ScreenRect> {
    win.available_monitors()
        .ok()
        .map(|list| list.iter().map(monitor_rect).collect())
        .unwrap_or_default()
}

fn primary_monitor_rect(win: &WebviewWindow) -> ScreenRect {
    win.primary_monitor()
        .ok()
        .flatten()
        .or_else(|| win.current_monitor().ok().flatten())
        .map(|m| monitor_rect(&m))
        .unwrap_or(ScreenRect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        })
}

fn monitor_rect_for_point(win: &WebviewWindow, x: i32, y: i32) -> ScreenRect {
    win.monitor_from_point(x as f64, y as f64)
        .ok()
        .flatten()
        .map(|m| monitor_rect(&m))
        .unwrap_or_else(|| primary_monitor_rect(win))
}

fn clamp_restored_position(
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    dock: Option<Dock>,
    monitors: &[ScreenRect],
    primary: ScreenRect,
) -> (i32, i32) {
    let cx = x.saturating_add(w / 2);
    let cy = y.saturating_add(h / 2);
    // For docked layouts the saved x may sit near a monitor edge; match by y + horizontal proximity.
    let target = monitors
        .iter()
        .copied()
        .find(|m| m.contains_point(cx, cy))
        .or_else(|| {
            if dock.is_some() {
                monitors.iter().copied().find(|m| {
                    cy >= m.y
                        && cy < m.bottom()
                        && x + w >= m.x - SNAP_PX
                        && x <= m.right() + SNAP_PX
                })
            } else {
                None
            }
        })
        .unwrap_or(primary);

    match dock {
        Some(Dock::Left) => {
            let ny = y.clamp(target.y, (target.bottom() - h).max(target.y));
            (target.x, ny)
        }
        Some(Dock::Right) => {
            let ny = y.clamp(target.y, (target.bottom() - h).max(target.y));
            (target.right() - w, ny)
        }
        None => winutil::clamp_origin(x, y, w, h, target),
    }
}

pub(crate) fn emit_fps_display(app: &AppHandle, show: bool) {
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

pub(crate) fn bump_anim(state: &MeterState) -> u64 {
    let mut g = winutil::lock_unpoison(&state.anim_id);
    *g = g.wrapping_add(1);
    *g
}

fn emit_mode(win: &WebviewWindow, expanded: bool, dock: Option<Dock>) {
    let mode = match (expanded, dock) {
        (false, Some(Dock::Left)) => "collapsed-left",
        (false, Some(Dock::Right)) => "collapsed-right",
        _ => "expanded",
    };
    let _ = win.emit("mode", mode);
}

pub(crate) fn mode_name(state: &MeterState) -> String {
    let expanded = state.expanded.lock().ok().map(|g| *g).unwrap_or(true);
    let dock = state.dock.lock().ok().and_then(|g| *g);
    match (expanded, dock) {
        (false, Some(Dock::Left)) => "collapsed-left".into(),
        (false, Some(Dock::Right)) => "collapsed-right".into(),
        _ => "expanded".into(),
    }
}

pub(crate) fn apply_mode(app: &AppHandle, state: &MeterState, expanded: bool) {
    let was_expanded = {
        let mut g = winutil::lock_unpoison(&state.expanded);
        let prev = *g;
        *g = expanded;
        prev
    };
    let Some(win) = main_window(app) else {
        return;
    };
    let scale = win.scale_factor().unwrap_or(1.0).max(0.01);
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

    let monitor = win
        .current_monitor()
        .ok()
        .flatten()
        .or_else(|| win.primary_monitor().ok().flatten());
    if let Some(m) = &monitor {
        let rect = monitor_rect(m);
        new_y = new_y.clamp(rect.y, (rect.bottom() - full_h).max(rect.y));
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
        _ => {
            if let Some(m) = &monitor {
                winutil::clamp_origin(pos.x, new_y, full_w, full_h, monitor_rect(m)).0
            } else {
                pos.x
            }
        }
    };

    let _ = win.set_size(LogicalSize::new(exp_w, exp_h));
    let id = bump_anim(state);
    let from_x = pos.x;
    let from_y = pos.y;
    let animate = dock.is_some() && ((from_x - new_x).abs() > 2 || (from_y - new_y).abs() > 2);

    wake_hover();
    if expanded && !was_expanded {
        crate::wake_telemetry();
    }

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
            crate::on_main(&app2, move || {
                if let Some(win) = main_window(&app3) {
                    let _ = win.set_position(PhysicalPosition::new(x, y));
                }
            });
        }
        let app3 = app2.clone();
        crate::on_main(&app2, move || {
            let st = app3.state::<MeterState>();
            if st.anim_id.lock().ok().map(|g| *g) != Some(id) {
                return;
            }
            if let Some(win) = main_window(&app3) {
                let _ = win.set_position(PhysicalPosition::new(new_x, new_y));
                emit_mode(&win, expanded, dock);
            }
            wake_hover();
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
        *winutil::lock_unpoison(&state.dock) = Some(Dock::Left);
        apply_mode(app, state, hovering);
    } else if mon_right - right <= SNAP_PX {
        *winutil::lock_unpoison(&state.dock) = Some(Dock::Right);
        apply_mode(app, state, hovering);
    } else {
        *winutil::lock_unpoison(&state.dock) = None;
        apply_mode(app, state, true);
    }
    wake_hover();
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

pub(crate) fn bump_hover_gen(state: &MeterState) -> u64 {
    let mut g = winutil::lock_unpoison(&state.hover_gen);
    *g = g.wrapping_add(1);
    *g
}

pub(crate) fn apply_hover(app: &AppHandle, state: &MeterState, hover: bool) {
    if menu_open(state) {
        *winutil::lock_unpoison(&state.hover) = true;
        bump_hover_gen(state);
        return;
    }
    let prev = {
        let mut g = winutil::lock_unpoison(&state.hover);
        let old = *g;
        *g = hover;
        old
    };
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
        if !is_expanded || !prev {
            apply_mode(app, state, true);
        }
        return;
    }

    let app2 = app.clone();
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(400));
        let app3 = app2.clone();
        crate::on_main(&app2, move || {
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

pub(crate) fn spawn_hover_watcher(app: AppHandle) {
    thread::Builder::new()
        .name("meng-hover".into())
        .spawn(move || {
            thread::sleep(Duration::from_millis(800));
            let wake = hover_wake();
            let mut last_seq = *winutil::lock_unpoison(&wake.seq);
            let mut last_cursor: Option<(i32, i32)> = None;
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
                    last_cursor = None;
                    let guard = winutil::lock_unpoison(&wake.seq);
                    if *guard == last_seq {
                        let guard = wake
                            .cv
                            .wait(guard)
                            .unwrap_or_else(|err| err.into_inner());
                        last_seq = *guard;
                    } else {
                        last_seq = *guard;
                    }
                    continue;
                }

                let seq_changed = {
                    let guard = winutil::lock_unpoison(&wake.seq);
                    if *guard != last_seq {
                        last_seq = *guard;
                        true
                    } else {
                        let (guard, _) = wake
                            .cv
                            .wait_timeout(guard, Duration::from_millis(80))
                            .unwrap_or_else(|err| err.into_inner());
                        if *guard != last_seq {
                            last_seq = *guard;
                            true
                        } else {
                            false
                        }
                    }
                };
                if seq_changed {
                    last_cursor = None;
                }
                if st.drag.lock().ok().and_then(|g| *g).is_some() || menu_open(&st) {
                    continue;
                }
                if let Some(cur) = winutil::cursor_pos() {
                    if last_cursor == Some(cur) {
                        continue;
                    }
                    last_cursor = Some(cur);
                }

                let app2 = app.clone();
                crate::on_main(&app, move || {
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

pub(crate) fn begin_drag(app: AppHandle, state: &MeterState) {
    if DRAGGING.swap(true, Ordering::SeqCst) {
        return;
    }
    *winutil::lock_unpoison(&state.dock) = None;
    apply_mode(&app, state, true);

    let Some(win) = main_window(&app) else {
        DRAGGING.store(false, Ordering::SeqCst);
        return;
    };
    let Ok(cursor) = win.cursor_position() else {
        DRAGGING.store(false, Ordering::SeqCst);
        return;
    };
    let Ok(pos) = win.outer_position() else {
        DRAGGING.store(false, Ordering::SeqCst);
        return;
    };
    *winutil::lock_unpoison(&state.drag) = Some(Drag {
        offset_x: cursor.x as i32 - pos.x,
        offset_y: cursor.y as i32 - pos.y,
    });

    let app2 = app.clone();
    let mut last_cursor = Some((cursor.x as i32, cursor.y as i32));
    thread::spawn(move || {
        let _guard = FlagGuard(&DRAGGING);
        loop {
            thread::sleep(Duration::from_millis(8));
            if !winutil::primary_button_down() {
                break;
            }
            if let Some(cur) = winutil::cursor_pos() {
                if last_cursor == Some(cur) {
                    continue;
                }
                last_cursor = Some(cur);
            }

            let app3 = app2.clone();
            crate::on_main(&app2, move || {
                let Some(win) = main_window(&app3) else {
                    return;
                };
                let st = app3.state::<MeterState>();
                let drag = match st.drag.lock().ok().and_then(|g| *g) {
                    Some(d) => d,
                    None => return,
                };
                let Ok(cursor) = win.cursor_position() else {
                    return;
                };
                let Ok(size) = win.outer_size() else {
                    return;
                };
                let raw_x = cursor.x as i32 - drag.offset_x;
                let raw_y = cursor.y as i32 - drag.offset_y;
                let screen = monitor_rect_for_point(&win, cursor.x as i32, cursor.y as i32);
                let (x, y) = winutil::clamp_origin(
                    raw_x,
                    raw_y,
                    size.width as i32,
                    size.height as i32,
                    screen,
                );
                let _ = win.set_position(PhysicalPosition::new(x, y));
            });
        }

        let app3 = app2.clone();
        crate::on_main(&app2, move || {
            let st = app3.state::<MeterState>();
            *winutil::lock_unpoison(&st.drag) = None;
            snap_if_needed(&app3, &st);
            save_layout(&app3, &st);
        });
    });
}

pub(crate) fn open_menu(app: AppHandle) {
    if MENU_OPENING.swap(true, Ordering::SeqCst) {
        return;
    }
    thread::spawn(move || {
        let _guard = FlagGuard(&MENU_OPENING);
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
        *winutil::lock_unpoison(&state.hover) = true;
        *winutil::lock_unpoison(&state.menu_open) = true;
        let _ = win.set_always_on_top(false);
        let opened = match menu_anchor(&win) {
            Some(anchor) => win.popup_menu_at(&popup, anchor),
            None => win.popup_menu(&popup),
        };
        let _ = opened;
        *winutil::lock_unpoison(&state.menu_open) = false;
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
        wake_hover();
    });
}

pub(crate) fn apply_floating(app: &AppHandle, enabled: bool) {
    let state = app.state::<MeterState>();
    if !enabled {
        bump_anim(&state);
        bump_hover_gen(&state);
        *winutil::lock_unpoison(&state.drag) = None;
        *winutil::lock_unpoison(&state.hover) = false;
        *winutil::lock_unpoison(&state.menu_open) = false;
        crate::windows::release(app, "main");
        wake_hover();
        return;
    }
    let Some((win, created)) = crate::windows::ensure(app, "main") else {
        return;
    };
    if created {
        let (width, height) = expanded_size(&state);
        let scale = win.scale_factor().unwrap_or(1.0).max(0.01);
        let full_w = (width * scale).round() as i32;
        let full_h = (height * scale).round() as i32;
        let _ = win.set_size(LogicalSize::new(width, height));

        let monitors = all_monitor_rects(&win);
        let primary = primary_monitor_rect(&win);
        if let Some(layout) = load_layout(app) {
            let dock = match layout.dock.as_deref() {
                Some("left") => Some(Dock::Left),
                Some("right") => Some(Dock::Right),
                _ => None,
            };
            *winutil::lock_unpoison(&state.dock) = dock;
            let (x, y) =
                clamp_restored_position(layout.x, layout.y, full_w, full_h, dock, &monitors, primary);
            let _ = win.set_position(PhysicalPosition::new(x, y));
        } else {
            let margin = (24.0 * scale).round() as i32;
            let x = primary.right() - full_w - margin;
            let y = primary.y + margin;
            let _ = win.set_position(PhysicalPosition::new(x.max(primary.x), y));
        }
    }
    let _ = win.set_background_color(Some(Color(0, 0, 0, 0)));
    let _ = win.show();
    let _ = win.set_always_on_top(true);
    wake_hover();
    crate::wake_telemetry();
}

pub(crate) fn reset_position(app: &AppHandle, state: &MeterState) {
    *winutil::lock_unpoison(&state.dock) = None;
    *winutil::lock_unpoison(&state.expanded) = true;
    bump_anim(state);
    bump_hover_gen(state);
    if let Some(path) = layout_path(app) {
        let _ = fs::remove_file(path);
    }
    if let Some(win) = main_window(app) {
        let (width, height) = expanded_size(state);
        let scale = win.scale_factor().unwrap_or(1.0).max(0.01);
        let full_w = (width * scale).round() as i32;
        let primary = primary_monitor_rect(&win);
        let margin = (24.0 * scale).round() as i32;
        let x = (primary.right() - full_w - margin).max(primary.x);
        let y = primary.y + margin;
        let _ = win.set_size(LogicalSize::new(width, height));
        let _ = win.set_position(PhysicalPosition::new(x, y));
        emit_mode(&win, true, None);
        save_layout(app, state);
    }
    wake_hover();
    crate::wake_telemetry();
}

pub(crate) fn maybe_collapse_later(app: AppHandle) {
    thread::spawn(move || {
        thread::sleep(Duration::from_millis(1600));
        let app3 = app.clone();
        crate::on_main(&app, move || {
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

#[cfg(test)]
mod tests {
    use super::{clamp_restored_position, Dock};
    use crate::winutil::ScreenRect;

    #[test]
    fn restored_ball_falls_back_to_primary_when_secondary_unplugged() {
        let primary = ScreenRect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        };
        let monitors = [primary];

        // Previously placed on disconnected left monitor (-1920..0)
        let (x, y) = clamp_restored_position(-400, 300, 227, 67, None, &monitors, primary);
        assert_eq!((x, y), (0, 300));

        // Previously docked on disconnected right monitor (1920..3840)
        let (dx, dy) =
            clamp_restored_position(3828, 500, 227, 67, Some(Dock::Right), &monitors, primary);
        assert_eq!((dx, dy), (1920 - 227, 500));
    }

    #[test]
    fn restored_ball_preserves_valid_secondary_monitor_position() {
        let primary = ScreenRect {
            x: 0,
            y: 0,
            w: 1920,
            h: 1080,
        };
        let secondary = ScreenRect {
            x: -1920,
            y: 0,
            w: 1920,
            h: 1080,
        };
        let monitors = [primary, secondary];

        let (x, y) = clamp_restored_position(-400, 300, 227, 67, None, &monitors, primary);
        assert_eq!((x, y), (-400, 300));

        let (dx, dy) =
            clamp_restored_position(-1920, 200, 227, 67, Some(Dock::Left), &monitors, primary);
        assert_eq!((dx, dy), (-1920, 200));
    }
}
