use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::paths;

/// Per-user application settings (`~/.config/tailscale-gui/config.json`).
/// Tailscale's own preferences live in tailscaled and are never duplicated
/// here.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    /// Where received Taildrop files are saved. `None` = XDG Downloads.
    pub receive_dir: Option<PathBuf>,
    /// Save incoming Taildrop files automatically.
    pub auto_receive: bool,
    /// Keep a per-device "Send to" submenu in Dolphin's context menu.
    pub dolphin_device_menu: bool,
    /// Notify when the connection goes up/down or needs login.
    pub notify_connection: bool,
    /// Notify when files arrive.
    pub notify_files: bool,
    /// Notify when the exit node changes or goes offline.
    pub notify_exit_node: bool,
    /// Show offline devices in the tray's device menu.
    pub tray_show_offline: bool,
    /// Bring Tailscale down when the tray is quit.
    pub disconnect_on_quit: bool,
    /// Run the tray icon (when false, the GUI never starts it).
    pub tray_enabled: bool,
    /// Set once the first-run setup assistant was completed or dismissed.
    pub setup_done: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            receive_dir: None,
            auto_receive: true,
            dolphin_device_menu: true,
            notify_connection: true,
            notify_files: true,
            notify_exit_node: true,
            tray_show_offline: false,
            disconnect_on_quit: false,
            tray_enabled: true,
            setup_done: false,
        }
    }
}

impl Config {
    pub fn path() -> PathBuf {
        paths::config_dir().join("config.json")
    }

    /// Loads the config; a missing or corrupt file yields defaults.
    pub fn load() -> Self {
        match std::fs::read(Self::path()) {
            Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|e| {
                tracing::warn!("ignoring invalid config: {e}");
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    /// Atomically writes the config (temp file + rename).
    pub fn save(&self) -> std::io::Result<()> {
        let path = Self::path();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?)?;
        std::fs::rename(tmp, path)
    }

    pub fn receive_dir(&self) -> PathBuf {
        self.receive_dir
            .clone()
            .filter(|p| p.is_absolute())
            .unwrap_or_else(paths::default_receive_dir)
    }
}
