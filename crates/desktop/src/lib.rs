//! Desktop integration shared by `tailscale-gui` and `tailscale-gui-tray`.
//!
//! Everything here talks to standard freedesktop / KDE D-Bus services
//! (notifications, KDE job tracker, Klipper, XDG portals, FileManager1) so the
//! app feels native on Plasma without linking any toolkit into the tray.

pub mod autostart;
pub mod clipboard;
pub mod config;
pub mod format;
pub mod history;
pub mod ipc;
pub mod jobview;
pub mod notify;
pub mod open;
pub mod paths;
pub mod portal;
pub mod servicemenu;
pub mod system;
pub mod taildrop;
pub mod watcher;

pub use paths::APP_ID;
