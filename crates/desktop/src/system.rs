//! System-level setup helpers (privileged steps go through polkit/pkexec, so
//! Plasma shows its own authentication dialog).

use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use tokio::process::Command;

use crate::paths;

fn find_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin".into());
    std::env::split_paths(&path)
        .chain(["/usr/sbin", "/usr/bin", "/sbin", "/bin"].iter().map(PathBuf::from))
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

pub fn tailscale_cli() -> Option<PathBuf> {
    find_in_path("tailscale")
}

pub fn tailscaled_installed() -> bool {
    find_in_path("tailscaled").is_some()
}

async fn run(cmd: &mut Command, timeout: Duration) -> Result<String, String> {
    cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    let out = tokio::time::timeout(timeout, cmd.output())
        .await
        .map_err(|_| "Timed out".to_string())?
        .map_err(|e| e.to_string())?;
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    match out.status.code() {
        Some(0) => Ok(stdout),
        // pkexec: dialog dismissed / not authorized.
        Some(126) => Err("Authentication was cancelled.".into()),
        Some(127) if stderr.is_empty() => Err("Not authorized.".into()),
        _ => Err(if stderr.is_empty() { stdout.trim().to_string() } else { stderr }),
    }
}

/// Make the current user Tailscale's operator so the GUI can change settings
/// without root (`tailscale set --operator=$USER`).
pub async fn grant_operator() -> Result<(), String> {
    let cli = tailscale_cli().ok_or("The tailscale command is not installed.")?;
    let user = paths::username();
    if user.is_empty() {
        return Err("Could not determine your user name.".into());
    }
    run(
        Command::new("pkexec").arg(cli).arg("set").arg(format!("--operator={user}")),
        Duration::from_secs(300),
    )
    .await
    .map(drop)
}

/// Enable and start the tailscaled systemd service.
pub async fn start_daemon() -> Result<(), String> {
    run(
        Command::new("pkexec").args(["systemctl", "enable", "--now", "tailscaled.service"]),
        Duration::from_secs(300),
    )
    .await
    .map(drop)
}

/// `tailscale netcheck` (runs unprivileged).
pub async fn netcheck() -> Result<String, String> {
    let cli = tailscale_cli().ok_or("The tailscale command is not installed.")?;
    run(Command::new(cli).arg("netcheck"), Duration::from_secs(60)).await
}

/// `tailscale dns status` (runs unprivileged).
pub async fn dns_status() -> Result<String, String> {
    let cli = tailscale_cli().ok_or("The tailscale command is not installed.")?;
    run(Command::new(cli).args(["dns", "status"]), Duration::from_secs(20)).await
}
