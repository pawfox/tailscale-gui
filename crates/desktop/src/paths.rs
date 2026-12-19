use std::path::{Path, PathBuf};

/// Reverse-DNS application id (desktop file name, D-Bus name, icon name).
pub const APP_ID: &str = "io.github.pawfox.TailscaleGui";
/// D-Bus name owned by the main window process.
pub const GUI_BUS_NAME: &str = "io.github.pawfox.TailscaleGui";
pub const GUI_OBJECT_PATH: &str = "/io/github/pawfox/TailscaleGui";
/// D-Bus name owned by the tray daemon.
pub const TRAY_BUS_NAME: &str = "io.github.pawfox.TailscaleGui.Tray";
pub const TRAY_OBJECT_PATH: &str = "/io/github/pawfox/TailscaleGui/Tray";

pub const GUI_BIN: &str = "tailscale-gui";
pub const TRAY_BIN: &str = "tailscale-gui-tray";

/// Icon names installed into the hicolor theme.
pub const ICON_APP: &str = "io.github.pawfox.TailscaleGui";

fn home() -> PathBuf {
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("/tmp"))
}

/// `~/.config/tailscale-gui`
pub fn config_dir() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| home().join(".config")).join("tailscale-gui")
}

/// `~/.local/share/tailscale-gui`
pub fn data_dir() -> PathBuf {
    dirs::data_dir().unwrap_or_else(|| home().join(".local/share")).join("tailscale-gui")
}

/// `~/.local/share`
pub fn xdg_data_home() -> PathBuf {
    dirs::data_dir().unwrap_or_else(|| home().join(".local/share"))
}

/// Default folder for received Taildrop files: the XDG Downloads directory.
pub fn default_receive_dir() -> PathBuf {
    dirs::download_dir().unwrap_or_else(|| home().join("Downloads"))
}

/// Path of a sibling binary. When running from a cargo `target/` dir the
/// sibling next to the current executable is used, otherwise the installed
/// one in `$PATH`.
pub fn sibling_binary(name: &str) -> PathBuf {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let p = dir.join(name);
        if p.exists() {
            return p;
        }
    }
    for dir in ["/usr/bin", "/usr/local/bin"] {
        let p = Path::new(dir).join(name);
        if p.exists() {
            return p;
        }
    }
    PathBuf::from(name)
}

/// Whether the binary runs out of a cargo build tree (development mode).
pub fn running_from_build_tree() -> bool {
    std::env::current_exe()
        .ok()
        .map(|p| p.components().any(|c| c.as_os_str() == "target"))
        .unwrap_or(false)
}

/// Icons directory of the source tree, for development runs.
pub fn dev_icons_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let mut dir = exe.parent()?;
    while let Some(parent) = dir.parent() {
        let candidate = parent.join("data/icons");
        if candidate.join("hicolor").exists() {
            return Some(candidate);
        }
        dir = parent;
    }
    None
}

/// Current login name.
pub fn username() -> String {
    std::env::var("USER")
        .ok()
        .filter(|u| !u.is_empty())
        .or_else(|| std::env::var("LOGNAME").ok())
        .unwrap_or_else(|| {
            // Fall back to `id -un`.
            std::process::Command::new("id")
                .arg("-un")
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                .unwrap_or_default()
        })
}
