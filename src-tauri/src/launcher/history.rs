//! Usage history ("frecency"): how often and how recently each result was
//! opened, which result was picked for which query, and pinned results. Stored locally in
//! `%APPDATA%\Heimdall\history.json`; never leaves the machine.

use crate::launcher::items::{Action, Icon, Item, Kind};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Use {
    count: u32,
    last: u64,
    title: String,
    subtitle: String,
    kind: String,
    target: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Pick {
    key: String,
    count: u32,
}

/// A result pinned to the top of the empty-query view.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Pin {
    key: String,
    title: String,
    subtitle: String,
    kind: String,
    target: String,
    path: Option<String>,
    glyph: Option<char>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct History {
    items: HashMap<String, Use>,
    learned: HashMap<String, Pick>,
    pins: Vec<Pin>,
    /// Unix time of the last "Clear recent items": Windows' own recent files
    /// from before then stay hidden.
    pub cleared: u64,
    #[serde(skip)]
    dirty: bool,
}

fn path() -> std::path::PathBuf {
    crate::launcher::config::dir().join("history.json")
}

fn now() -> u64 {
    heimdall_core::query::now_unix()
}

fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::App => "app",
        Kind::Folder => "folder",
        Kind::WinSetting => "setting",
        _ => "file",
    }
}

fn kind_from(name: &str) -> Kind {
    match name {
        "app" => Kind::App,
        "folder" => Kind::Folder,
        "setting" => Kind::WinSetting,
        _ => Kind::File,
    }
}

impl History {
    pub fn load() -> History {
        let mut h: History =
            std::fs::read(path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        // Recent items and learned usage are never shown or saved again: drop any already on disk.
        h.items.clear();
        h.learned.clear();
        h.dirty = false;
        h
    }

    pub fn save(&mut self) {
        if !self.dirty {
            return;
        }
        std::fs::create_dir_all(crate::launcher::config::dir()).ok();
        if let Ok(b) = serde_json::to_vec(self) {
            std::fs::write(path(), b).ok();
        }
        self.dirty = false;
    }

    pub fn forget(&mut self, key: &str) {
        self.items.remove(key);
        self.learned.retain(|_, p| p.key != key);
        self.dirty = true;
    }

    /// Forget everything except pins.
    pub fn clear(&mut self) {
        self.items.clear();
        self.learned.clear();
        self.cleared = now();
        self.dirty = true;
    }

    pub fn pinned(&self, key: &str) -> bool {
        self.pins.iter().any(|p| p.key == key)
    }

    /// Pin a result that opens something, or unpin it if it already is.
    pub fn toggle_pin(&mut self, item: &Item) {
        if let Some(i) = self.pins.iter().position(|p| p.key == item.key) {
            self.pins.remove(i);
        } else if let (false, Action::Open(target)) = (item.key.is_empty(), &item.action) {
            self.pins.push(Pin {
                key: item.key.clone(),
                title: item.title.clone(),
                subtitle: item.subtitle.clone(),
                kind: kind_name(item.kind).into(),
                target: target.clone(),
                path: item.path.clone(),
                glyph: match item.icon {
                    Icon::Glyph(c) => Some(c),
                    _ => None,
                },
            });
        } else {
            return;
        }
        self.dirty = true;
    }

    /// Move the pin `key` to where the pin `to` is now.
    pub fn move_pin(&mut self, key: &str, to: &str) {
        let from = self.pins.iter().position(|p| p.key == key);
        let to = self.pins.iter().position(|p| p.key == to);
        if let (Some(from), Some(to)) = (from, to) {
            let p = self.pins.remove(from);
            self.pins.insert(to, p);
            self.dirty = true;
        }
    }

    /// Pinned results, in the order they were pinned or dragged into.
    pub fn pins(&self) -> Vec<Item> {
        self.pins
            .iter()
            .map(|p| {
                let icon = p.glyph.map(Icon::Glyph).unwrap_or_else(|| Icon::Shell(p.target.clone()));
                let mut it = Item::new(&p.title, &p.subtitle, kind_from(&p.kind), icon, Action::Open(p.target.clone()))
                    .with_key(p.key.clone());
                it.path = p.path.clone();
                it.value = "Pinned".into();
                it
            })
            .collect()
    }
}
