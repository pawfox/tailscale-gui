//! Dolphin (KIO) service menu: "Send with Taildrop" in the file context menu.
//!
//! The package installs a static menu with a single "Choose device…" entry
//! into `/usr/share/kio/servicemenus`. When enabled, the tray keeps a user
//! copy with the *same file name* in `~/.local/share/kio/servicemenus` that
//! also lists every device currently able to receive files; KIO prefers the
//! user copy, so the menu always reflects the live tailnet.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use crate::paths;

pub const FILE_NAME: &str = "tailscale-gui-taildrop.desktop";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub id: String,
    pub name: String,
    pub os: String,
}

pub fn user_path() -> PathBuf {
    paths::xdg_data_home().join("kio/servicemenus").join(FILE_NAME)
}

fn escape_value(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .flat_map(|c| match c {
            '\\' => vec!['\\', '\\'],
            ';' => vec!['\\', ';'],
            c => vec![c],
        })
        .collect()
}

fn quote_exec(p: &Path) -> String {
    let s = p.to_string_lossy();
    if s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+".contains(c)) {
        s.into_owned()
    } else {
        format!("\"{}\"", s.replace('\\', "\\\\\\\\").replace('"', "\\\"").replace('`', "\\`").replace('$', "\\$"))
    }
}

/// Render the service menu for the given devices.
pub fn render(devices: &[Device], gui_bin: &Path) -> String {
    let exe = quote_exec(gui_bin);
    let mut actions = vec!["choose".to_string()];
    actions.extend((0..devices.len()).map(|i| format!("device{i}")));
    let mut s = String::new();
    s.push_str("[Desktop Entry]\n");
    s.push_str("Type=Service\n");
    s.push_str("X-KDE-ServiceTypes=KonqPopupMenu/Plugin\n");
    s.push_str("MimeType=all/all;application/octet-stream;inode/directory;\n");
    s.push_str("X-KDE-Submenu=Send with Taildrop\n");
    s.push_str("X-KDE-Priority=TopLevel\n");
    s.push_str("X-KDE-Protocols=file\n");
    // Hides the menu if the app is uninstalled but this user file remains.
    s.push_str(&format!("TryExec={}\n", gui_bin.display()));
    s.push_str(&format!("Icon={}\n", paths::ICON_APP));
    s.push_str(&format!("Actions={};\n\n", actions.join(";")));

    s.push_str("[Desktop Action choose]\n");
    s.push_str("Name=Choose device…\n");
    s.push_str("Icon=document-send\n");
    s.push_str(&format!("Exec={exe} send %F\n"));
    for (i, d) in devices.iter().enumerate() {
        s.push_str(&format!("\n[Desktop Action device{i}]\n"));
        s.push_str(&format!("Name={}\n", escape_value(&d.name)));
        s.push_str(&format!("Icon={}\n", crate::format::os_icon(&d.os)));
        s.push_str(&format!("Exec={exe} send --to {} %F\n", d.id.replace(|c: char| !c.is_ascii_alphanumeric(), "")));
    }
    s
}

/// Write the per-device menu if its content changed. Returns whether a
/// write happened.
pub fn install(devices: &[Device]) -> std::io::Result<bool> {
    let path = user_path();
    let content = render(devices, &paths::sibling_binary(paths::GUI_BIN));
    if std::fs::read_to_string(&path).ok().as_deref() == Some(content.as_str()) {
        return Ok(false);
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("desktop.tmp");
    std::fs::write(&tmp, content)?;
    // KF6 only loads user service menus that are executable.
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    std::fs::rename(tmp, path)?;
    Ok(true)
}

pub fn remove() -> std::io::Result<()> {
    match std::fs::remove_file(user_path()) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_devices() {
        let devs = vec![Device { id: "nAbC123CNTRL".into(), name: "my;box".into(), os: "linux".into() }];
        let s = render(&devs, Path::new("/usr/bin/tailscale-gui"));
        assert!(s.contains("Actions=choose;device0;"));
        assert!(s.contains("Name=my\\;box"));
        assert!(s.contains("Exec=/usr/bin/tailscale-gui send --to nAbC123CNTRL %F"));
        let s = render(&[], Path::new("/home/a b/tailscale-gui"));
        assert!(s.contains("Exec=\"/home/a b/tailscale-gui\" send %F"));
    }
}
