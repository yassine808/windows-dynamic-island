//! The launcher's global hotkey, read from Heimdall's `config.toml` (`hotkey`, default
//! "Alt+Space"). Watched with one low-level keyboard hook: that wins over another app's
//! `RegisterHotKey` (a running Heimdall), honours `passthrough` and `game_mode` (the key keeps
//! its normal meaning there), and also understands Heimdall's modifier-only gestures "Win"
//! and "Double Ctrl". The `Win` tap relies on Heimdall's reserved-key mask (`winkey.rs`, MIT).

use super::config;

/// What the configured `hotkey` string means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spec {
    /// An ordinary chord from `config::parse_hotkey`: modifier bits + virtual-key code.
    Combo { mods: u32, vk: u32 },
    /// Tap the Windows key on its own.
    Win,
    /// Press Ctrl twice in a row.
    DoubleCtrl,
    /// Unrecognised or unusable: the hook stays quiet.
    None,
}

pub fn compile(hotkey: &str) -> Spec {
    let s = hotkey.trim();
    if config::is_win_key(s) {
        Spec::Win
    } else if config::is_double_ctrl(s) {
        Spec::DoubleCtrl
    } else if let Some((mods, vk)) = config::parse_hotkey(s) {
        Spec::Combo { mods, vk }
    } else {
        Spec::None
    }
}

#[cfg(windows)]
mod imp {
    use super::{compile, Spec};
    use crate::launcher::config::{self, Config};
    use std::sync::{
        atomic::Ordering,
        mpsc::{self, RecvTimeoutError},
        Mutex, OnceLock,
    };
    use std::time::Duration;
    use tauri::{AppHandle, Emitter};
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
        KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, VIRTUAL_KEY, VK_LWIN, VK_RWIN,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, DispatchMessageW, GetForegroundWindow, GetMessageW, SetWindowsHookExW,
        TranslateMessage, UnhookWindowsHookEx, KBDLLHOOKSTRUCT, LLKHF_UP, MSG, WH_KEYBOARD_LL,
    };

    /// Reserve, unassigned virtual key used to mask a bare Win tap (same as AutoHotkey / Heimdall).
    const MASK: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);

    struct Hot {
        cfg: Config,
        spec: Spec,
        /// VK of the combo whose key-down was swallowed and will fire on its key-up (0 = none).
        armed: u32,
        tap: Tap,
        twice: Twice,
    }

    static HOT: OnceLock<Mutex<Hot>> = OnceLock::new();
    static OPEN_TX: OnceLock<mpsc::Sender<()>> = OnceLock::new();

    fn down(vk: u16) -> bool {
        unsafe { (GetAsyncKeyState(vk as i32) as u16) & 0x8000 != 0 }
    }

    /// RegisterHotKey-style modifier bits (1 Alt, 2 Ctrl, 4 Shift, 8 Win). AltGr is reported as
    /// LCtrl + RAlt; counting the right Alt as a real Alt would eat AltGr+Space on many layouts.
    fn mods_bits() -> u32 {
        let altgr = down(0xA5) && down(0xA2);
        let mut m = 0;
        if down(0x12) && !altgr { m |= 1; }
        if down(0x11) || down(0xA2) || down(0xA3) { m |= 2; }
        if down(0x10) { m |= 4; }
        if down(0x5B) || down(0x5C) { m |= 8; }
        m
    }

    /// The hotkey keeps its normal meaning in passthrough apps and (with game_mode) while an
    /// exclusive-fullscreen game owns the foreground. Windowed/borderless fullscreen apps and
    /// videos never block it.
    fn allowed(cfg: &Config) -> bool {
        let overlay = HWND(crate::OVERLAY.load(Ordering::Relaxed) as *mut _);
        let fg = unsafe { GetForegroundWindow() };
        if fg.0.is_null() || fg == overlay {
            return true;
        }
        let exe = super::super::platform::process_path(fg)
            .map(|p| super::super::platform::file_name(&p).to_ascii_lowercase())
            .unwrap_or_default();
        if !exe.is_empty()
            && cfg.passthrough.iter().any(|p| {
                super::super::platform::file_name(p.trim()).to_ascii_lowercase() == exe
            })
        {
            return false;
        }
        if cfg.game_mode && exe != "explorer.exe" && crate::exclusive_fullscreen() {
            return false;
        }
        true
    }

    fn fire() {
        if let Some(tx) = OPEN_TX.get() {
            let _ = tx.send(());
        }
    }

    #[derive(Debug, PartialEq)]
    enum Act {
        Pass,
        Tapped,
    }

    /// Tracks one press of the Win key: a tap is Win down and up with no other key in between.
    #[derive(Default)]
    struct Tap {
        held: u32,
        other: bool,
    }

    impl Tap {
        fn key(&mut self, vk: u32, down: bool, was_down: bool) -> Act {
            let win = vk == VK_LWIN.0 as u32 || vk == VK_RWIN.0 as u32;
            if win && down {
                // A fresh press always starts over: a key-up we never saw (Win+L, UAC) must not
                // turn the next tap into a "shortcut".
                if self.held != vk || !was_down {
                    self.held = vk;
                    self.other = false;
                }
            } else if down {
                if self.held != 0 {
                    self.other = true;
                }
            } else if win && self.held == vk {
                self.held = 0;
                if !self.other {
                    return Act::Tapped;
                }
            }
            Act::Pass
        }
    }

    /// Tracks Ctrl pressed twice in a row, each press shorter than 300 ms and within 400 ms.
    #[derive(Default)]
    struct Twice {
        down_at: Option<u32>,
        last_up: Option<u32>,
    }

    impl Twice {
        fn key(&mut self, vk: u32, down: bool, was_down: bool, time: u32) -> bool {
            let ctrl = matches!(vk, 0x11 | 0xA2 | 0xA3);
            if !ctrl {
                if down {
                    *self = Twice::default();
                }
                return false;
            }
            if down {
                if !was_down {
                    self.down_at = Some(time);
                }
                return false;
            }
            let Some(at) = self.down_at.take() else { return false };
            if time.wrapping_sub(at) > 300 {
                self.last_up = None;
                return false;
            }
            if self.last_up.is_some_and(|up| at.wrapping_sub(up) <= 400) {
                self.last_up = None;
                return true;
            }
            self.last_up = Some(time);
            false
        }
    }

    /// Swallow the real Win key-up and replay it after the mask key, so the Start menu stays
    /// closed while Win+key shortcuts keep working.
    unsafe fn replay_win_tap(vk: u32) {
        let key = |vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: flags, time: 0, dwExtraInfo: 0 } },
        };
        let inputs = [
            key(MASK, KEYBD_EVENT_FLAGS(0)),
            key(MASK, KEYEVENTF_KEYUP),
            key(VIRTUAL_KEY(vk as u16), KEYEVENTF_KEYUP | KEYEVENTF_EXTENDEDKEY),
        ];
        SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
    }

    unsafe extern "system" fn hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
        if code >= 0 {
            let kb = &*(lp.0 as *const KBDLLHOOKSTRUCT);
            // Injected input counts too (a keystroke from another tool is a real trigger).
            if let Some(hot) = HOT.get() {
                let mut h = match hot.lock() {
                    Ok(g) => g,
                    Err(e) => e.into_inner(),
                };
                let raw = kb.vkCode;
                let is_down = kb.flags.0 & LLKHF_UP.0 == 0;
                match h.spec {
                    Spec::None => {}
                    Spec::Combo { mods, vk } => {
                        if raw == vk {
                            if is_down {
                                // Fire on the key-up: auto-repeat downs are swallowed, and a
                                // key-up we never see can never leave the next press stuck.
                                if mods_bits() == mods && allowed(&h.cfg) {
                                    h.armed = raw;
                                    return LRESULT(1);
                                }
                                h.armed = 0;
                            } else if h.armed == raw {
                                h.armed = 0;
                                fire();
                                return LRESULT(1);
                            }
                        }
                    }
                    Spec::Win => {
                        let was_down = (GetAsyncKeyState(raw as i32) as u16) & 0x8000 != 0;
                        if h.tap.key(raw, is_down, was_down) == Act::Tapped && allowed(&h.cfg) {
                            replay_win_tap(raw);
                            fire();
                            return LRESULT(1);
                        }
                    }
                    Spec::DoubleCtrl => {
                        let was_down = (GetAsyncKeyState(raw as i32) as u16) & 0x8000 != 0;
                        if h.twice.key(raw, is_down, was_down, kb.time) && allowed(&h.cfg) {
                            fire();
                        }
                    }
                }
            }
        }
        CallNextHookEx(None, code, wp, lp)
    }

    fn describe(hotkey: &str, spec: Spec) -> String {
        match spec {
            Spec::Combo { .. } => format!("{hotkey:?}"),
            Spec::Win => format!("{hotkey:?} (Win tap)"),
            Spec::DoubleCtrl => format!("{hotkey:?} (double Ctrl)"),
            Spec::None => format!("{hotkey:?} (unrecognised, hotkey disabled)"),
        }
    }

    fn swap_config(new_cfg: Config) {
        let Some(hot) = HOT.get() else { return };
        let mut h = match hot.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        let spec = compile(&new_cfg.hotkey);
        if new_cfg.hotkey != h.cfg.hotkey {
            super::super::log(format!("hotkey: now {}", describe(&new_cfg.hotkey, spec)));
        }
        if spec != h.spec {
            h.armed = 0;
            h.tap = Tap::default();
            h.twice = Twice::default();
        }
        h.cfg = new_cfg;
        h.spec = spec;
    }

    pub fn start(app: AppHandle) {
        let (tx, rx) = mpsc::channel::<()>();
        if OPEN_TX.set(tx).is_err() {
            return;
        }
        let mut loader = config::Loader::new();
        let cfg = loader.poll().unwrap_or_default();
        let spec = compile(&cfg.hotkey);
        super::super::log(format!("hotkey: armed on {}", describe(&cfg.hotkey, spec)));
        if HOT
            .set(Mutex::new(Hot { cfg, spec, armed: 0, tap: Tap::default(), twice: Twice::default() }))
            .is_err()
        {
            return;
        }

        // Low-level hooks only fire while their thread pumps messages.
        std::thread::Builder::new()
            .name("launcher-hotkey".into())
            .spawn(move || unsafe {
                match SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook), None, 0) {
                    Ok(h) => {
                        let mut msg = MSG::default();
                        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                            let _ = TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                        let _ = UnhookWindowsHookEx(h);
                    }
                    Err(e) => super::super::log(format!("hotkey: keyboard hook failed: {e}")),
                }
            })
            .ok();

        // Reload config.toml while running, and hand triggers to the webview from this thread.
        std::thread::Builder::new()
            .name("launcher-hotkey-events".into())
            .spawn(move || loop {
                match rx.recv_timeout(Duration::from_millis(750)) {
                    Ok(()) => {
                        super::super::log("hotkey: open Search".into());
                        let _ = app.emit("launcher://open", ());
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        if let Some(new_cfg) = loader.poll() {
                            swap_config(new_cfg);
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            })
            .ok();
    }
}

#[cfg(not(windows))]
mod imp {
    use tauri::AppHandle;
    pub fn start(_app: AppHandle) {}
}

pub use imp::start;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiles_the_configured_hotkey() {
        assert_eq!(compile("Alt+Space"), Spec::Combo { mods: 1, vk: 0x20 });
        assert_eq!(compile(" Ctrl+Shift+K "), Spec::Combo { mods: 6, vk: 0x4B });
        assert_eq!(compile("F5"), Spec::Combo { mods: 0, vk: 0x74 });
        assert_eq!(compile("Win"), Spec::Win);
        assert_eq!(compile(" windows "), Spec::Win);
        assert_eq!(compile("Double Ctrl"), Spec::DoubleCtrl);
        assert_eq!(compile("nonsense"), Spec::None);
    }
}
