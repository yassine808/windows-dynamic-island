#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// One line to the log file (logger.rs) and the console.
macro_rules! logf {
    ($tag:expr, $($arg:tt)*) => { crate::logger::write($tag, &format!($($arg)*)) };
}

mod autostart;
mod hotkey;
mod launcher;
mod logger;
mod media;
mod mixer;
mod paths;
mod stats;
mod stt;
mod tray;

use std::{
    sync::{
        atomic::{AtomicIsize, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use tauri::{Emitter, Manager, PhysicalPosition, PhysicalSize, State};

/// The overlay's HWND, set once at setup; dictation focuses it while recording a shortcut.
pub static OVERLAY: AtomicIsize = AtomicIsize::new(0);

#[derive(Default)]
struct Hit { r: [f64; 4], dragging: bool, p: (f64, f64, bool, bool), mons: Vec<[f64; 4]>, org: (i32, i32, f64), box_: Option<[f64; 4]> }
type Shared = Arc<Mutex<Hit>>;

/// The overlay is a small patch of screen around the island, not the whole desktop. The webview
/// keeps working in desktop coordinates; this is how much of that it actually paints.
const BOX_W: f64 = 530.0;
const BOX_H: f64 = 446.0;

/// Put the window exactly where the webview asked for it. Moving it does not change the island's
/// screen position: the webview draws in desktop coordinates and is shifted by the window origin.
/// The size only changes with the display scale, so it is set once at setup and on a display change.
fn place_box(win: &tauri::WebviewWindow, b: [f64; 4], org: (i32, i32, f64)) {
    let (minx, miny, scale) = org;
    if scale <= 0.0 { return; }
    let px = minx + (b[0] * scale).round() as i32;
    let py = miny + (b[1] * scale).round() as i32;
    let _ = win.set_position(PhysicalPosition::new(px, py));
}

/// The window's current DPI. Tauri's cached `scale_factor()` only updates when the window
/// processes WM_DPICHANGED, which can lag a monitor switch by seconds (or never arrive while the
/// window is click-through). Asking Win32 directly keeps the island crisp when it is dragged
/// between monitors with different scaling.
#[cfg(windows)]
fn window_scale(hwnd: isize) -> Option<f64> {
    use windows::Win32::{Foundation::HWND, UI::HiDpi::GetDpiForWindow};
    let dpi = unsafe { GetDpiForWindow(HWND(hwnd as _)) };
    (dpi > 0).then(|| dpi as f64 / 96.0)
}
#[cfg(not(windows))]
fn window_scale(_: isize) -> Option<f64> { None }

fn box_size(scale: f64) -> PhysicalSize<u32> {
    PhysicalSize::new((BOX_W * scale).round().max(1.0) as u32, (BOX_H * scale).round().max(1.0) as u32)
}

/// Pointer snapshot pushed to the webview; the UI no longer polls for it.
#[derive(Clone, serde::Serialize)]
struct Ptr { x: f64, y: f64, down: bool, inside: bool }

#[cfg(windows)]
fn lbutton() -> bool {
    unsafe { (windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(0x01) as u16) & 0x8000 != 0 }
}
#[cfg(not(windows))]
fn lbutton() -> bool { false }

// Cursor position relative to the overlay's top-left, in physical px. The origin is cached and only
// refreshed when the display layout changes, instead of asking the window manager on every tick.
#[cfg(windows)]
fn cursor_at(ox: f64, oy: f64) -> Option<(f64, f64)> {
    use windows::Win32::{Foundation::POINT, UI::WindowsAndMessaging::GetCursorPos};
    unsafe {
        let mut p = POINT::default();
        GetCursorPos(&mut p).ok()?;
        Some((p.x as f64 - ox, p.y as f64 - oy))
    }
}
#[cfg(not(windows))]
fn cursor_at(_: f64, _: f64) -> Option<(f64, f64)> { None }

// Is the foreground window a real fullscreen app/game, rather than a normal maximized window?
#[cfg(windows)]
fn covers_monitor(r: windows::Win32::Foundation::RECT, m: windows::Win32::Foundation::RECT) -> bool {
    // within a couple of pixels for DPI rounding
    let tol = 2;
    r.left <= m.left + tol && r.top <= m.top + tol && r.right >= m.right - tol && r.bottom >= m.bottom - tol
}

/// A window is fullscreen when its visible frame covers the whole monitor and it is not a framed
/// (title-bar) window in the maximized state. The frame check matters on Windows 11 with an
/// auto-hiding taskbar, where a maximized normal window also reaches the screen edges.
#[cfg(windows)]
fn fullscreen_rect(maximized: bool, framed: bool, visible: windows::Win32::Foundation::RECT, monitor: windows::Win32::Foundation::RECT) -> bool {
    covers_monitor(visible, monitor) && !(maximized && framed)
}

#[cfg(windows)]
fn fullscreen_app(own: isize) -> bool {
    use std::sync::Mutex;
    use windows::Win32::{
        Foundation::{HWND, RECT},
        Graphics::{
            Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS},
            Gdi::{GetMonitorInfoW, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST},
        },
        UI::WindowsAndMessaging::{
            GetClassNameW, GetForegroundWindow, GetWindowLongW, GetWindowPlacement, GetWindowRect,
            IsIconic, IsWindowVisible, GWL_STYLE, SW_SHOWMAXIMIZED, WINDOWPLACEMENT, WS_CAPTION,
        },
    };
    // Probing four times a second costs a DWM round trip plus a monitor lookup. Cache the answer
    // per foreground window, its maximize/frame state and its rectangle: a borderless window that
    // grows to fullscreen keeps the same HWND and style, so the rect is what invalidates the entry.
    static CACHE: Mutex<Option<((isize, bool, bool, i32, i32, i32, i32), bool)>> = Mutex::new(None);
    unsafe {
        let fg: HWND = GetForegroundWindow();
        if fg.0.is_null() || fg.0 as isize == own || !IsWindowVisible(fg).as_bool() || IsIconic(fg).as_bool() { return false; }
        let mut cls = [0u16; 64];
        let n = GetClassNameW(fg, &mut cls).max(0) as usize;
        if matches!(String::from_utf16_lossy(&cls[..n]).as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd") { return false; }
        // A maximized normal window is not a fullscreen app. GetWindowRect includes its invisible
        // resize border (which reaches past the monitor edges), so testing that alone made every
        // maximized window hide the island; the DWM frame below is the visible rectangle instead.
        let mut wp = WINDOWPLACEMENT { length: std::mem::size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        let maximized = GetWindowPlacement(fg, &mut wp).is_ok() && wp.showCmd == SW_SHOWMAXIMIZED.0 as u32;
        let framed = (GetWindowLongW(fg, GWL_STYLE) as u32) & WS_CAPTION.0 != 0;
        let mut r = RECT::default();
        if GetWindowRect(fg, &mut r).is_err() { return false; }
        let key = (fg.0 as isize, maximized, framed, r.left, r.top, r.right, r.bottom);
        if let Ok(c) = CACHE.lock() {
            if let Some((k, v)) = *c { if k == key { return v; } }
        }
        if DwmGetWindowAttribute(fg, DWMWA_EXTENDED_FRAME_BOUNDS, &mut r as *mut _ as *mut _, std::mem::size_of::<RECT>() as u32).is_err() {
            // keep the GetWindowRect value already in `r`
        }
        let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        let result = GetMonitorInfoW(MonitorFromWindow(fg, MONITOR_DEFAULTTONEAREST), &mut mi).as_bool()
            && fullscreen_rect(maximized, framed, r, mi.rcMonitor);
        if let Ok(mut c) = CACHE.lock() { *c = Some((key, result)); }
        result
    }
}
// Is the system cursor currently visible? (Games hide it during gameplay and show it in menus.)
#[cfg(windows)]
fn cursor_visible() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetCursorInfo, CURSORINFO, CURSOR_SHOWING};
    unsafe {
        let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
        GetCursorInfo(&mut ci).is_ok() && (ci.flags.0 & CURSOR_SHOWING.0) != 0
    }
}
#[cfg(not(windows))]
fn cursor_visible() -> bool { true }

#[cfg(not(windows))]
fn fullscreen_app(_: isize) -> bool { false }

/// True only when Windows reports a fullscreen-exclusive D3D app in front. A windowed / borderless
/// fullscreen window (even a game that hides the cursor while playing) reports `QUNS_BUSY` instead,
/// so the island can stay visible over it.
#[cfg(windows)]
pub(crate) fn exclusive_fullscreen() -> bool {
    use windows::Win32::UI::Shell::{SHQueryUserNotificationState, QUNS_RUNNING_D3D_FULL_SCREEN};
    unsafe { SHQueryUserNotificationState().map(|s| s == QUNS_RUNNING_D3D_FULL_SCREEN).unwrap_or(false) }
}
#[cfg(not(windows))]
pub(crate) fn exclusive_fullscreen() -> bool { false }

// A second copy would double every sampler and add a second full-desktop overlay: refuse to start.
#[cfg(windows)]
fn already_running() -> bool {
    use windows::core::w;
    use windows::Win32::{
        Foundation::{GetLastError, ERROR_ALREADY_EXISTS},
        System::Threading::CreateMutexW,
    };
    unsafe {
        if CreateMutexW(None, true, w!("Local\\islandwin-single-instance")).is_err() { return false; }
        GetLastError() == ERROR_ALREADY_EXISTS
    }
}
#[cfg(not(windows))]
fn already_running() -> bool { false }

/// The overlay is borderless: it has no title bar or system menu to offer, but tao leaves
/// WS_SYSMENU on it. With that bit, tapping Alt (as in the launcher's Alt+Space hotkey, whose
/// Space the hook swallows) enters Windows' system-menu loop while the overlay owns the
/// foreground and leaves the webview unresponsive until Escape. Drop the style bit.
#[cfg(windows)]
fn strip_system_menu(hwnd: isize) {
    use windows::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{
            GetWindowLongPtrW, SetWindowLongPtrW, SetWindowPos, GWL_STYLE, SWP_FRAMECHANGED,
            SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, WS_SYSMENU,
        },
    };
    unsafe {
        let h = HWND(hwnd as _);
        let style = GetWindowLongPtrW(h, GWL_STYLE);
        SetWindowLongPtrW(h, GWL_STYLE, style & !(WS_SYSMENU.0 as isize));
        let _ = SetWindowPos(
            h,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
        );
    }
}
#[cfg(not(windows))]
fn strip_system_menu(_: isize) {}

/// Union of every monitor in physical px, plus the same list in the webview's CSS px (primary
/// first). Recomputed on a timer so a resolution switch or a Parsec / remote display changes the
/// overlay with the desktop instead of leaving it at the old size and position.
fn layout_of(win: &tauri::WebviewWindow, scale: Option<f64>) -> tauri::Result<(i32, i32, u32, u32, f64, Vec<[f64; 4]>)> {
    let mons = win.available_monitors()?;
    let prim = win.primary_monitor()?.map(|m| (m.position().x, m.position().y));
    let minx = mons.iter().map(|m| m.position().x).min().unwrap_or(0);
    let miny = mons.iter().map(|m| m.position().y).min().unwrap_or(0);
    let maxx = mons.iter().map(|m| m.position().x + m.size().width as i32).max().unwrap_or(1920);
    let maxy = mons.iter().map(|m| m.position().y + m.size().height as i32).max().unwrap_or(1080);
    let scale = scale.or_else(|| win.scale_factor().ok()).unwrap_or(1.0);
    let mut list: Vec<([f64; 4], bool)> = mons.iter().map(|m| (
        [(m.position().x - minx) as f64 / scale, (m.position().y - miny) as f64 / scale,
         m.size().width as f64 / scale, m.size().height as f64 / scale],
        Some((m.position().x, m.position().y)) == prim,
    )).collect();
    list.sort_by_key(|(_, p)| !*p);
    Ok((minx, miny, (maxx - minx) as u32, (maxy - miny) as u32, scale, list.into_iter().map(|(r, _)| r).collect()))
}

#[tauri::command]
fn set_hit_rect(st: State<Shared>, x: f64, y: f64, w: f64, h: f64) { st.lock().unwrap().r = [x, y, w, h]; }

/// The webview says which patch of the desktop must stay painted: the island plus room for its
/// glow and drag shadow. Everything outside it is not part of the window at all.
#[tauri::command]
fn set_box(win: tauri::WebviewWindow, st: State<Shared>, x: f64, y: f64, w: f64, h: f64) {
    let mut g = st.lock().unwrap();
    let first = g.box_.is_none();
    g.box_ = Some([x, y, w, h]);
    // Place while still holding the lock: the layout thread updates `org` and re-places the same
    // box under the same lock, so reading it outside let a display change land between the two
    // and move the overlay to the old monitor.
    place_box(&win, [x, y, w, h], g.org);
    drop(g);
    if first { logf!("win", "island box {x:.0},{y:.0} {w:.0}x{h:.0}"); }
}

#[tauri::command]
async fn get_ptr(st: State<'_, Shared>) -> Result<serde_json::Value, ()> {
    let p = st.lock().unwrap().p;
    Ok(serde_json::json!({ "x": p.0, "y": p.1, "down": p.2, "inside": p.3 }))
}

#[tauri::command]
async fn get_monitors(st: State<'_, Shared>) -> Result<Vec<[f64; 4]>, ()> { Ok(st.lock().unwrap().mons.clone()) }

#[tauri::command]
fn log(msg: String) { logf!("js", "{msg}"); }

#[tauri::command]
fn set_dragging(st: State<Shared>, on: bool) { st.lock().unwrap().dragging = on; }

/// The webview decides which element is under the pointer; the OS cursor is set here so it cannot
/// stick on the hand after leaving a button (WebView2 sometimes misses WM_SETCURSOR on a
/// transparent, click-through overlay window).
#[tauri::command]
fn set_cursor(hand: bool) {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::{LoadCursorW, SetCursor, IDC_ARROW, IDC_HAND};
        let id = if hand { IDC_HAND } else { IDC_ARROW };
        if let Ok(c) = LoadCursorW(None, id) { SetCursor(c); }
    }
    #[cfg(not(windows))]
    let _ = hand;
}

fn main() {
    // Check for a second copy before touching the log: both instances would open the same file,
    // and the losing one would rotate/truncate the winner's history on its way out.
    if already_running() {
        return;
    }
    let migration = paths::migrate();
    logger::init();
    logf!("boot", "data folder: {}", paths::data_dir().display());
    for line in migration { logf!("paths", "{line}"); }
    std::panic::set_hook(Box::new(|info| {
        let bt = std::backtrace::Backtrace::force_capture();
        logf!("panic", "{info}\n{bt}");
    }));
    let shared: Shared = Arc::new(Mutex::new(Hit::default()));
    tauri::Builder::default()
        // tao registers raw mouse/keyboard input for the process by default; while this window
        // has focus, raw input in the same process stops Windows delivering WH_KEYBOARD_LL
        // callbacks (wry#1761), leaving the island's keyboard hooks deaf. Always maps to
        // RIDEV_REMOVE, so tao never registers raw input here.
        .device_event_filter(tauri::DeviceEventFilter::Always)
        // The streaming recognizer lives in the webview and needs the microphone. Without this hook
        // WebView2 denies the request and dictation silently falls back to the slow Windows engine.
        // The recognizer also needs tauri.conf.json's browser flag that turns off the Ceto speech
        // service: that endpoint answers 403 inside WebView2, which surfaces as a "network" error.
        .on_permission_request(|_webview, kind| match kind {
            tauri::webview::PermissionKind::Microphone => tauri::webview::PermissionResponse::Allow,
            _ => tauri::webview::PermissionResponse::Default,
        })
        .manage(shared.clone())
        .invoke_handler(tauri::generate_handler![
            media::media_poll, media::media_art, media::media_control, media::media_seek, set_hit_rect, set_box, set_dragging, set_cursor, log, get_ptr, get_monitors, stt::stt_state, stt::stt_toggle, stt::stt_stop,
            stt::stt_engine, stt::stt_ended, stt::stt_type,
            hotkey::stt_settings, hotkey::set_stt_hold, hotkey::record_shortcut, hotkey::record_submit, hotkey::cancel_record_shortcut, hotkey::reset_shortcut,
autostart::autostart_get, autostart::autostart_set,
            stats::stats, mixer::mixer_get, mixer::mixer_set_vol, mixer::mixer_set_mute,
            launcher::launcher_open, launcher::launcher_search, launcher::launcher_status,
            launcher::launcher_activate, launcher::launcher_copy, launcher::launcher_forget,
            launcher::launcher_complete, launcher::launcher_menu, launcher::launcher_action,
            launcher::launcher_preview, launcher::launcher_icon, launcher::launcher_focus,
            launcher::launcher_blur
        ])
        .setup(move |app| {
            logf!("win", "setup: initialising the dictation shortcut");
            stt::bind(app.handle().clone());
            // Warm the recognition thread now: its WinRT apartment and (when speech is already
            // configured) the compiled dictation grammar are ready before the first key press.
            stt::warm();
            hotkey::init();
            autostart::init();
            if let Err(e) = tray::init(app.handle()) { logf!("tray", "could not add the tray icon: {e}"); }
            logf!("win", "setup: starting stats");
            stats::start();
            media::watch(app.handle().clone());
            // The island's Search page: Start-menu apps, files, history and previews.
            app.manage(launcher::init(app.handle().clone()));

            // The window is a small patch of the desktop, not the whole screen: it only ever covers
            // the island. Its position is re-sent by the UI as the island moves; the layout here is
            // re-read on a timer below, because a resolution switch or a Parsec / remote display
            // changes the monitor union while the app is running.
            let win = app.get_webview_window("main").unwrap();
            let (minx, miny, ow, oh, scale, list) = layout_of(&win, None)?;
            for m in &list {
                logf!("win", "monitor {}x{} at {},{}", m[2], m[3], m[0], m[1]);
            }
            // Only the island's patch of screen is painted. The webview still uses desktop
            // coordinates and is shifted by the window origin, so the island does not move.
            win.set_position(PhysicalPosition::new(minx, miny))?;
            win.set_size(box_size(scale))?;
            logf!("win", "overlay box {:.0}x{:.0} at {minx},{miny} (scale {scale:.2})", BOX_W * scale, BOX_H * scale);
            {
                let mut g = shared.lock().unwrap();
                g.mons = list.clone();
                g.org = (minx, miny, scale);
            }
            win.set_ignore_cursor_events(true)?;

            // Window stays fully click-through. Rust reads the mouse and pushes every change to the UI;
            // the old 16 ms JS poll missed fast clicks and kept a 60 Hz timer alive for nothing.
            let hwnd = win.hwnd()?.0 as isize;
            strip_system_menu(hwnd);
            // The overlay origin is refreshed with the monitor layout; cache it for cursor math.
            let mut ox = minx as f64;
            let mut oy = miny as f64;
            let mut scale = scale;
            let mut css = list;
            let mut geo = (minx, miny, ow, oh, scale);
            let mut next_layout = Instant::now() + Duration::from_secs(2);
            OVERLAY.store(hwnd, Ordering::Relaxed);
            let winc = win.clone();
            let app = app.handle().clone();
            logf!("win", "mouse thread starting, hwnd={hwnd} scale={scale}");
            thread::spawn(move || {
                let mut interactive = false;
                let mut hidden = false;
                let mut fs = false;
                let mut next_fs = Instant::now();
                let mut fs_seen: Option<(bool, bool, bool)> = None;
                let mut next_fs_emit = Instant::now();
                let mut sent: Option<Ptr> = None;
                let mut ticks = 0u32;
                loop {
                    let (dragging, down0) = { let g = shared.lock().unwrap(); (g.dragging, g.p.2) };
                    // 8 ms while the island can be grabbed, 32 ms otherwise, 100 ms while a game owns the mouse
                    let ms = if hidden { 100 } else if interactive || dragging || down0 { 8 } else { 32 };
                    thread::sleep(Duration::from_millis(ms));
                    ticks += 1;
                    let now = Instant::now();
                    // Windows can change the monitor union under us: a resolution switch, or a
                    // Parsec / remote display connecting or disconnecting. Re-read it and move the
                    // overlay with the desktop; the UI gets the new monitor list and re-places the
                    // island, so it never stays at the old screen's coordinates.
                    // A DPI change (dragging to a differently scaled monitor) may never reach
                    // Tauri's cache; poll Win32 every tick and force the layout pass immediately.
                    if let Some(s) = window_scale(hwnd) {
                        if (s - scale).abs() > 0.01 { next_layout = now; }
                    }
                    if now >= next_layout {
                        next_layout = now + Duration::from_secs(2);
                        if let Ok((nx, ny, nw, nh, ns, nl)) = layout_of(&winc, window_scale(hwnd)) {
                            if (nx, ny, nw, nh, ns) != geo || nl != css {
                                geo = (nx, ny, nw, nh, ns);
                                ox = nx as f64;
                                oy = ny as f64;
                                scale = ns;
                                css = nl.clone();
                                // The desktop moved under the island: the same box is now at a
                                // different physical position, and a new scale means a new size.
                                let _ = winc.set_size(box_size(ns));
                                // Update the state under the lock, then place the *current* box on
                                // the main thread: SetWindowPos on a window owned by another thread
                                // blocks until that thread pumps, so calling it here while holding
                                // the lock could deadlock with set_box. The main thread also runs
                                // set_box, so the two placements can never race or go stale.
                                {
                                    let mut g = shared.lock().unwrap();
                                    g.mons = nl.clone();
                                    g.org = (nx, ny, ns);
                                }
                                let (st, w) = (shared.clone(), winc.clone());
                                let _ = app.run_on_main_thread(move || {
                                    let g = st.lock().unwrap();
                                    if let Some(b) = g.box_ { place_box(&w, b, g.org); }
                                });
                                let _ = app.emit("mons", nl);
                                logf!("win", "display change: desktop {nw}x{nh} at {nx},{ny} scale {ns:.2}");
                            }
                        }
                    }
                    if now >= next_fs { fs = fullscreen_app(hwnd); next_fs = now + Duration::from_millis(250); }
                    // The cursor only tells exclusive from windowed fullscreen; skip the call entirely
                    // while no fullscreen app is in front (the common case).
                    let cur = !fs || cursor_visible();
                    // fullscreen game in front AND its cursor is hidden (mouse-look gameplay): island stays visible
                    // but never takes the mouse. If the cursor is showing (menus), the island stays usable.
                    let sup = fs && !cur;
                    // a windowed/borderless fullscreen app (the cursor is still there) can ask the island to hide
                    let wfs = fs && cur;
                    // Only a real fullscreen-exclusive D3D app owns the display. A borderless window,
                    // or a game in windowed fullscreen that hides the cursor, does not: the island
                    // stays visible over it and only its input is paused while the mouse is captured.
                    let ex = fs && exclusive_fullscreen();
                    let changed = fs_seen != Some((fs, wfs, ex));
                    if changed {
                        logf!("ptr", "foreground: {}", if !fs { "no fullscreen app" } else if ex { "exclusive fullscreen app" } else { "windowed fullscreen app" });
                    }
                    // re-send every couple of seconds so a reloaded webview recovers the state
                    if changed || now >= next_fs_emit {
                        fs_seen = Some((fs, wfs, ex));
                        next_fs_emit = now + Duration::from_secs(2);
                        let _ = app.emit("fs", serde_json::json!({ "full": fs, "windowed": wfs, "exclusive": ex }));
                    }
                    if sup != hidden {
                        hidden = sup;
                        if sup {
                            interactive = false;
                            let _ = winc.set_ignore_cursor_events(true);
                            let mut g = shared.lock().unwrap();
                            g.dragging = false;
                            g.p = (-1e6, -1e6, false, false);
                            drop(g);
                            let p = Ptr { x: -1e6, y: -1e6, down: false, inside: false };
                            let _ = app.emit("ptr", p.clone());
                            sent = Some(p);
                            logf!("ptr", "fullscreen app with a hidden cursor: island input paused");
                        } else {
                            logf!("ptr", "fullscreen app gone: island input resumed");
                        }
                    }
                    if hidden { continue; }
                    let Some((px, py)) = cursor_at(ox, oy) else { continue };
                    let (x, y) = (px / scale, py / scale);
                    let down = lbutton();
                    let (r, dragging) = { let g = shared.lock().unwrap(); (g.r, g.dragging) };
                    // One rectangle for both hover routing and mouse capture, with the same 1 px
                    // tolerance for DPI rounding: a 10 px hover pad but a 1 px capture pad made the
                    // island light up outside the area that actually received clicks.
                    let inside = r[2] > 0.0 && x >= r[0] - 1.0 && x <= r[0] + r[2] + 1.0 && y >= r[1] - 1.0 && y <= r[1] + r[3] + 1.0;
                    let over = inside;
                    let want = over || dragging;
                    if want != interactive {
                        interactive = want;
                        let _ = winc.set_ignore_cursor_events(!want);
                        logf!("ptr", "click-through {} at ({x:.0},{y:.0})", if want { "off (island takes the mouse)" } else { "on" });
                    }
                    shared.lock().unwrap().p = (x, y, down, inside);
                    // Push press/release/hover edges immediately (a fast click is two ticks of the same
                    // mouse), stream while a button is held inside the island (drag and scrub), and keep a
                    // once-a-second heartbeat so a reloaded webview always recovers the state.
                    let edge = sent.as_ref().map_or(true, |p| p.down != down || p.inside != inside);
                    let moved = sent.as_ref().map_or(true, |p| (p.x - x).abs() >= 0.5 || (p.y - y).abs() >= 0.5);
                    if edge || dragging || (down && inside) || (moved && inside) || ticks % 32 == 0 {
                        let p = Ptr { x, y, down, inside };
                        let _ = app.emit("ptr", p.clone());
                        sent = Some(p);
                    }
                }
            });
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running IslandWin");
}

#[cfg(all(test, windows))]
mod fullscreen_tests {
    use super::*;
    use windows::Win32::Foundation::RECT;

    fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT { left, top, right, bottom }
    }

    #[test]
    fn monitor_cover_must_be_complete() {
        let m = rect(0, 0, 1920, 1080);
        assert!(covers_monitor(rect(0, 0, 1920, 1080), m));
        assert!(covers_monitor(rect(-1, -1, 1921, 1081), m));
        assert!(!covers_monitor(rect(0, 0, 1920, 1040), m));
        assert!(!covers_monitor(rect(0, 0, 1280, 720), m));
    }

    #[test]
    fn maximized_framed_window_is_not_fullscreen() {
        let m = rect(0, 0, 1920, 1080);
        // Windows 11 with an auto-hiding taskbar: a maximized normal window reaches every edge but
        // still has its title bar, so it must not hide the island.
        assert!(!fullscreen_rect(true, true, m, m));
        // borderless fullscreen game
        assert!(fullscreen_rect(true, false, m, m));
        assert!(fullscreen_rect(false, false, m, m));
        // ordinary window above the taskbar
        assert!(!fullscreen_rect(false, true, rect(0, 0, 1920, 1040), m));
    }
}
