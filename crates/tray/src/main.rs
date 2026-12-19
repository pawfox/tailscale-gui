//! `tailscale-gui-tray`: a small, toolkit-free tray daemon.
//!
//! It owns the status icon (KDE StatusNotifierItem), desktop notifications,
//! automatic Taildrop receiving and the per-device Dolphin menu. It links no
//! GUI toolkit, so it idles at a few MB of RAM and ~0% CPU; the full window
//! (`tailscale-gui`) is a separate process launched on demand.

mod menu;
mod receive;

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use ksni::TrayMethods;
use tokio::sync::{Mutex, mpsc};
use ts_localapi::{BackendState, Client, PrefsEdit};
use tsg_desktop::config::Config;
use tsg_desktop::notify::{Notification, Notifier, Urgency};
use tsg_desktop::watcher::{BusEvent, Daemon, Snapshot, Watcher};
use tsg_desktop::{clipboard, ipc, open, paths, servicemenu, system};

/// Commands from menu callbacks (which must not block) to the async side.
#[derive(Debug, Clone)]
pub enum Cmd {
    SetRunning(bool),
    ExitNode(Option<String>),
    AutoExitNode,
    AllowLan(bool),
    SwitchProfile(String),
    AddAccount,
    Login,
    Logout,
    Pref(&'static str, bool),
    OpenGui(&'static str),
    SendFiles(Option<String>),
    Copy(String),
    OpenUrl(String),
    OpenReceiveDir,
    ReceiveNow,
    GrantOperator,
    StartDaemon,
    Quit,
}

pub struct TrayState {
    pub snap: Arc<Snapshot>,
    pub cfg: Config,
    pub tx: mpsc::UnboundedSender<Cmd>,
    pub icons_dir: String,
    pub waiting_files: usize,
}

fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_env("TSG_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));
    tracing_subscriber::fmt().with_env_filter(filter).with_target(false).init();
}

/// D-Bus interface exposed by the tray.
struct TrayIface {
    reload: mpsc::UnboundedSender<Cmd>,
    reload_flag: Arc<tokio::sync::Notify>,
}

#[zbus::interface(name = "io.github.pawfox.TailscaleGui.Tray")]
impl TrayIface {
    async fn reload(&self) {
        self.reload_flag.notify_one();
    }

    async fn quit(&self) {
        let _ = self.reload.send(Cmd::Quit);
    }
}

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> anyhow::Result<()> {
    init_logging();
    if std::env::args().any(|a| a == "--version" || a == "-V") {
        println!("tailscale-gui-tray {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }

    let conn = zbus::Connection::session().await.context("connecting to the session bus")?;
    // Single instance: a second tray just exits.
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel::<Cmd>();
    let reload_flag = Arc::new(tokio::sync::Notify::new());
    conn.object_server()
        .at(paths::TRAY_OBJECT_PATH, TrayIface { reload: cmd_tx.clone(), reload_flag: reload_flag.clone() })
        .await?;
    match conn
        .request_name_with_flags(paths::TRAY_BUS_NAME, zbus::fdo::RequestNameFlags::DoNotQueue.into())
        .await
    {
        Ok(zbus::fdo::RequestNameReply::PrimaryOwner) | Ok(zbus::fdo::RequestNameReply::AlreadyOwner) => {}
        _ => {
            eprintln!("tailscale-gui-tray is already running");
            return Ok(());
        }
    }

    let client = Client::new();
    let watcher = Watcher::spawn(client.clone(), Duration::from_secs(30));
    let notifier = Notifier::new(&conn).await.ok();
    let cfg = Config::load();

    let icons_dir = if paths::running_from_build_tree() {
        paths::dev_icons_dir().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
    } else {
        String::new()
    };
    let tray = TrayState {
        snap: watcher.snapshot(),
        cfg: cfg.clone(),
        tx: cmd_tx.clone(),
        icons_dir,
        waiting_files: 0,
    };
    let handle = tray
        .assume_sni_available(true)
        .spawn()
        .await
        .context("registering the tray icon")?;

    // First run after installation: show the window once so setup (login,
    // operator access) is discoverable. The window marks setup as done.
    if !cfg.setup_done {
        let conn = conn.clone();
        tokio::spawn(async move { ipc::open_gui(Some(&conn), "", None).await });
    }

    let ctx = Arc::new(Ctx {
        conn: conn.clone(),
        client: client.clone(),
        watcher: watcher.clone(),
        notifier: notifier.clone(),
        login_requested: Mutex::new(None),
        cfg: Mutex::new(cfg),
    });

    // Snapshot -> tray + notifications + Dolphin menu.
    {
        let ctx = ctx.clone();
        let handle = handle.clone();
        let mut rx = watcher.subscribe();
        tokio::spawn(async move {
            let mut prev = Prev::default();
            loop {
                let snap = rx.borrow_and_update().clone();
                handle.update(|t: &mut TrayState| t.snap = snap.clone()).await;
                ctx.on_snapshot(&snap, &mut prev).await;
                if rx.changed().await.is_err() {
                    break;
                }
            }
        });
    }

    // IPN bus events (login URLs, files).
    {
        let ctx = ctx.clone();
        let mut ev = watcher.events();
        tokio::spawn(async move {
            loop {
                match ev.recv().await {
                    Ok(BusEvent::BrowseToUrl(url)) => ctx.on_browse_url(url).await,
                    Ok(BusEvent::LoginFinished) => {
                        *ctx.login_requested.lock().await = None;
                    }
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
        });
    }

    // Notification actions.
    if let Some(n) = notifier.clone() {
        let tx = cmd_tx.clone();
        tokio::spawn(async move {
            use futures_util::StreamExt;
            if let Ok(stream) = n.actions().await {
                let mut stream = Box::pin(stream);
                while let Some((_id, key)) = stream.next().await {
                    let cmd = match key.as_str() {
                        "login" => Some(Cmd::Login),
                        "open-folder" => Some(Cmd::OpenReceiveDir),
                        "receive" => Some(Cmd::ReceiveNow),
                        "grant" => Some(Cmd::GrantOperator),
                        "start-daemon" => Some(Cmd::StartDaemon),
                        "open-gui" | "default" => Some(Cmd::OpenGui("")),
                        k if k.starts_with("open:") => Some(Cmd::OpenUrl(k[5..].to_string())),
                        k if k.starts_with("show:") => {
                            let p = std::path::PathBuf::from(&k[5..]);
                            let _ = open::show_in_folder(None, &p).await;
                            None
                        }
                        _ => None,
                    };
                    if let Some(c) = cmd {
                        let _ = tx.send(c);
                    }
                }
            }
        });
    }

    // Taildrop auto-receive loop.
    {
        let ctx = ctx.clone();
        let handle = handle.clone();
        tokio::spawn(async move { receive::run(ctx, handle).await });
    }

    // Config reloads requested by the GUI.
    {
        let ctx = ctx.clone();
        let handle = handle.clone();
        tokio::spawn(async move {
            loop {
                reload_flag.notified().await;
                let cfg = Config::load();
                *ctx.cfg.lock().await = cfg.clone();
                handle.update(|t: &mut TrayState| t.cfg = cfg.clone()).await;
                ctx.sync_service_menu(&ctx.watcher.snapshot(), true).await;
            }
        });
    }

    // Quit on SIGTERM/SIGINT too.
    {
        let tx = cmd_tx.clone();
        tokio::spawn(async move {
            let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).unwrap();
            tokio::select! {
                _ = term.recv() => {}
                _ = tokio::signal::ctrl_c() => {}
            }
            let _ = tx.send(Cmd::Quit);
        });
    }

    while let Some(cmd) = cmd_rx.recv().await {
        if matches!(cmd, Cmd::Quit) {
            if ctx.cfg.lock().await.disconnect_on_quit {
                let _ = client.set_running(false).await;
            }
            break;
        }
        let ctx = ctx.clone();
        tokio::spawn(async move { ctx.handle(cmd).await });
    }
    handle.shutdown().await;
    Ok(())
}

#[derive(Default)]
struct Prev {
    state: Option<BackendState>,
    exit: Option<Option<String>>,
    exit_online: Option<bool>,
    daemon: Option<Daemon>,
    can_write: Option<bool>,
    login_notified: bool,
    update_notified: Option<String>,
}

pub struct Ctx {
    pub conn: zbus::Connection,
    pub client: Client,
    pub watcher: Watcher,
    pub notifier: Option<Notifier>,
    /// When this process asked for interactive login (so we open the URL).
    login_requested: Mutex<Option<Instant>>,
    pub cfg: Mutex<Config>,
}

impl Ctx {
    pub async fn notify(&self, n: Notification) -> Option<u32> {
        let notifier = self.notifier.as_ref()?;
        notifier.send(&n).await.ok()
    }

    async fn error(&self, what: &str, e: impl std::fmt::Display) {
        tracing::warn!("{what}: {e}");
        self.notify(Notification::new(what, e.to_string()).icon("dialog-error").urgency(Urgency::Normal))
            .await;
    }

    async fn on_browse_url(&self, url: String) {
        let mut req = self.login_requested.lock().await;
        if req.is_some_and(|t| t.elapsed() < Duration::from_secs(120)) {
            *req = None;
            if !open::open(&url) {
                self.notify(
                    Notification::new("Log in to Tailscale", format!("Open this link to log in:\n{url}"))
                        .action(format!("open:{url}"), "Open link"),
                )
                .await;
            }
        }
    }

    async fn begin_login(&self) {
        *self.login_requested.lock().await = Some(Instant::now());
    }

    async fn on_snapshot(&self, s: &Snapshot, prev: &mut Prev) {
        let cfg = self.cfg.lock().await.clone();

        // Daemon availability.
        if prev.daemon.as_ref() != Some(&s.daemon) {
            if prev.daemon.is_some() && s.daemon == Daemon::NotRunning && cfg.notify_connection {
                self.notify(
                    Notification::new("Tailscale service stopped", "tailscaled is not running.")
                        .icon("network-vpn-disconnected")
                        .action("start-daemon", "Start service"),
                )
                .await;
            }
            prev.daemon = Some(s.daemon.clone());
        }

        // Connection state transitions (never on startup).
        if s.daemon == Daemon::Running && s.state != BackendState::NoState {
            if let Some(old) = prev.state
                && old != s.state
                && cfg.notify_connection
            {
                match s.state {
                    BackendState::Running => {
                        let mut body = format!("Connected to {} as {}", s.tailnet(), s.self_name());
                        if let Some(x) = s.exit_node_name() {
                            body.push_str(&format!("\nExit node: {x}"));
                        }
                        self.notify(
                            Notification::new("Tailscale connected", body)
                                .icon("network-vpn")
                                .category("network.connected")
                                .transient(),
                        )
                        .await;
                    }
                    BackendState::Stopped if old.is_up() => {
                        self.notify(
                            Notification::new("Tailscale disconnected", "Your device left the tailnet.")
                                .icon("network-vpn-disconnected")
                                .category("network.disconnected")
                                .transient(),
                        )
                        .await;
                    }
                    _ => {}
                }
            }
            if s.state == BackendState::NeedsLogin && !prev.login_notified && prev.state.is_some() {
                prev.login_notified = true;
                if cfg.notify_connection {
                    self.notify(
                        Notification::new("Tailscale needs you to log in", "Your device is logged out or its key expired.")
                            .icon("dialog-password")
                            .urgency(Urgency::Critical)
                            .action("login", "Log in"),
                    )
                    .await;
                }
            }
            if s.state != BackendState::NeedsLogin {
                prev.login_notified = false;
            }
            prev.state = Some(s.state);
        }

        // Exit node changes / exit node going offline.
        if s.state == BackendState::Running {
            let exit = s.exit_node_name();
            let exit_online = s.status.as_ref().and_then(|st| st.exit_node_status.as_ref()).map(|e| e.online);
            if cfg.notify_exit_node {
                if let Some(old) = &prev.exit
                    && *old != exit
                {
                    let (title, body) = match &exit {
                        Some(x) => ("Exit node enabled", format!("Internet traffic now goes through {x}.")),
                        None => ("Exit node disabled", "Internet traffic goes directly to the internet.".to_string()),
                    };
                    self.notify(Notification::new(title, body).icon("network-vpn").transient()).await;
                }
                if prev.exit_online == Some(true) && exit_online == Some(false) && exit.is_some() {
                    self.notify(
                        Notification::new(
                            "Exit node offline",
                            format!("{} is offline; internet traffic is blocked until it returns or you pick another exit node.", exit.clone().unwrap_or_default()),
                        )
                        .icon("network-vpn-disconnected")
                        .urgency(Urgency::Critical)
                        .action("open-gui", "Choose exit node"),
                    )
                    .await;
                }
            }
            prev.exit = Some(exit);
            prev.exit_online = exit_online;
        }

        // Update available (once per version).
        if let Some(cv) = &s.client_version
            && !cv.running_latest
            && cv.notify
            && !cv.latest_version.is_empty()
            && prev.update_notified.as_deref() != Some(cv.latest_version.as_str())
        {
            prev.update_notified = Some(cv.latest_version.clone());
            let mut n = Notification::new(
                "Tailscale update available",
                format!("Version {} is available. Update it with your package manager (Discover).", cv.latest_version),
            )
            .icon("system-software-update");
            if cv.urgent_security_update {
                n = n.urgency(Urgency::Critical);
            }
            self.notify(n).await;
        }

        prev.can_write = s.can_write;
        self.sync_service_menu(s, false).await;
    }

    /// Keep the Dolphin "Send with Taildrop" device list in sync.
    pub async fn sync_service_menu(&self, s: &Snapshot, force: bool) {
        let enabled = self.cfg.lock().await.dolphin_device_menu;
        if !enabled {
            if force {
                let _ = servicemenu::remove();
            }
            return;
        }
        let Some(st) = &s.status else { return };
        let mut devices: Vec<servicemenu::Device> = if s.state == BackendState::Running {
            st.sorted_peers()
                .into_iter()
                .filter(|p| p.can_receive_files())
                .map(|p| servicemenu::Device { id: p.id.clone(), name: p.display_name().to_string(), os: p.os.clone() })
                .collect()
        } else {
            vec![]
        };
        devices.truncate(40);
        if let Err(e) = servicemenu::install(&devices) {
            tracing::warn!("updating Dolphin service menu: {e}");
        }
    }

    async fn handle(self: Arc<Self>, cmd: Cmd) {
        let c = &self.client;
        let res: Result<(), String> = match cmd {
            Cmd::SetRunning(on) => {
                let st = self.watcher.snapshot().state;
                if on && matches!(st, BackendState::NeedsLogin) {
                    self.begin_login().await;
                    c.login_current(None, None).await.map_err(|e| e.user_message())
                } else {
                    c.set_running(on).await.map(drop).map_err(|e| e.user_message())
                }
            }
            Cmd::ExitNode(Some(id)) => c.edit_prefs(&PrefsEdit::new().exit_node(&id)).await.map(drop).map_err(|e| e.user_message()),
            Cmd::ExitNode(None) => c.edit_prefs(&PrefsEdit::new().clear_exit_node()).await.map(drop).map_err(|e| e.user_message()),
            Cmd::AutoExitNode => c.edit_prefs(&PrefsEdit::new().auto_exit_node()).await.map(drop).map_err(|e| e.user_message()),
            Cmd::AllowLan(v) => c
                .edit_prefs(&PrefsEdit::new().set("ExitNodeAllowLANAccess", v))
                .await
                .map(drop)
                .map_err(|e| e.user_message()),
            Cmd::Pref(name, v) => c.edit_prefs(&PrefsEdit::new().set(name, v)).await.map(drop).map_err(|e| e.user_message()),
            Cmd::SwitchProfile(id) => c.switch_profile(&id).await.map_err(|e| e.user_message()),
            Cmd::AddAccount => {
                self.begin_login().await;
                c.add_account(None, None).await.map_err(|e| e.user_message())
            }
            Cmd::Login => {
                self.begin_login().await;
                c.login_current(None, None).await.map_err(|e| e.user_message())
            }
            Cmd::Logout => c.logout().await.map_err(|e| e.user_message()),
            Cmd::OpenGui(page) => {
                ipc::open_gui(Some(&self.conn), page, ksni::current_xdg_activation_token()).await;
                Ok(())
            }
            Cmd::SendFiles(target) => {
                ipc::launch_send(target.as_deref(), &[]);
                Ok(())
            }
            Cmd::Copy(text) => {
                if clipboard::copy(Some(&self.conn), &text).await {
                    self.notify(Notification::new("Copied to clipboard", text).icon("edit-copy").transient()).await;
                }
                Ok(())
            }
            Cmd::OpenUrl(url) => {
                open::open(&url);
                Ok(())
            }
            Cmd::OpenReceiveDir => {
                open::open_folder(&self.cfg.lock().await.receive_dir());
                Ok(())
            }
            Cmd::ReceiveNow => {
                receive::receive_now(&self).await;
                Ok(())
            }
            Cmd::GrantOperator => match system::grant_operator().await {
                Ok(()) => {
                    self.watcher.refresh();
                    self.notify(
                        Notification::new("Tailscale access granted", "You can now manage Tailscale without sudo.")
                            .icon("security-high")
                            .transient(),
                    )
                    .await;
                    Ok(())
                }
                Err(e) => Err(e),
            },
            Cmd::StartDaemon => system::start_daemon().await.map(|_| self.watcher.refresh()),
            Cmd::Quit => Ok(()),
        };
        if let Err(e) = res {
            self.error("Tailscale", e).await;
        }
        self.watcher.refresh();
    }
}
