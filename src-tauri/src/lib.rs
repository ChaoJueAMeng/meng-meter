use serde::Serialize;
use std::collections::VecDeque;
use std::sync::{Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};
use sysinfo::{Networks, System};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, RunEvent, State, WebviewWindow, Wry};

mod ball;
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
mod winutil;
mod xlsx;

struct WakeSignal {
    seq: Mutex<u64>,
    cv: Condvar,
}

impl WakeSignal {
    fn new() -> Self {
        Self {
            seq: Mutex::new(0),
            cv: Condvar::new(),
        }
    }

    fn notify(&self) {
        let mut seq = winutil::lock_unpoison(&self.seq);
        *seq = seq.wrapping_add(1);
        self.cv.notify_all();
    }
}

static OVERLAY_WAKE: OnceLock<WakeSignal> = OnceLock::new();
static TELEMETRY_WAKE: OnceLock<WakeSignal> = OnceLock::new();

fn overlay_wake() -> &'static WakeSignal {
    OVERLAY_WAKE.get_or_init(WakeSignal::new)
}

fn telemetry_wake() -> &'static WakeSignal {
    TELEMETRY_WAKE.get_or_init(WakeSignal::new)
}

pub(crate) fn wake_telemetry() {
    telemetry_wake().notify();
}

fn wake_overlay_pump() {
    overlay_wake().notify();
}

pub(crate) struct FpsMenus {
    pub(crate) tray_lock: MenuItem<Wry>,
    pub(crate) ball_lock: MenuItem<Wry>,
    pub(crate) tray_visible: MenuItem<Wry>,
    pub(crate) ball_visible: MenuItem<Wry>,
    pub(crate) popup: Menu<Wry>,
}

pub(crate) struct MeterState {
    pub(crate) sys: Mutex<System>,
    pub(crate) networks: Mutex<Networks>,
    pub(crate) last_net_at: Mutex<Instant>,
    pub(crate) drag: Mutex<Option<ball::Drag>>,
    pub(crate) dock: Mutex<Option<ball::Dock>>,
    pub(crate) expanded: Mutex<bool>,
    pub(crate) hover: Mutex<bool>,
    pub(crate) hover_gen: Mutex<u64>,
    pub(crate) anim_id: Mutex<u64>,
    pub(crate) menu_open: Mutex<bool>,
    pub(crate) settings: Mutex<settings::Settings>,
    pub(crate) fps: Mutex<fps::Meter>,
    pub(crate) menus: Mutex<Option<FpsMenus>>,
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
    partial: bool,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct OverlayReadout {
    cpu_c: Option<f64>,
    gpu_c: Option<f64>,
    fps: Option<f64>,
}

pub(crate) struct HostReading {
    mem_percent: f64,
    cpu_c: Option<f64>,
    gpu_c: Option<f64>,
}

pub(crate) fn host_reading(app: &AppHandle) -> Option<HostReading> {
    let state = app.state::<MeterState>();
    let mem_percent = {
        let mut sys = winutil::lock_unpoison(&state.sys);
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

pub(crate) fn on_main(app: &AppHandle, f: impl FnOnce() + Send + 'static) {
    let _ = app.run_on_main_thread(f);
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
        winutil::lock_unpoison(&state.fps).set_active(false);
        wake_overlay_pump();
        return;
    }
    let overlay_cpu = settings.overlay_visible && (settings.overlay_cpu || !settings.overlay_locked);
    let overlay_gpu = settings.overlay_visible && (settings.overlay_gpu || !settings.overlay_locked);
    let overlay_fps = settings.overlay_visible && (settings.overlay_fps || !settings.overlay_locked);

    cputemp::set_active(settings.floating || settings.taskbar_temp || overlay_cpu);
    gpu::set_active(settings.taskbar_gpu || overlay_gpu);
    winutil::lock_unpoison(&state.fps)
        .set_active((settings.floating && settings.show_fps) || overlay_fps);
    wake_overlay_pump();
    wake_telemetry();
}

fn publish_settings(
    app: &AppHandle,
    state: &MeterState,
    settings: settings::Settings,
) -> Result<(), String> {
    let prev_snapshot = winutil::lock_unpoison(&state.settings).clone();
    if !prev_snapshot.configured || prev_snapshot.autostart != settings.autostart {
        settings::set_autostart(settings.autostart)?;
    }
    settings::save(app, &settings)?;
    {
        let mut guard = winutil::lock_unpoison(&state.settings);
        *guard = settings.clone();
    }
    let prev_ref = prev_snapshot.configured.then_some(&prev_snapshot);
    settings::apply(app, prev_ref, &settings);
    sync_samplers(state, &settings);
    sync_overlay_menus(state);
    ball::emit_fps_display(app, settings.show_fps);
    let _ = app.emit("overlay-lock", settings.overlay_locked);
    let _ = app.emit("overlay-visible", settings.overlay_visible);
    Ok(())
}

fn sample_network_rates(state: &MeterState) -> (f64, f64) {
    let mut nets = winutil::lock_unpoison(&state.networks);
    nets.refresh(true);

    let mut last_at = winutil::lock_unpoison(&state.last_net_at);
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
    (up as f64 / dt, down as f64 / dt)
}

fn collect_stats_with_mem(state: &MeterState, mem_percent: f64, full_detail: bool) -> Stats {
    if !full_detail {
        return Stats {
            mem_percent,
            up_bps: 0.0,
            down_bps: 0.0,
            cpu_c: None,
            gpu_c: None,
            fps: None,
            partial: true,
        };
    }

    let (up_bps, down_bps) = sample_network_rates(state);
    let cpu_c = if cputemp::is_active() {
        cputemp::celsius()
    } else {
        cputemp::celsius().or_else(cputemp::sample_now)
    };
    let fps = if ball::show_fps(state) {
        winutil::lock_unpoison(&state.fps).frames_per_sec()
    } else {
        None
    };

    Stats {
        mem_percent,
        up_bps,
        down_bps,
        cpu_c,
        gpu_c: gpu::selected_celsius(),
        fps,
        partial: false,
    }
}

#[tauri::command]
fn get_stats(state: State<MeterState>) -> Stats {
    let mem_percent = {
        let mut sys = winutil::lock_unpoison(&state.sys);
        memory_percent(&mut sys)
    };
    collect_stats_with_mem(&state, mem_percent, true)
}

#[tauri::command]
fn get_overlay_stats(state: State<MeterState>) -> OverlayReadout {
    overlay_readout(&state, true, true, true)
}

#[tauri::command]
fn get_mode(state: State<MeterState>) -> String {
    ball::mode_name(&state)
}

fn rounded_opt(value: Option<f64>) -> Option<i64> {
    value.filter(|v| v.is_finite()).map(|v| v.round() as i64)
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
            winutil::lock_unpoison(&state.fps).frames_per_sec()
        } else {
            None
        },
    }
}

fn spawn_overlay_pump(app: AppHandle) {
    thread::Builder::new()
        .name("meng-overlay-pump".into())
        .spawn(move || {
            let wake = overlay_wake();
            let mut last_seq = *winutil::lock_unpoison(&wake.seq);
            let mut last_sent: [Option<Option<i64>>; 3] = [None, None, None];
            loop {
                let st = app.state::<MeterState>();
                let (configured, visible, locked, cpu_on, gpu_on, fps_on) = {
                    let s = winutil::lock_unpoison(&st.settings);
                    (
                        s.configured,
                        s.overlay_visible,
                        s.overlay_locked,
                        s.overlay_cpu,
                        s.overlay_gpu,
                        s.overlay_fps,
                    )
                };
                let show_cpu = configured && visible && (cpu_on || !locked);
                let show_gpu = configured && visible && (gpu_on || !locked);
                let show_fps = configured && visible && (fps_on || !locked);
                if !show_cpu && !show_gpu && !show_fps {
                    last_sent = [None, None, None];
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

                let readout = overlay_readout(&st, show_cpu, show_gpu, show_fps);
                let channels = [
                    (show_cpu, "overlay-cpu", rounded_opt(readout.cpu_c)),
                    (show_gpu, "overlay-gpu", rounded_opt(readout.gpu_c)),
                    (show_fps, "overlay-fps", rounded_opt(readout.fps)),
                ];
                for (idx, (shown, label, key)) in channels.into_iter().enumerate() {
                    if !shown {
                        last_sent[idx] = None;
                        continue;
                    }
                    if last_sent[idx] != Some(key) {
                        let _ = app.emit_to(label, "overlay-stats", &readout);
                        last_sent[idx] = Some(key);
                    }
                }

                let guard = winutil::lock_unpoison(&wake.seq);
                if *guard != last_seq {
                    last_seq = *guard;
                    last_sent = [None, None, None];
                } else {
                    let (guard, _) = wake
                        .cv
                        .wait_timeout(guard, Duration::from_millis(500))
                        .unwrap_or_else(|err| err.into_inner());
                    if *guard != last_seq {
                        last_seq = *guard;
                        last_sent = [None, None, None];
                    }
                }
            }
        })
        .ok();
}

fn tray_tooltip(percent: f64) -> String {
    format!("Meng meter  内存 {:.0}%", percent.clamp(0.0, 100.0))
}

fn spawn_telemetry_pump(app: AppHandle) {
    thread::Builder::new()
        .name("meng-telemetry".into())
        .spawn(move || {
            let wake = telemetry_wake();
            let mut last_seq = *winutil::lock_unpoison(&wake.seq);
            let mut history = VecDeque::with_capacity(trayicon::SAMPLES);
            let mut last_rgba: Vec<u8> = Vec::new();
            let mut last_tooltip = String::new();
            let mut last_collapsed_mem: Option<i64> = None;
            let mut was_full_detail = false;

            loop {
                let st = app.state::<MeterState>();
                let percent = {
                    let mut sys = winutil::lock_unpoison(&st.sys);
                    memory_percent(&mut sys)
                };

                if history.len() == trayicon::SAMPLES {
                    history.pop_front();
                }
                history.push_back(percent);
                let samples: Vec<f64> = history.iter().copied().collect();
                if let Some(tray) = app.tray_by_id(trayicon::ID) {
                    let rgba = trayicon::render_rgba(&samples);
                    if rgba != last_rgba {
                        last_rgba = rgba.clone();
                        let _ = tray.set_icon(Some(trayicon::image_from_rgba(rgba)));
                    }
                    let tip = tray_tooltip(percent);
                    if tip != last_tooltip {
                        let _ = tray.set_tooltip(Some(tip.clone()));
                        last_tooltip = tip;
                    }
                }

                let floating_active = {
                    let s = winutil::lock_unpoison(&st.settings);
                    s.configured && s.floating
                };
                if floating_active && ball::main_window(&app).is_some() {
                    let expanded = *winutil::lock_unpoison(&st.expanded);
                    let docked = winutil::lock_unpoison(&st.dock).is_some();
                    let full_detail = expanded || !docked;
                    if full_detail {
                        if !was_full_detail
                            && winutil::lock_unpoison(&st.last_net_at).elapsed()
                                > Duration::from_secs(3)
                        {
                            // Establish a fresh network baseline after waking from collapsed mode.
                            let _ = sample_network_rates(&st);
                        }
                        let stats = collect_stats_with_mem(&st, percent, true);
                        let _ = app.emit_to("main", "stats", &stats);
                        last_collapsed_mem = None;
                        was_full_detail = true;
                    } else {
                        let rounded = percent.round() as i64;
                        if last_collapsed_mem != Some(rounded) || was_full_detail {
                            let stats = collect_stats_with_mem(&st, percent, false);
                            let _ = app.emit_to("main", "stats", &stats);
                            last_collapsed_mem = Some(rounded);
                        }
                        was_full_detail = false;
                    }
                } else {
                    last_collapsed_mem = None;
                    was_full_detail = false;
                }

                let guard = winutil::lock_unpoison(&wake.seq);
                if *guard != last_seq {
                    last_seq = *guard;
                } else {
                    let (guard, _) = wake
                        .cv
                        .wait_timeout(guard, Duration::from_millis(1000))
                        .unwrap_or_else(|err| err.into_inner());
                    last_seq = *guard;
                }
            }
        })
        .ok();
}

#[tauri::command]
fn begin_drag(app: AppHandle, state: State<MeterState>) {
    ball::begin_drag(app, &state);
}

#[tauri::command]
fn open_ball_menu(app: AppHandle) {
    ball::open_menu(app);
}

#[tauri::command]
fn set_hover(app: AppHandle, state: State<MeterState>, hover: bool) {
    ball::apply_hover(&app, &state, hover);
}

#[tauri::command]
fn get_settings(state: State<MeterState>) -> settings::Settings {
    winutil::lock_unpoison(&state.settings).clone()
}

#[tauri::command]
fn get_fps_status(state: State<MeterState>) -> fps::FpsStatus {
    winutil::lock_unpoison(&state.fps).status()
}

fn apply_save_settings(
    app: &AppHandle,
    state: &MeterState,
    mut settings: settings::Settings,
) -> Result<settings::Settings, String> {
    settings.configured = true;
    settings.log_keep_days = settings::normalize_keep_days(settings.log_keep_days);
    let prev = winutil::lock_unpoison(&state.settings).clone();
    let resize_ball = settings.floating
        && (!prev.configured || !prev.floating || prev.show_fps != settings.show_fps);
    publish_settings(app, state, settings.clone())?;
    if resize_ball {
        ball::apply_mode(app, state, true);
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
        let floating = winutil::lock_unpoison(&state.settings).floating;
        if floating {
            ball::apply_mode(&app, &state, true);
            ball::maybe_collapse_later(app.clone());
        }
    })
    .await;
}

#[tauri::command]
async fn reset_layout(app: AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<MeterState>();
        let settings = winutil::lock_unpoison(&state.settings).clone();
        ball::reset_position(&app, &state);
        overlay::reset_positions(&app, &settings);
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
fn open_log_dir(app: AppHandle) -> Result<(), String> {
    journal::open_dir(&app)
}

#[tauri::command]
async fn list_gpus() -> Vec<gpu::GpuInfo> {
    tauri::async_runtime::spawn_blocking(gpu::list)
        .await
        .unwrap_or_default()
}

#[tauri::command]
fn get_overlay(
    app: AppHandle,
    state: State<MeterState>,
    kind: String,
) -> Option<overlay::OverlayView> {
    let (locked, shown) = {
        let settings = winutil::lock_unpoison(&state.settings);
        (settings.overlay_locked, overlay_shown(&settings, &kind))
    };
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
    let mut next = winutil::lock_unpoison(&state.settings).clone();
    next.overlay_locked = locked;
    settings::save(app, &next)?;
    *winutil::lock_unpoison(&state.settings) = next.clone();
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
    let mut next = winutil::lock_unpoison(&state.settings).clone();
    next.overlay_visible = visible;
    settings::save(app, &next)?;
    *winutil::lock_unpoison(&state.settings) = next.clone();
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
    let mut next = winutil::lock_unpoison(&state.settings).clone();
    match kind.as_str() {
        "gpu" => next.overlay_gpu = shown,
        "fps" => next.overlay_fps = shown,
        _ => next.overlay_cpu = shown,
    }
    settings::save(app, &next)?;
    *winutil::lock_unpoison(&state.settings) = next.clone();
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

fn bind_settings_window(app: &AppHandle, win: &WebviewWindow) {
    let handle = app.clone();
    win.on_window_event(move |event| {
        if let tauri::WindowEvent::CloseRequested { api, .. } = event {
            let configured = winutil::lock_unpoison(&handle.state::<MeterState>().settings).configured;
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
            get_fps_status,
            save_settings,
            close_settings,
            reset_layout,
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
            *winutil::lock_unpoison(&app.state::<MeterState>().settings) = loaded.clone();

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
            *winutil::lock_unpoison(&app.state::<MeterState>().menus) = Some(FpsMenus {
                tray_lock: tray_lock.clone(),
                ball_lock,
                tray_visible: tray_visible.clone(),
                ball_visible,
                popup,
            });
            let menu = Menu::with_items(app, &[&settings_item, &tray_visible, &tray_lock, &quit])?;
            let percent = {
                let state = app.state::<MeterState>();
                let mut sys = winutil::lock_unpoison(&state.sys);
                memory_percent(&mut sys)
            };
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
            spawn_telemetry_pump(app.handle().clone());
            let focus_app = app.handle().clone();
            instance::listen(move || {
                open_settings(&focus_app);
            });

            let state = app.state::<MeterState>();
            if let Some(layout) = ball::load_layout(app.handle()) {
                *winutil::lock_unpoison(&state.dock) = match layout.dock.as_deref() {
                    Some("left") => Some(ball::Dock::Left),
                    Some("right") => Some(ball::Dock::Right),
                    _ => None,
                };
            }

            ball::spawn_hover_watcher(app.handle().clone());
            spawn_overlay_pump(app.handle().clone());
            journal::spawn(app.handle().clone());
            cputemp::spawn();
            gpu::spawn();
            taskbar::spawn(app.handle().clone());

            if loaded.configured {
                settings::apply(app.handle(), None, &loaded);
                sync_samplers(&state, &loaded);
                if loaded.floating {
                    ball::emit_fps_display(app.handle(), loaded.show_fps);
                    ball::apply_mode(app.handle(), &state, true);
                    ball::maybe_collapse_later(app.handle().clone());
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
            journal::shutdown();
            winutil::lock_unpoison(&handle.state::<MeterState>().fps).stop();
        }
        _ => {}
    });
}
