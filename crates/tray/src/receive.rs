//! Automatic Taildrop receiving.

use std::sync::Arc;
use std::time::Duration;

use tsg_desktop::history;
use tsg_desktop::notify::Notification;
use tsg_desktop::open::file_url;
use tsg_desktop::taildrop;
use tsg_desktop::watcher::{BusEvent, Daemon};

use crate::{Ctx, TrayState};

/// Save all waiting files now and notify. Returns false on errors.
pub async fn receive_now(ctx: &Ctx) -> bool {
    let cfg = ctx.cfg.lock().await.clone();
    let dir = cfg.receive_dir();
    let (saved, errors) = match taildrop::receive_all(&ctx.client, &dir).await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!("listing waiting files: {e}");
            return false;
        }
    };
    let now = chrono::Utc::now();
    history::append(saved.iter().map(|(p, size)| history::Entry {
        time: now,
        incoming: true,
        name: p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        peer: String::new(),
        path: Some(p.clone()),
        size: *size,
        ok: true,
        error: None,
    }));
    if !saved.is_empty() && cfg.notify_files {
        let names: Vec<String> = saved
            .iter()
            .map(|(p, _)| p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
            .collect();
        let title = if names.len() == 1 {
            format!("Received {}", names[0])
        } else {
            format!("Received {} files", names.len())
        };
        let mut body = names.iter().take(5).cloned().collect::<Vec<_>>().join("\n");
        if names.len() > 5 {
            body.push_str(&format!("\n…and {} more", names.len() - 5));
        }
        body.push_str(&format!("\nSaved to {}", dir.display()));
        let mut n = Notification::new(title, body).icon("folder-download").category("transfer.complete");
        for (p, _) in saved.iter().take(10) {
            n = n.url(file_url(p));
        }
        if saved.len() == 1 {
            n = n.action(format!("open:{}", saved[0].0.display()), "Open");
            n = n.action(format!("show:{}", saved[0].0.display()), "Show in folder");
        } else {
            n = n.action("open-folder", "Open folder");
        }
        ctx.notify(n).await;
    }
    if !errors.is_empty() {
        ctx.notify(
            Notification::new("Could not save received files", errors.join("\n")).icon("dialog-error"),
        )
        .await;
        return false;
    }
    true
}

pub async fn run(ctx: Arc<Ctx>, handle: ksni::Handle<TrayState>) {
    let mut snaps = ctx.watcher.subscribe();
    let mut events = ctx.watcher.events();
    let mut last_waiting = 0usize;
    loop {
        let s = ctx.watcher.snapshot();
        if s.daemon != Daemon::Running || s.can_write != Some(true) {
            // Wait for tailscaled / operator access.
            let _ = tokio::time::timeout(Duration::from_secs(60), snaps.changed()).await;
            continue;
        }
        let auto = ctx.cfg.lock().await.auto_receive;
        if auto {
            if last_waiting != 0 {
                last_waiting = 0;
                handle.update(|t: &mut TrayState| t.waiting_files = 0).await;
            }
            // Long-poll: returns as soon as a file has fully arrived.
            match ctx.client.waiting_files(50).await {
                Ok(files) if files.is_empty() => {}
                Ok(_) => {
                    if !receive_now(&ctx).await {
                        tokio::time::sleep(Duration::from_secs(30)).await;
                    }
                }
                Err(e) if e.is_access_denied() => tokio::time::sleep(Duration::from_secs(30)).await,
                Err(_) => tokio::time::sleep(Duration::from_secs(5)).await,
            }
        } else {
            let n = ctx.client.waiting_files(0).await.map(|f| f.len()).unwrap_or(0);
            if n != last_waiting {
                if n > last_waiting && ctx.cfg.lock().await.notify_files {
                    ctx.notify(
                        Notification::new(
                            format!("{n} file(s) received"),
                            "Files are waiting in Tailscale. Save them to keep them.",
                        )
                        .icon("folder-download")
                        .action("receive", "Save")
                        .action("open-gui", "Review…"),
                    )
                    .await;
                }
                last_waiting = n;
                handle.update(move |t: &mut TrayState| t.waiting_files = n).await;
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(30)) => {}
                ev = events.recv() => { let _ = matches!(ev, Ok(BusEvent::FilesWaiting)); }
            }
        }
    }
}
