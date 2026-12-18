//! Heimdall's launcher engine inside IslandWin.
//!
//! The island's Search page is the UI; this module owns the data and the OS
//! side: Start-menu apps, the file index, usage history, icons, previews and
//! the open / reveal / copy / power actions. Vendored and adapted from
//! Heimdall 1.0.8 (`crates/heimdall/src`, MIT, Copyright (c) 2026 Ethan
//! Dsouza (Kryzern)); see `vendor/heimdall-core/LICENSE` and README.

// Vendored Heimdall modules keep a few helpers the island's Search page does not call.
#![allow(dead_code)]

mod actions;
mod apps;
mod config;
mod files;
mod flow;
mod history;
mod items;
mod menu;
mod platform;
mod shell;
mod sources;

use crate::launcher::items::{Action, Icon, Internal, Item};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use tauri::{AppHandle, Emitter};
use windows::Win32::Foundation::HWND;

/// One line to IslandWin's log file.
pub fn log(msg: String) {
    crate::logger::write("launcher", &msg);
}

pub type Shared = Arc<State>;

/// The launcher lives behind one lock; slow shell calls run on the worker.
pub struct State {
    inner: Mutex<Inner>,
    shell: shell::Worker,
    icons: Mutex<HashMap<(String, u32), Option<String>>>,
    app: AppHandle,
}

struct Inner {
    cfg: config::Config,
    loader: config::Loader,
    apps: Vec<apps::App>,
    applets: Vec<apps::Applet>,
    recent: Vec<String>,
    history: history::History,
    files: files::FileSearch,
    instant_rows: Vec<Item>,
    file_rows: Vec<Item>,
    items: Vec<Item>,
    by_uid: HashMap<u64, Item>,
    next_uid: u64,
    qid: u64,
    query: String,
    mode: sources::Mode,
    confirm_key: Option<String>,
    pending: bool,
    apps_ready: bool,
}

/// One row as the React list renders it.
#[derive(Clone, Serialize)]
pub struct Row {
    pub uid: u64,
    pub title: String,
    pub subtitle: String,
    /// `Kind::label()`, shown as the right-hand badge.
    pub kind: &'static str,
    /// Segoe Fluent Icons glyph, when the row has one.
    pub glyph: Option<char>,
    /// Shell path for an extracted icon.
    pub shell: Option<String>,
    /// UTF-16 ranges of `title` to highlight.
    pub hl: Vec<(u32, u32)>,
    /// Needs a second Enter (restart, shut down, sign out, hibernate).
    pub confirm: bool,
    /// Right-hand value, e.g. "Pinned".
    pub value: String,
    /// What Enter does, e.g. "Open", "Launch", "Copy".
    pub verb: &'static str,
}

#[derive(Serialize)]
pub struct SearchReply {
    pub qid: u64,
    pub rows: Vec<Row>,
    /// The file index is still answering; more rows arrive on `launcher://files`.
    pub pending: bool,
    pub mode: &'static str,
    pub service: bool,
    pub entries: u64,
    pub ready: bool,
    pub apps_ready: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatusReply {
    pub service: bool,
    pub building: bool,
    pub entries: u64,
    pub ready: bool,
    pub apps_ready: bool,
}

#[derive(Default, Serialize)]
pub struct ActReply {
    /// First Enter on a destructive row: press Enter again.
    pub confirm: bool,
    /// Leave the Search page and collapse the island.
    pub close: bool,
    /// Replace the search text (tips, Flow import result, note errors).
    pub query: Option<String>,
    /// Re-run the current search.
    pub refresh: bool,
    /// Switch the island to a page (5 = Settings).
    pub page: Option<u8>,
}

#[derive(Serialize)]
pub struct MenuEntry {
    pub act: &'static str,
    pub label: &'static str,
    pub shortcut: &'static str,
    pub sep: bool,
}

#[derive(Clone, Serialize)]
struct FileReply {
    qid: u64,
    rows: Vec<Row>,
}

/// Focus ticket from `hotkey::grab_focus`, handed back on blur.
#[derive(Serialize, Deserialize)]
pub struct Focus {
    hwnd: isize,
    ex: isize,
    prev: isize,
}

fn overlay_hwnd() -> HWND {
    HWND(crate::OVERLAY.load(Ordering::Relaxed) as *mut _)
}

fn mode_name(m: sources::Mode) -> &'static str {
    match m {
        sources::Mode::Recent => "recent",
        sources::Mode::Normal => "normal",
        sources::Mode::Windows => "windows",
        sources::Mode::Path => "path",
        sources::Mode::Help => "help",
        sources::Mode::Settings => "settings",
    }
}

fn row_of(uid: u64, it: &Item) -> Row {
    let (glyph, shell) = match &it.icon {
        Icon::Glyph(c) => (Some(*c), None),
        Icon::Shell(p) => (None, Some(p.clone())),
        Icon::None => (None, None),
    };
    Row {
        uid,
        title: it.title.clone(),
        subtitle: it.subtitle.clone(),
        kind: it.kind.label(),
        glyph,
        shell,
        hl: it.hl.clone(),
        confirm: it.confirm,
        value: it.value.clone(),
        verb: it.verb(),
    }
}

impl State {
    /// Sort, de-duplicate and hand out action ids for the current row set.
    fn merge(g: &mut Inner) -> Vec<Row> {
        let q = g.query.clone();
        let mut all: Vec<Item> = g.instant_rows.iter().chain(g.file_rows.iter()).cloned().collect();
        if g.mode == sources::Mode::Normal {
            for it in &mut all {
                it.score += g.history.boost(&q, &it.key);
            }
        }
        all.sort_by(|a, b| b.score.cmp(&a.score));
        let mut seen = std::collections::HashSet::new();
        all.retain(|it| it.key.is_empty() || seen.insert(it.key.clone()));
        all.truncate(60);
        if g.by_uid.len() > 4000 {
            g.by_uid.clear();
        }
        let rows = all
            .iter()
            .map(|it| {
                let uid = g.next_uid;
                g.next_uid += 1;
                g.by_uid.insert(uid, it.clone());
                row_of(uid, it)
            })
            .collect();
        g.items = all;
        rows
    }

    /// Reload `config.toml` when it changed, then search `q`.
    fn search_locked(g: &mut Inner, q: &str) -> Vec<Row> {
        g.qid += 1;
        g.confirm_key = None;
        g.query = q.to_string();
        g.mode = sources::mode(q);
        let ctx = sources::Ctx {
            apps: &g.apps,
            applets: &g.applets,
            cfg: &g.cfg,
            service: g.files.status.service.load(Ordering::Relaxed),
        };
        let (instant, want_files) = sources::instant(q, &ctx, overlay_hwnd());
        g.instant_rows = instant;
        if g.mode == sources::Mode::Recent {
            // Pins first, then the most used and recent files.
            let mut rows = g.history.pins();
            if g.cfg.show_recent {
                for r in g.history.top(5).into_iter().chain(sources::recent_items(&g.recent)) {
                    if !rows.iter().any(|x| x.key == r.key) {
                        rows.push(r);
                    }
                }
            }
            rows.truncate(g.cfg.max_recent.clamp(3, 14));
            for (i, r) in rows.iter_mut().enumerate() {
                r.score = 1000 - i as i32;
            }
            g.instant_rows = rows;
        }
        if want_files {
            let mut fq = q.to_string();
            for x in &g.cfg.exclude {
                fq.push_str(&format!(" -in:\"{}\"", x.replace('"', "")));
            }
            g.files.query(g.qid, &fq);
            g.pending = true;
            // Keep rows that still match so the list doesn't flicker while typing.
            let ql = q.to_lowercase();
            let toks: Vec<&str> = ql.split_whitespace().filter(|t| !t.contains(':')).collect();
            g.file_rows.retain(|it| {
                let p = it.path.as_deref().unwrap_or("").to_lowercase();
                toks.iter().all(|t| p.contains(t))
            });
        } else {
            g.file_rows.clear();
            g.pending = false;
        }
        Self::merge(g)
    }

    fn search(&self, q: &str) -> SearchReply {
        let mut g = self.inner.lock().unwrap();
        if let Some(cfg) = g.loader.poll() {
            g.cfg = cfg;
        }
        let rows = Self::search_locked(&mut g, q);
        SearchReply {
            qid: g.qid,
            rows,
            pending: g.pending,
            mode: mode_name(g.mode),
            service: g.files.status.service.load(Ordering::Relaxed),
            entries: g.files.status.entries.load(Ordering::Relaxed),
            ready: g.files.ready(),
            apps_ready: g.apps_ready,
        }
    }

    fn open(&self) -> SearchReply {
        self.search("")
    }

    fn status(&self) -> StatusReply {
        let g = self.inner.lock().unwrap();
        StatusReply {
            service: g.files.status.service.load(Ordering::Relaxed),
            building: g.files.status.building.load(Ordering::Relaxed),
            entries: g.files.status.entries.load(Ordering::Relaxed),
            ready: g.files.ready(),
            apps_ready: g.apps_ready,
        }
    }

    fn internal(&self, g: &mut Inner, cmd: Internal) -> ActReply {
        match cmd {
            Internal::Quit => {
                g.history.save();
                self.app.exit(0);
                ActReply { close: true, ..ActReply::default() }
            }
            Internal::Settings => ActReply { page: Some(5), ..ActReply::default() },
            Internal::EditConfig => {
                let p = config::path();
                if !p.exists() {
                    config::save(&g.cfg);
                }
                actions::open(&p.to_string_lossy(), false);
                ActReply { close: true, ..ActReply::default() }
            }
            Internal::ReloadIndex => {
                g.files.rebuild();
                ActReply { refresh: true, ..ActReply::default() }
            }
            Internal::ImportFlow => {
                let added = flow::import(&mut g.cfg);
                config::save(&g.cfg);
                ActReply { query: Some(format!("Imported {added} web searches from Flow Launcher")), refresh: true, ..ActReply::default() }
            }
            Internal::ClearRecent => {
                g.history.clear();
                g.history.save();
                g.recent.clear();
                ActReply { refresh: true, ..ActReply::default() }
            }
        }
    }

    fn activate(&self, uid: u64, ctrl: bool, shift: bool, confirmed: bool) -> ActReply {
        let mut g = self.inner.lock().unwrap();
        let Some(it) = g.by_uid.get(&uid).cloned() else { return ActReply::default() };
        // The UI clears its prompt when the selection moves, so a bare Enter always re-arms.
        if it.confirm && (!confirmed || g.confirm_key.as_deref() != Some(it.key.as_str())) {
            g.confirm_key = Some(it.key.clone());
            return ActReply { confirm: true, ..ActReply::default() };
        }
        g.confirm_key = None;
        let hwnd = overlay_hwnd();
        let q = g.query.clone();
        let mut out = ActReply::default();
        match &it.action {
            Action::Open(target) => {
                if ctrl && shift {
                    actions::open_async(it.path.as_deref().unwrap_or(target), true);
                } else if ctrl {
                    if let Some(p) = it.path.as_deref() {
                        actions::reveal(p);
                    }
                } else {
                    actions::open_async(target, false);
                }
            }
            Action::Url(u) => actions::open_async(u, false),
            Action::Copy(s) => actions::copy_text(hwnd, s),
            Action::System(c) => {
                actions::system(*c, hwnd);
                out.close = true;
                return out;
            }
            Action::Window(h) => {
                actions::switch_to(*h);
                out.close = true;
                return out;
            }
            Action::Heimdall(cmd) => return self.internal(&mut g, *cmd),
            Action::Insert(s) => {
                out.query = Some(s.clone());
                out.refresh = true;
                return out;
            }
            Action::Note(text) => {
                if let Err(e) = sources::save_note(&g.cfg, text) {
                    log(format!("note: {e}"));
                    out.query = Some(format!("Couldn't save the note: {e}"));
                    out.refresh = true;
                    return out;
                }
            }
        }
        if !matches!(it.action, Action::Window(_) | Action::Heimdall(_) | Action::Note(_)) {
            g.history.record(&q, &it);
        }
        g.history.save();
        out.close = true;
        out
    }

    /// Ctrl+C: the row's copy string, else its path, else its title.
    /// Returns true when the island should close (`close_on_copy` and a path).
    fn copy(&self, uid: u64) -> bool {
        let g = self.inner.lock().unwrap();
        let Some(it) = g.by_uid.get(&uid) else { return false };
        let path = !matches!(it.action, Action::Copy(_)) && it.path.is_some();
        let s = match &it.action {
            Action::Copy(s) => s.clone(),
            _ => it.path.clone().unwrap_or_else(|| it.title.clone()),
        };
        let close = path && g.cfg.close_on_copy;
        drop(g);
        actions::copy_text(overlay_hwnd(), &s);
        close
    }

    fn forget(&self, uid: u64) {
        let mut g = self.inner.lock().unwrap();
        let Some(it) = g.by_uid.get(&uid) else { return };
        let key = it.key.clone();
        g.history.forget(&key);
        g.history.save();
    }

    fn complete(&self, uid: u64) -> Option<String> {
        let g = self.inner.lock().unwrap();
        g.by_uid.get(&uid).and_then(sources::completion)
    }

    fn menu(&self, uid: u64) -> Vec<MenuEntry> {
        fn entry(act: &'static str, label: &'static str, shortcut: &'static str) -> MenuEntry {
            MenuEntry { act, label, shortcut, sep: false }
        }
        let g = self.inner.lock().unwrap();
        let Some(it) = g.by_uid.get(&uid) else { return Vec::new() };
        let mut rows: Vec<MenuEntry> = Vec::new();
        match &it.action {
            Action::Window(_) => {
                rows.push(entry("open", "Switch to", "\u{21B5}"));
                rows.push(entry("close", "Close window", ""));
            }
            Action::Open(target) => {
                rows.push(entry("open", if it.kind == items::Kind::App { "Launch" } else { "Open" }, "\u{21B5}"));
                let ext = it.path.as_deref().unwrap_or(target).rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
                if it.kind == items::Kind::App || matches!(ext.as_deref(), Some("exe" | "lnk" | "bat" | "cmd" | "msi" | "msc")) {
                    rows.push(entry("admin", "Run as administrator", "Ctrl+Shift+\u{21B5}"));
                }
                if it.path.is_some() {
                    rows.push(entry("location", "Open file location", "Ctrl+\u{21B5}"));
                }
                if it.kind == items::Kind::File {
                    rows.push(entry("openwith", "Open with\u{2026}", ""));
                }
                if !it.key.is_empty() {
                    rows.push(if g.history.pinned(&it.key) {
                        entry("pin", "Unpin", "")
                    } else {
                        entry("pin", "Pin to top", "")
                    });
                }
                if it.path.is_some() {
                    rows.push(MenuEntry { act: "", label: "", shortcut: "", sep: true });
                    rows.push(entry("copypath", "Copy path", "Ctrl+C"));
                    rows.push(entry("properties", "Properties", "Alt+\u{21B5}"));
                }
            }
            _ => {}
        }
        rows
    }

    fn action(&self, uid: u64, act: &str) -> ActReply {
        let mut g = self.inner.lock().unwrap();
        let Some(it) = g.by_uid.get(&uid).cloned() else { return ActReply::default() };
        let q = g.query.clone();
        let path = it.path.clone();
        let target = path.clone().or_else(|| if let Action::Open(t) = &it.action { Some(t.clone()) } else { None });
        let mut out = ActReply::default();
        match act {
            "open" => {
                // `activate` takes the lock itself.
                drop(g);
                return self.activate(uid, false, false, false);
            }
            "admin" => {
                if let Some(t) = &target {
                    actions::open_async(t, true);
                    g.history.record(&q, &it);
                    g.history.save();
                    out.close = true;
                }
            }
            "location" => {
                if let Some(p) = &path {
                    actions::reveal(p);
                    out.close = true;
                }
            }
            "openwith" => {
                if let Some(p) = &path {
                    out.close = true;
                    menu::open_with(p);
                }
            }
            "pin" => {
                g.history.toggle_pin(&it);
                g.history.save();
                out.refresh = g.mode == sources::Mode::Recent;
            }
            "copypath" => {
                if let Some(p) = &path {
                    actions::copy_text(overlay_hwnd(), p);
                    out.close = g.cfg.close_on_copy;
                }
            }
            "properties" => {
                if let Some(p) = &path {
                    out.close = true;
                    menu::properties(p);
                }
            }
            "close" => {
                if let Action::Window(h) = it.action {
                    unsafe {
                        use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
                        PostMessageW(HWND(h as *mut _), WM_CLOSE, windows::Win32::Foundation::WPARAM(0), windows::Win32::Foundation::LPARAM(0)).ok()
                    };
                    g.instant_rows.retain(|r| !matches!(r.action, Action::Window(x) if x == h));
                    out.refresh = true;
                }
            }
            _ => {}
        }
        out
    }

    fn preview(&self, uid: u64, px: u32) -> Option<shell::Preview> {
        let path = {
            let g = self.inner.lock().unwrap();
            g.by_uid.get(&uid)?.path.clone()?
        };
        Some(self.shell.preview(path, px))
    }

    fn icon(&self, key: &str, px: u32) -> Option<String> {
        let cache_key = (key.to_string(), px);
        if let Some(v) = self.icons.lock().unwrap().get(&cache_key) {
            return v.clone();
        }
        let v = self.shell.icon(key.to_string(), px);
        self.icons.lock().unwrap().insert(cache_key, v.clone());
        v
    }
}

/// Build the launcher state and start its two background loaders.
pub fn init(app: AppHandle) -> Shared {
    let mut loader = config::Loader::new();
    let cfg = loader.poll().unwrap_or_default();
    let history = history::History::load();
    let cleared = history.cleared;
    let (files, rx) = files::FileSearch::start();
    let shell = shell::Worker::spawn();
    let state = Arc::new(State {
        inner: Mutex::new(Inner {
            cfg,
            loader,
            apps: Vec::new(),
            applets: Vec::new(),
            recent: Vec::new(),
            history,
            files,
            instant_rows: Vec::new(),
            file_rows: Vec::new(),
            items: Vec::new(),
            by_uid: HashMap::new(),
            next_uid: 1,
            qid: 0,
            query: String::new(),
            mode: sources::Mode::Recent,
            confirm_key: None,
            pending: false,
            apps_ready: false,
        }),
        shell,
        icons: Mutex::new(HashMap::new()),
        app,
    });

    // Start-menu apps and Windows' recent files: one slow shell pass off the
    // UI thread, then the page refreshes itself from the event.
    let s = state.clone();
    std::thread::Builder::new()
        .name("launcher-apps".into())
        .spawn(move || {
            let (a, b) = shell::apps_and_applets();
            let recent = shell::recent_files(40, cleared);
            {
                let mut g = s.inner.lock().unwrap();
                g.apps = a;
                g.applets = b;
                g.recent = recent;
                g.apps_ready = true;
            }
            let _ = s.app.emit("launcher://info", ());
        })
        .ok();

    // File results: keep only the newest query and push the merged list.
    let s = state.clone();
    std::thread::Builder::new()
        .name("launcher-files".into())
        .spawn(move || {
            while let Ok((id, res)) = rx.recv() {
                let payload = {
                    let mut g = s.inner.lock().unwrap();
                    if id != g.qid || g.mode != sources::Mode::Normal {
                        continue;
                    }
                    g.pending = false;
                    g.file_rows = sources::file_items(&res, &g.query);
                    let qid = g.qid;
                    let rows = State::merge(&mut g);
                    FileReply { qid, rows }
                };
                let _ = s.app.emit("launcher://files", payload);
            }
        })
        .ok();

    state
}

#[tauri::command]
pub fn launcher_open(state: tauri::State<'_, Shared>) -> SearchReply {
    state.open()
}

#[tauri::command]
pub fn launcher_search(state: tauri::State<'_, Shared>, q: String) -> SearchReply {
    state.search(&q)
}

#[tauri::command]
pub fn launcher_status(state: tauri::State<'_, Shared>) -> StatusReply {
    state.status()
}

#[tauri::command]
pub fn launcher_activate(state: tauri::State<'_, Shared>, uid: u64, ctrl: bool, shift: bool, confirmed: bool) -> ActReply {
    state.activate(uid, ctrl, shift, confirmed)
}

#[tauri::command]
pub fn launcher_copy(state: tauri::State<'_, Shared>, uid: u64) -> bool {
    state.copy(uid)
}

#[tauri::command]
pub fn launcher_forget(state: tauri::State<'_, Shared>, uid: u64) {
    state.forget(uid)
}

#[tauri::command]
pub fn launcher_complete(state: tauri::State<'_, Shared>, uid: u64) -> Option<String> {
    state.complete(uid)
}

#[tauri::command]
pub fn launcher_menu(state: tauri::State<'_, Shared>, uid: u64) -> Vec<MenuEntry> {
    state.menu(uid)
}

#[tauri::command]
pub fn launcher_action(state: tauri::State<'_, Shared>, uid: u64, act: String) -> ActReply {
    state.action(uid, &act)
}

#[tauri::command]
pub async fn launcher_preview(state: tauri::State<'_, Shared>, uid: u64, px: u32) -> Result<Option<shell::Preview>, ()> {
    let s = state.inner().clone();
    Ok(tauri::async_runtime::spawn_blocking(move || s.preview(uid, px)).await.ok().flatten())
}

#[tauri::command]
pub async fn launcher_icon(state: tauri::State<'_, Shared>, key: String, px: u32) -> Result<Option<String>, ()> {
    let s = state.inner().clone();
    Ok(tauri::async_runtime::spawn_blocking(move || s.icon(&key, px)).await.ok().flatten())
}

/// Let the overlay take the keyboard while the search field is in use.
#[tauri::command]
pub fn launcher_focus(app: tauri::AppHandle) -> Focus {
    let (hwnd, ex, prev) = crate::hotkey::grab_focus(&app);
    Focus { hwnd, ex, prev }
}

/// Give the keyboard back to the app the user was in. `restore = false` leaves the
/// foreground free for whatever was just launched.
#[tauri::command]
pub fn launcher_blur(f: Focus, restore: bool) {
    if restore {
        crate::hotkey::release_focus((f.hwnd, f.ex, f.prev));
    } else {
        crate::hotkey::unfocus((f.hwnd, f.ex));
    }
}
