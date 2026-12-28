use std::collections::HashSet;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager, WebviewWindow, WebviewWindowBuilder};

struct Lifecycle {
    closing: Mutex<HashSet<String>>,
    cv: Condvar,
}

fn lifecycle() -> &'static Lifecycle {
    static STATE: OnceLock<Lifecycle> = OnceLock::new();
    STATE.get_or_init(|| Lifecycle {
        closing: Mutex::new(HashSet::new()),
        cv: Condvar::new(),
    })
}

fn create_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

pub fn mark_closing(label: &str) {
    let lc = lifecycle();
    let mut closing = lc.closing.lock().unwrap_or_else(|e| e.into_inner());
    closing.insert(label.to_string());
}

pub fn on_destroyed(label: &str) {
    let lc = lifecycle();
    let mut closing = lc.closing.lock().unwrap_or_else(|e| e.into_inner());
    if closing.remove(label) {
        lc.cv.notify_all();
    }
}

fn wait_if_closing(app: &AppHandle, label: &str) {
    let lc = lifecycle();
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut closing = lc.closing.lock().unwrap_or_else(|e| e.into_inner());
    if !closing.contains(label) {
        return;
    }
    while closing.contains(label) {
        let now = Instant::now();
        if now >= deadline {
            closing.remove(label);
            break;
        }
        let (guard, _) = lc
            .cv
            .wait_timeout(closing, deadline - now)
            .unwrap_or_else(|e| e.into_inner());
        closing = guard;
    }
    drop(closing);

    let settle_until = Instant::now() + Duration::from_millis(200);
    while app.get_webview_window(label).is_some() && Instant::now() < settle_until {
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Ensures the configured window `label` exists, creating it lazily from `tauri.conf.json`.
/// Returns `(window, created)` where `created` is `true` if the window was just built.
///
/// Must NOT be called synchronously from a WebView2 IPC command or Win32 event handler
/// on Windows (call from `setup`, an `async` command via `spawn_blocking`, or a worker thread).
pub fn ensure(app: &AppHandle, label: &str) -> Option<(WebviewWindow, bool)> {
    let _guard = create_lock().lock().unwrap_or_else(|e| e.into_inner());
    wait_if_closing(app, label);
    if let Some(win) = app.get_webview_window(label) {
        return Some((win, false));
    }
    let cfg = app
        .config()
        .app
        .windows
        .iter()
        .find(|w| w.label == label)?
        .clone();
    let win = match WebviewWindowBuilder::from_config(app, &cfg).ok()?.build() {
        Ok(win) => win,
        Err(_) => return app.get_webview_window(label).map(|w| (w, false)),
    };
    crate::fps::invalidate_pid_cache();
    if label != "settings" {
        set_low_memory_usage(&win);
    }
    Some((win, true))
}

#[cfg(windows)]
fn set_low_memory_usage(win: &WebviewWindow) {
    let _ = win.with_webview(|webview| unsafe {
        use webview2_com::Microsoft::Web::WebView2::Win32::{
            ICoreWebView2_19, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW,
        };
        use windows_core::Interface;
        if let Ok(core) = webview.controller().CoreWebView2() {
            if let Ok(v19) = core.cast::<ICoreWebView2_19>() {
                let _ = v19.SetMemoryUsageTargetLevel(COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW);
            }
        }
    });
}

#[cfg(not(windows))]
fn set_low_memory_usage(_win: &WebviewWindow) {}

/// Destroys the window `label` if it currently exists, releasing its WebView2 renderer process.
pub fn release(app: &AppHandle, label: &str) {
    let _guard = create_lock().lock().unwrap_or_else(|e| e.into_inner());
    let Some(win) = app.get_webview_window(label) else {
        return;
    };
    {
        let lc = lifecycle();
        let mut closing = lc.closing.lock().unwrap_or_else(|e| e.into_inner());
        if !closing.insert(label.to_string()) {
            return;
        }
    }
    if win.destroy().is_err() {
        on_destroyed(label);
    }
}

#[cfg(test)]
mod tests {
    use super::{lifecycle, mark_closing, on_destroyed};

    #[test]
    fn closing_state_tracks_and_clears_labels() {
        let label = "__test_lazy_window__";
        on_destroyed(label);
        assert!(!lifecycle().closing.lock().unwrap().contains(label));

        mark_closing(label);
        assert!(lifecycle().closing.lock().unwrap().contains(label));

        on_destroyed(label);
        assert!(!lifecycle().closing.lock().unwrap().contains(label));

        // Idempotent when already cleared
        on_destroyed(label);
        assert!(!lifecycle().closing.lock().unwrap().contains(label));
    }
}
