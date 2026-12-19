//! Opening URLs, files and folders.

use std::path::Path;
use std::process::{Command, Stdio};

#[zbus::proxy(
    interface = "org.freedesktop.FileManager1",
    default_service = "org.freedesktop.FileManager1",
    default_path = "/org/freedesktop/FileManager1"
)]
trait FileManager1 {
    fn show_items(&self, uris: &[&str], startup_id: &str) -> zbus::Result<()>;
    fn show_folders(&self, uris: &[&str], startup_id: &str) -> zbus::Result<()>;
}

/// Spawn a detached process, never blocking or leaving zombies around.
pub fn spawn_detached(program: &Path, args: &[&std::ffi::OsStr]) -> std::io::Result<()> {
    let mut cmd = Command::new(program);
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = cmd.spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Open a URL or file with the user's default application.
pub fn open(target: &str) -> bool {
    spawn_detached(Path::new("xdg-open"), &[std::ffi::OsStr::new(target)]).is_ok()
}

pub fn file_url(path: &Path) -> String {
    let mut s = String::from("file://");
    for b in path.to_string_lossy().bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => s.push(b as char),
            _ => s.push_str(&format!("%{b:02X}")),
        }
    }
    s
}

/// Reveal a file in the file manager (selecting it in Dolphin).
pub async fn show_in_folder(conn: Option<&zbus::Connection>, path: &Path) -> bool {
    let url = file_url(path);
    if let Some(conn) = conn
        && let Ok(fm) = FileManager1Proxy::new(conn).await
        && fm.show_items(&[&url], "").await.is_ok()
    {
        return true;
    }
    let dir = if path.is_dir() { path } else { path.parent().unwrap_or(path) };
    open(&dir.to_string_lossy())
}

pub fn open_folder(path: &Path) -> bool {
    let _ = std::fs::create_dir_all(path);
    open(&path.to_string_lossy())
}
