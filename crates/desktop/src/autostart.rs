//! Start-at-login for the tray daemon.
//!
//! The package ships `/etc/xdg/autostart/<id>.Tray.desktop`, so the tray
//! starts for every user by default. Turning it off writes a user override
//! with `Hidden=true` (the XDG way to disable a system autostart entry).

use std::path::PathBuf;

use crate::paths;

pub const FILE_NAME: &str = "io.github.pawfox.TailscaleGui.Tray.desktop";

fn user_file() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| PathBuf::from("~/.config")).join("autostart").join(FILE_NAME)
}

fn system_file() -> Option<PathBuf> {
    let dirs = std::env::var("XDG_CONFIG_DIRS").unwrap_or_else(|_| "/etc/xdg".into());
    dirs.split(':')
        .filter(|d| !d.is_empty())
        .map(|d| PathBuf::from(d).join("autostart").join(FILE_NAME))
        .find(|p| p.exists())
}

pub fn is_enabled() -> bool {
    match std::fs::read_to_string(user_file()) {
        Ok(s) => !s.lines().any(|l| l.trim() == "Hidden=true"),
        Err(_) => system_file().is_some(),
    }
}

fn entry(hidden: bool) -> String {
    let exe = paths::sibling_binary(paths::TRAY_BIN);
    format!(
        "[Desktop Entry]\nType=Application\nName=Tailscale tray\nComment=Tailscale status icon and Taildrop receiver\n\
         Exec={}\nIcon={}\nTerminal=false\nNoDisplay=true\nX-KDE-autostart-phase=2\nX-GNOME-Autostart-enabled={}\nHidden={}\n",
        exe.display(),
        paths::ICON_APP,
        !hidden,
        hidden
    )
}

pub fn set_enabled(enabled: bool) -> std::io::Result<()> {
    let path = user_file();
    if enabled && system_file().is_some() && !paths::running_from_build_tree() {
        // The system entry already does the job; just drop any override.
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, entry(!enabled))
}
