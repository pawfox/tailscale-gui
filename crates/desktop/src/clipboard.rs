//! Copy text to the clipboard without owning a window: through Klipper on
//! Plasma, else `wl-copy` / `xclip` / `xsel`.

use std::io::Write;
use std::process::{Command, Stdio};

#[zbus::proxy(
    interface = "org.kde.klipper.klipper",
    default_service = "org.kde.klipper",
    default_path = "/klipper"
)]
trait Klipper {
    #[zbus(name = "setClipboardContents")]
    fn set_clipboard_contents(&self, s: &str) -> zbus::Result<()>;
}

pub async fn copy(conn: Option<&zbus::Connection>, text: &str) -> bool {
    if let Some(conn) = conn
        && let Ok(k) = KlipperProxy::new(conn).await
        && k.set_clipboard_contents(text).await.is_ok()
    {
        return true;
    }
    let text = text.to_string();
    tokio::task::spawn_blocking(move || copy_with_tools(&text)).await.unwrap_or(false)
}

fn copy_with_tools(text: &str) -> bool {
    let wayland = std::env::var_os("WAYLAND_DISPLAY").is_some();
    let candidates: &[(&str, &[&str])] = if wayland {
        &[("wl-copy", &[]), ("xclip", &["-selection", "clipboard"]), ("xsel", &["--clipboard", "--input"])]
    } else {
        &[("xclip", &["-selection", "clipboard"]), ("xsel", &["--clipboard", "--input"]), ("wl-copy", &[])]
    };
    for (cmd, args) in candidates {
        let Ok(mut child) = Command::new(cmd)
            .args(*args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            continue;
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
        }
        // wl-copy/xclip fork to serve the selection; don't wait for them.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        return true;
    }
    false
}
