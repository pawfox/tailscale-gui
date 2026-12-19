//! A small persistent log of Taildrop transfers, shown in the GUI.

use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::paths;

const MAX_ENTRIES: usize = 200;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entry {
    pub time: DateTime<Utc>,
    pub incoming: bool,
    pub name: String,
    /// Peer name for outgoing transfers (unknown for incoming ones).
    #[serde(default)]
    pub peer: String,
    #[serde(default)]
    pub path: Option<PathBuf>,
    #[serde(default)]
    pub size: u64,
    pub ok: bool,
    #[serde(default)]
    pub error: Option<String>,
}

fn path() -> PathBuf {
    paths::data_dir().join("history.json")
}

pub fn load() -> Vec<Entry> {
    std::fs::read(path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn append(entries: impl IntoIterator<Item = Entry>) {
    let mut all = load();
    let mut new: Vec<Entry> = entries.into_iter().collect();
    if new.is_empty() {
        return;
    }
    new.reverse();
    new.append(&mut all);
    new.truncate(MAX_ENTRIES);
    let p = path();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = p.with_extension("json.tmp");
    if let Ok(b) = serde_json::to_vec(&new)
        && std::fs::write(&tmp, b).is_ok()
    {
        let _ = std::fs::rename(tmp, p);
    }
}

pub fn clear() {
    let _ = std::fs::remove_file(path());
}
