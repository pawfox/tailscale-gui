//! Taildrop sending: the "Send with Taildrop" window and the headless path
//! used by Dolphin's per-device actions (progress in Plasma's job tracker).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Model, ModelRc, TimerMode, VecModel};
use ts_localapi::{Client, FileTarget, Status};
use tsg_desktop::notify::{Notification, Notifier, Urgency};
use tsg_desktop::portal::{self, Pick};
use tsg_desktop::taildrop::{self, Progress, SendItem};
use tsg_desktop::{format, history, jobview};

use crate::rows::{self, s};
use crate::{SendWindow, TargetRow};

thread_local! {
    static SENDS: RefCell<HashMap<u64, Rc<SendCtrl>>> = RefCell::new(HashMap::new());
    static NEXT_ID: Cell<u64> = const { Cell::new(1) };
}

fn post_send(id: u64, f: impl FnOnce(&Rc<SendCtrl>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || {
        let c = SENDS.with(|m| m.borrow().get(&id).cloned());
        if let Some(c) = c {
            f(&c)
        }
    });
}

pub struct SendCtrl {
    id: u64,
    win: SendWindow,
    rt: tokio::runtime::Handle,
    client: Client,
    conn: Option<zbus::Connection>,
    files: RefCell<Vec<PathBuf>>,
    targets: RefCell<Vec<FileTarget>>,
    status: RefCell<Option<Status>>,
    model: Rc<VecModel<TargetRow>>,
    task: RefCell<Option<tokio::task::AbortHandle>>,
    progress: RefCell<Option<(Arc<Progress>, Instant, u64)>>,
    timer: slint::Timer,
    autostart: Cell<bool>,
    exit_when_done: bool,
}

impl SendCtrl {
    /// Open a send window. With `target` + `autostart`, sending begins as
    /// soon as the device list is loaded.
    pub fn open(
        rt: tokio::runtime::Handle,
        client: Client,
        conn: Option<zbus::Connection>,
        files: Vec<PathBuf>,
        target: Option<String>,
        autostart: bool,
    ) -> Option<Rc<SendCtrl>> {
        Self::open_inner(rt, client, conn, files, target, autostart, false)
    }

    pub fn open_standalone(
        rt: tokio::runtime::Handle,
        client: Client,
        conn: Option<zbus::Connection>,
        files: Vec<PathBuf>,
    ) -> Option<Rc<SendCtrl>> {
        let c = Self::open_inner(rt, client, conn, files, None, false, true)?;
        if let Some(dir) = std::env::var_os("TSG_SNAPSHOT") {
            let id = c.id;
            slint::Timer::single_shot(Duration::from_millis(2500), move || {
                if let Some(c) = SENDS.with(|m| m.borrow().get(&id).cloned()) {
                    if let Ok(buf) = c.win.window().take_snapshot() {
                        crate::save_ppm(&PathBuf::from(&dir).join("send.ppm"), &buf);
                    }
                    let _ = slint::quit_event_loop();
                }
            });
        }
        Some(c)
    }

    fn open_inner(
        rt: tokio::runtime::Handle,
        client: Client,
        conn: Option<zbus::Connection>,
        files: Vec<PathBuf>,
        target: Option<String>,
        autostart: bool,
        exit_when_done: bool,
    ) -> Option<Rc<SendCtrl>> {
        let win = SendWindow::new().ok()?;
        let id = NEXT_ID.with(|n| {
            let v = n.get();
            n.set(v + 1);
            v
        });
        let c = Rc::new(SendCtrl {
            id,
            win,
            rt,
            client,
            conn,
            files: RefCell::new(files),
            targets: RefCell::new(vec![]),
            status: RefCell::new(None),
            model: Rc::new(VecModel::default()),
            task: RefCell::new(None),
            progress: RefCell::new(None),
            timer: slint::Timer::default(),
            autostart: Cell::new(autostart),
            exit_when_done,
        });
        SENDS.with(|m| m.borrow_mut().insert(id, c.clone()));
        c.win.set_targets(ModelRc::from(c.model.clone()));
        if let Some(t) = target {
            c.win.set_selected_id(s(t));
        }
        c.wire();
        c.update_summary();
        c.load_targets();
        let _ = c.win.show();
        Some(c)
    }

    fn wire(&self) {
        let id = self.id;
        let with = move |f: fn(&Rc<SendCtrl>)| {
            move || {
                if let Some(c) = SENDS.with(|m| m.borrow().get(&id).cloned()) {
                    f(&c)
                }
            }
        };
        self.win.on_send(with(|c| c.start()));
        self.win.on_cancel(with(|c| c.cancel()));
        self.win.on_add_files(with(|c| c.add_files()));
        self.win.on_filter_changed(move |_| {
            if let Some(c) = SENDS.with(|m| m.borrow().get(&id).cloned()) {
                c.refresh_targets();
            }
        });
        self.win.window().on_close_requested(move || {
            if let Some(c) = SENDS.with(|m| m.borrow().get(&id).cloned()) {
                c.close();
            }
            slint::CloseRequestResponse::HideWindow
        });
    }

    fn update_summary(&self) {
        let files = self.files.borrow();
        let n = files.len();
        let names: Vec<String> = files
            .iter()
            .map(|p| {
                let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                if p.is_dir() { format!("{name}/") } else { name }
            })
            .collect();
        let size: u64 = files.iter().filter_map(|p| std::fs::metadata(p).ok()).filter(|m| m.is_file()).map(|m| m.len()).sum();
        let summary = match n {
            0 => "Choose files to send".to_string(),
            1 => format!("Send “{}”", names[0]),
            n => format!("Send {n} items"),
        };
        let mut list = names.iter().take(6).cloned().collect::<Vec<_>>().join(", ");
        if n > 6 {
            list.push_str(&format!(" and {} more", n - 6));
        }
        if size > 0 {
            list = format!("{list}  ({})", format::bytes(size as i64));
        }
        self.win.set_summary(s(summary));
        self.win.set_file_list(s(list));
        self.win.set_file_count(n as i32);
    }

    fn load_targets(&self) {
        let client = self.client.clone();
        let id = self.id;
        self.rt.spawn(async move {
            let targets = client.file_targets().await;
            let status = client.status().await.ok();
            post_send(id, move |c| match targets {
                Ok(t) => {
                    *c.targets.borrow_mut() = t;
                    *c.status.borrow_mut() = status;
                    c.refresh_targets();
                    if c.autostart.get() && !c.win.get_selected_id().is_empty() {
                        c.autostart.set(false);
                        c.start();
                    }
                }
                Err(e) => {
                    c.win.set_failed(true);
                    c.win.set_status(s(format!("Could not list devices: {}", e.user_message())));
                }
            });
        });
    }

    fn refresh_targets(&self) {
        let rows = rows::target_rows(self.status.borrow().as_ref(), &self.targets.borrow(), &self.win.get_filter());
        self.model.set_vec(rows);
    }

    fn target_name(&self, id: &str) -> String {
        self.model
            .iter()
            .find(|r| r.id == id)
            .map(|r| r.name.to_string())
            .or_else(|| self.targets.borrow().iter().find(|t| t.node.stable_id == id).map(|t| t.node.display_name()))
            .unwrap_or_else(|| id.to_string())
    }

    fn add_files(&self) {
        let Some(conn) = self.conn.clone() else { return };
        let id = self.id;
        self.rt.spawn(async move {
            if let Ok(paths) = portal::choose(&conn, "Send with Taildrop", Pick::Files, true).await {
                post_send(id, move |c| {
                    let mut f = c.files.borrow_mut();
                    for p in paths {
                        if !f.contains(&p) {
                            f.push(p);
                        }
                    }
                    drop(f);
                    c.update_summary();
                });
            }
        });
    }

    fn start(&self) {
        let target = self.win.get_selected_id().to_string();
        if target.is_empty() || self.files.borrow().is_empty() {
            return;
        }
        let peer = self.target_name(&target);
        let files = self.files.borrow().clone();
        let client = self.client.clone();
        let id = self.id;
        let progress = Arc::new(Progress::default());
        *self.progress.borrow_mut() = Some((progress.clone(), Instant::now(), 0));
        self.win.set_sending(true);
        self.win.set_failed(false);
        self.win.set_finished(false);
        self.win.set_progress(0.0);
        self.win.set_status(s(format!("Preparing to send to {peer}…")));
        self.timer.start(TimerMode::Repeated, Duration::from_millis(200), move || {
            if let Some(c) = SENDS.with(|m| m.borrow().get(&id).cloned()) {
                c.tick();
            }
        });
        let peer2 = peer.clone();
        let handle = self.rt.spawn(async move {
            let items = tokio::task::spawn_blocking(move || taildrop::plan(&files)).await.unwrap_or_else(|e| Err(e.to_string()));
            let result = match &items {
                Ok(items) => taildrop::send(&client, &target, items, progress.clone()).await,
                Err(e) => Err(e.clone()),
            };
            record_history(items.as_deref().unwrap_or(&[]), &peer2, &result);
            post_send(id, move |c| c.finished(result, &peer2));
        });
        *self.task.borrow_mut() = Some(handle.abort_handle());
    }

    fn tick(&self) {
        let mut guard = self.progress.borrow_mut();
        let Some((p, last_t, last_b)) = guard.as_mut() else { return };
        let sent = p.sent_bytes.load(Ordering::Relaxed);
        let total = p.total_bytes.load(Ordering::Relaxed);
        let elapsed = last_t.elapsed().as_secs_f64().max(0.001);
        let speed = ((sent.saturating_sub(*last_b)) as f64 / elapsed) as i64;
        if elapsed > 1.0 {
            *last_t = Instant::now();
            *last_b = sent;
        }
        self.win.set_progress(p.fraction());
        if total > 0 {
            self.win.set_status(s(progress_text(p, speed)));
        }
    }

    fn finished(&self, result: Result<(), String>, peer: &str) {
        self.timer.stop();
        *self.task.borrow_mut() = None;
        self.win.set_sending(false);
        match result {
            Ok(()) => {
                self.win.set_finished(true);
                self.win.set_progress(1.0);
                self.win.set_status(s(format!("Sent to {peer} ✓")));
                let id = self.id;
                slint::Timer::single_shot(Duration::from_millis(1800), move || {
                    if let Some(c) = SENDS.with(|m| m.borrow().get(&id).cloned()) {
                        c.close();
                    }
                });
            }
            Err(e) => {
                self.win.set_failed(true);
                self.win.set_status(s(format!("Sending failed: {e}")));
            }
        }
    }

    fn cancel(&self) {
        if let Some(t) = self.task.borrow_mut().take() {
            t.abort();
            self.timer.stop();
            self.win.set_sending(false);
            self.win.set_failed(true);
            self.win.set_status(s("Cancelled."));
            return;
        }
        self.close();
    }

    fn close(&self) {
        if let Some(t) = self.task.borrow_mut().take() {
            t.abort();
        }
        self.timer.stop();
        let _ = self.win.hide();
        let id = self.id;
        // Drop on the next turn so we don't free ourselves mid-callback.
        let _ = slint::invoke_from_event_loop(move || {
            SENDS.with(|m| m.borrow_mut().remove(&id));
        });
        if self.exit_when_done {
            let _ = slint::quit_event_loop();
        }
    }
}

/// "Sending photo.jpg (1 of 3) — 2.1 MB of 9.8 MB · 4.2 MB/s"
pub(crate) fn progress_text(p: &Progress, speed: i64) -> String {
    let sent = p.sent_bytes.load(Ordering::Relaxed);
    let total = p.total_bytes.load(Ordering::Relaxed);
    let files_total = p.total_files.load(Ordering::Relaxed);
    let file_no = (p.done_files.load(Ordering::Relaxed) + 1).min(files_total.max(1));
    let which = if files_total > 1 { format!(" ({file_no} of {files_total})") } else { String::new() };
    format!(
        "Sending {}{which} — {} of {}{}",
        p.current(),
        format::bytes(sent as i64),
        format::bytes(total as i64),
        if speed > 0 { format!(" · {}/s", format::bytes(speed)) } else { String::new() }
    )
}

pub(crate) fn record_history(items: &[SendItem], peer: &str, result: &Result<(), String>) {
    let now = chrono::Utc::now();
    history::append(items.iter().map(|i| history::Entry {
        time: now,
        incoming: false,
        name: i.name.clone(),
        peer: peer.to_string(),
        path: Some(i.path.clone()),
        size: i.size,
        ok: result.is_ok(),
        error: result.as_ref().err().cloned(),
    }));
}

/// Find a Taildrop target by stable ID, name, MagicDNS name or IP.
fn resolve_target<'a>(spec: &str, targets: &'a [FileTarget], st: Option<&Status>) -> Option<&'a FileTarget> {
    if let Some(t) = targets.iter().find(|t| t.node.stable_id == spec) {
        return Some(t);
    }
    let want = spec.trim_end_matches('.').to_lowercase();
    targets.iter().find(|t| {
        let peer = st.and_then(|st| st.peer_by_id(&t.node.stable_id));
        let names = [
            t.node.display_name().to_lowercase(),
            t.node.name.trim_end_matches('.').to_lowercase(),
            peer.map(|p| p.display_name().to_lowercase()).unwrap_or_default(),
        ];
        names.iter().any(|n| !n.is_empty() && *n == want)
            || t.node.addresses.iter().any(|a| a.split('/').next() == Some(spec))
    })
}

/// `tailscale-gui send --to DEVICE [FILES…]`: no window; progress shows up
/// in Plasma's notification area like a Dolphin copy job.
pub async fn headless(client: Client, spec: String, mut files: Vec<PathBuf>) -> anyhow::Result<()> {
    let conn = zbus::Connection::session().await.ok();
    let notifier = match &conn {
        Some(c) => Notifier::new(c).await.ok(),
        None => None,
    };
    // Stop trying after the notification service fails to answer once.
    let notify_dead = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let notify = |n: Notification| {
        let notifier = notifier.clone();
        let dead = notify_dead.clone();
        async move {
            if let Some(nf) = notifier
                && !dead.load(Ordering::Relaxed)
                && nf.send(&n).await.is_err()
            {
                dead.store(true, Ordering::Relaxed);
            }
        }
    };

    if files.is_empty() {
        let Some(c) = &conn else { anyhow::bail!("no files given") };
        files = portal::choose(c, "Send with Taildrop", Pick::Files, true).await?;
        if files.is_empty() {
            return Ok(());
        }
    }

    let targets = match client.file_targets().await {
        Ok(t) => t,
        Err(e) => {
            notify(Notification::new("Taildrop failed", e.user_message()).icon("dialog-error")).await;
            anyhow::bail!(e);
        }
    };
    let status = client.status().await.ok();
    let Some(target) = resolve_target(&spec, &targets, status.as_ref()) else {
        let msg = format!("“{spec}” can't receive files right now (offline, or Taildrop isn't available for it).");
        notify(Notification::new("Taildrop failed", msg.clone()).icon("dialog-error")).await;
        anyhow::bail!(msg);
    };
    let peer = status
        .as_ref()
        .and_then(|st| st.peer_by_id(&target.node.stable_id))
        .map(|p| p.display_name().to_string())
        .unwrap_or_else(|| target.node.display_name());

    let items = {
        let files = files.clone();
        tokio::task::spawn_blocking(move || taildrop::plan(&files)).await?
    };
    let items = match items {
        Ok(i) => i,
        Err(e) => {
            notify(Notification::new("Taildrop failed", e.clone()).icon("dialog-error")).await;
            anyhow::bail!(e);
        }
    };
    let total: u64 = items.iter().map(|i| i.size).sum();
    let source = if items.len() == 1 { items[0].name.clone() } else { format!("{} items", items.len()) };

    let job = match &conn {
        Some(c) => jobview::Job::start(c, &format!("Sending to {peer}"), &source, &peer).await,
        None => None,
    };
    if let Some(j) = &job {
        j.set_totals(total, items.len() as u64).await;
    } else {
        notify(Notification::new(format!("Sending to {peer}…"), source.clone()).icon("document-send").transient()).await;
    }

    let progress = Arc::new(Progress::default());
    let result = {
        let send = taildrop::send(&client, &target.node.stable_id, &items, progress.clone());
        tokio::pin!(send);
        let cancel = async {
            match &job {
                Some(j) => j.cancelled().await,
                None => std::future::pending().await,
            }
        };
        tokio::pin!(cancel);
        let mut tick = tokio::time::interval(Duration::from_millis(500));
        let mut last = (Instant::now(), 0u64);
        loop {
            tokio::select! {
                r = &mut send => break r,
                _ = &mut cancel => break Err("Cancelled".to_string()),
                _ = tick.tick() => {
                    if let Some(j) = &job {
                        let sent = progress.sent_bytes.load(Ordering::Relaxed);
                        let dt = last.0.elapsed().as_secs_f64().max(0.001);
                        let speed = (sent.saturating_sub(last.1) as f64 / dt) as u64;
                        last = (Instant::now(), sent);
                        j.progress(sent, progress.done_files.load(Ordering::Relaxed), total, speed).await;
                    }
                }
            }
        }
    };
    record_history(&items, &peer, &result);
    if let Some(j) = job {
        j.finish(result.as_ref().err().map(String::as_str)).await;
    }
    match &result {
        Ok(()) => {
            notify(
                Notification::new(format!("Sent to {peer}"), format!("{source} ({})", format::bytes(total as i64)))
                    .icon("document-send")
                    .category("transfer.complete")
                    .transient(),
            )
            .await
        }
        Err(e) if e == "Cancelled" => {}
        Err(e) => {
            notify(
                Notification::new(format!("Could not send to {peer}"), e.clone())
                    .icon("dialog-error")
                    .urgency(Urgency::Normal),
            )
            .await
        }
    }
    result.map_err(|e| anyhow::anyhow!(e))
}

/// Resolve which files to send for the windowed `send` mode (portal picker
/// when none were given).
pub async fn pick_if_empty(conn: Option<&zbus::Connection>, files: Vec<PathBuf>) -> Vec<PathBuf> {
    if !files.is_empty() {
        return files;
    }
    match conn {
        Some(c) => portal::choose(c, "Send with Taildrop", Pick::Files, true).await.unwrap_or_default(),
        None => vec![],
    }
}

