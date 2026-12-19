//! Tiny D-Bus interfaces between the GUI and the tray, plus helpers to start
//! or focus the other process.

use std::ffi::OsStr;

use crate::{config::Config, open::spawn_detached, paths};

#[zbus::proxy(
    interface = "io.github.pawfox.TailscaleGui",
    default_service = "io.github.pawfox.TailscaleGui",
    default_path = "/io/github/pawfox/TailscaleGui"
)]
pub trait Gui {
    /// Raise the window and switch to `page` ("" keeps the current page).
    fn activate(&self, page: &str) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "io.github.pawfox.TailscaleGui.Tray",
    default_service = "io.github.pawfox.TailscaleGui.Tray",
    default_path = "/io/github/pawfox/TailscaleGui/Tray"
)]
pub trait Tray {
    /// Re-read config.json (called by the GUI after changing settings).
    fn reload(&self) -> zbus::Result<()>;
    /// Quit the tray daemon.
    fn quit(&self) -> zbus::Result<()>;
}

pub async fn has_owner(conn: &zbus::Connection, name: &str) -> bool {
    let Ok(dbus) = zbus::fdo::DBusProxy::new(conn).await else { return false };
    let Ok(name) = zbus::names::BusName::try_from(name) else { return false };
    dbus.name_has_owner(name).await.unwrap_or(false)
}

/// Start the tray daemon if it is enabled and not already running.
pub async fn ensure_tray(conn: &zbus::Connection) {
    if !Config::load().tray_enabled || has_owner(conn, paths::TRAY_BUS_NAME).await {
        return;
    }
    let bin = paths::sibling_binary(paths::TRAY_BIN);
    if let Err(e) = spawn_detached(&bin, &[]) {
        tracing::warn!("could not start tray ({}): {e}", bin.display());
    }
}

/// Ask the tray to reload its config (no-op if it isn't running).
pub async fn reload_tray(conn: &zbus::Connection) {
    if let Ok(p) = TrayProxy::new(conn).await {
        let _ = p.reload().await;
    }
}

/// Focus the running GUI on `page`, or launch it.
pub async fn open_gui(conn: Option<&zbus::Connection>, page: &str, activation_token: Option<String>) {
    if let Some(conn) = conn
        && has_owner(conn, paths::GUI_BUS_NAME).await
        && let Ok(p) = GuiProxy::new(conn).await
        && p.activate(page).await.is_ok()
    {
        return;
    }
    let bin = paths::sibling_binary(paths::GUI_BIN);
    let mut cmd = std::process::Command::new(&bin);
    if !page.is_empty() {
        cmd.args(["--page", page]);
    }
    if let Some(tok) = activation_token {
        cmd.env("XDG_ACTIVATION_TOKEN", tok);
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    match cmd.spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => tracing::warn!("could not launch {}: {e}", bin.display()),
    }
}

/// Launch `tailscale-gui send [...]`.
pub fn launch_send(target: Option<&str>, files: &[std::path::PathBuf]) {
    let bin = paths::sibling_binary(paths::GUI_BIN);
    let mut args: Vec<&OsStr> = vec![OsStr::new("send")];
    if let Some(t) = target {
        args.push(OsStr::new("--to"));
        args.push(OsStr::new(t));
    }
    for f in files {
        args.push(f.as_os_str());
    }
    if let Err(e) = spawn_detached(&bin, &args) {
        tracing::warn!("could not launch send: {e}");
    }
}
