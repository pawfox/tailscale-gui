//! Main-window controller. Lives on the UI thread; async work runs on the
//! tokio runtime and posts results back with [`post`].

use std::cell::{Cell, OnceCell, RefCell};
use std::future::Future;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Model, ModelRc, SharedString, TimerMode, VecModel};
use ts_localapi::{BackendState, Client, PrefsEdit};
use tsg_desktop::config::Config;
use tsg_desktop::portal::{self, Pick};
use tsg_desktop::watcher::{BusEvent, Daemon, Snapshot, Watcher};
use tsg_desktop::{autostart, clipboard, format, history, ipc, open, system, taildrop};

use crate::rows::{self, s};
use crate::send::SendCtrl;
use crate::{App, ExitRow, FileRow, HealthRow, MainWindow, PeerRow, ProfileRow};

thread_local! {
    static CTRL: OnceCell<Rc<Ctrl>> = const { OnceCell::new() };
}

/// Run `f` with the controller on the UI thread.
pub fn with_ctrl(f: impl FnOnce(&Rc<Ctrl>)) {
    CTRL.with(|c| {
        if let Some(c) = c.get() {
            f(c)
        }
    })
}

/// Post `f` to the UI thread from any thread.
pub fn post(f: impl FnOnce(&Rc<Ctrl>) + Send + 'static) {
    let _ = slint::invoke_from_event_loop(move || with_ctrl(f));
}

fn sync_model<T: Clone + PartialEq + 'static>(model: &VecModel<T>, rows: Vec<T>) {
    if model.row_count() == rows.len() {
        for (i, r) in rows.into_iter().enumerate() {
            if model.row_data(i).as_ref() != Some(&r) {
                model.set_row_data(i, r);
            }
        }
    } else {
        model.set_vec(rows);
    }
}

pub struct Ctrl {
    pub win: slint::Weak<MainWindow>,
    pub rt: tokio::runtime::Handle,
    pub client: Client,
    pub watcher: Watcher,
    pub conn: Option<zbus::Connection>,
    snap: RefCell<Arc<Snapshot>>,
    cfg: RefCell<Config>,
    peers: Rc<VecModel<PeerRow>>,
    exits: Rc<VecModel<ExitRow>>,
    profiles: Rc<VecModel<ProfileRow>>,
    profile_labels: Rc<VecModel<SharedString>>,
    health: Rc<VecModel<HealthRow>>,
    waiting: Rc<VecModel<FileRow>>,
    transfers: Rc<VecModel<FileRow>>,
    history: Rc<VecModel<FileRow>>,
    applied_hostname: RefCell<Option<String>>,
    applied_routes: RefCell<Option<String>>,
    login_requested: Cell<Option<Instant>>,
    confirm: RefCell<Option<(String, Instant)>>,
    toast_timer: slint::Timer,
    files_timer: slint::Timer,
    daemon_installed: bool,
    drop: DropSend,
}

/// State of a send started by dropping files on a device.
#[derive(Default)]
struct DropSend {
    task: RefCell<Option<tokio::task::AbortHandle>>,
    progress: RefCell<Option<(Arc<taildrop::Progress>, Instant, u64)>>,
    timer: slint::Timer,
    /// Bumped per drop so a late "clear status" doesn't wipe a newer one.
    generation: Cell<u64>,
}

impl Ctrl {
    pub fn install(
        win: &MainWindow,
        rt: tokio::runtime::Handle,
        watcher: Watcher,
        conn: Option<zbus::Connection>,
    ) -> Rc<Ctrl> {
        let c = Rc::new(Ctrl {
            win: win.as_weak(),
            rt,
            client: watcher.client().clone(),
            watcher,
            conn,
            snap: RefCell::new(Arc::new(Snapshot::default())),
            cfg: RefCell::new(Config::load()),
            peers: Rc::new(VecModel::default()),
            exits: Rc::new(VecModel::default()),
            profiles: Rc::new(VecModel::default()),
            profile_labels: Rc::new(VecModel::default()),
            health: Rc::new(VecModel::default()),
            waiting: Rc::new(VecModel::default()),
            transfers: Rc::new(VecModel::default()),
            history: Rc::new(VecModel::default()),
            applied_hostname: RefCell::new(None),
            applied_routes: RefCell::new(None),
            login_requested: Cell::new(None),
            confirm: RefCell::new(None),
            toast_timer: slint::Timer::default(),
            files_timer: slint::Timer::default(),
            daemon_installed: system::tailscaled_installed(),
            drop: DropSend::default(),
        });
        CTRL.with(|cell| {
            let _ = cell.set(c.clone());
        });

        let app = win.global::<App>();
        app.set_peers(ModelRc::from(c.peers.clone()));
        app.set_exit_nodes(ModelRc::from(c.exits.clone()));
        app.set_profiles(ModelRc::from(c.profiles.clone()));
        app.set_profile_labels(ModelRc::from(c.profile_labels.clone()));
        app.set_health(ModelRc::from(c.health.clone()));
        app.set_waiting(ModelRc::from(c.waiting.clone()));
        app.set_transfers(ModelRc::from(c.transfers.clone()));
        app.set_history(ModelRc::from(c.history.clone()));
        app.set_version_text(s(format!("Tailscale GUI {}", env!("CARGO_PKG_VERSION"))));
        c.wire_callbacks(&app);
        c.apply_config();
        c.start_background();
        c
    }

    fn app<R>(&self, f: impl FnOnce(&App) -> R) -> Option<R> {
        self.win.upgrade().map(|w| f(&w.global::<App>()))
    }

    // ---------------------------------------------------------------------
    // feedback

    pub fn toast(&self, msg: impl Into<String>, error: bool) {
        let msg = msg.into();
        self.app(|a| {
            a.set_toast(s(&msg));
            a.set_toast_error(error);
        });
        let secs = if error { 12 } else { 4 };
        self.toast_timer.start(TimerMode::SingleShot, Duration::from_secs(secs), || {
            with_ctrl(|c| {
                c.app(|a| a.set_toast(SharedString::new()));
            })
        });
    }

    /// Run an async action; on failure show the error and resync the UI so
    /// toggles snap back to the real state.
    fn act<Fut>(&self, what: &'static str, fut: Fut)
    where
        Fut: Future<Output = Result<String, String>> + Send + 'static,
    {
        self.app(|a| a.set_busy(true));
        let watcher = self.watcher.clone();
        self.rt.spawn(async move {
            let r = fut.await;
            watcher.refresh();
            post(move |c| {
                c.app(|a| a.set_busy(false));
                match r {
                    Ok(m) if !m.is_empty() => c.toast(m, false),
                    Ok(_) => {}
                    Err(e) => {
                        c.toast(format!("{what}: {e}"), true);
                        let snap = c.snap.borrow().clone();
                        c.apply(snap);
                    }
                }
            });
        });
    }

    fn begin_login(&self) {
        self.login_requested.set(Some(Instant::now()));
    }

    /// Two-click confirmation for destructive actions.
    fn confirmed(&self, key: &str, prompt: &str) -> bool {
        let mut c = self.confirm.borrow_mut();
        if let Some((k, t)) = c.as_ref()
            && k == key
            && t.elapsed() < Duration::from_secs(6)
        {
            *c = None;
            return true;
        }
        *c = Some((key.to_string(), Instant::now()));
        drop(c);
        self.toast(prompt, false);
        false
    }

    // ---------------------------------------------------------------------
    // state -> UI

    pub fn apply(&self, snap: Arc<Snapshot>) {
        *self.snap.borrow_mut() = snap.clone();
        let Some(win) = self.win.upgrade() else { return };
        let app = win.global::<App>();

        app.set_state_kind(s(rows::state_kind(&snap)));
        app.set_state_label(s(rows::state_label(&snap)));
        app.set_subtitle(s(rows::subtitle(&snap)));
        app.set_connected(snap.state.is_up());
        app.set_can_write(snap.can_write != Some(false));
        app.set_can_toggle(
            snap.daemon == Daemon::Running
                && snap.can_write != Some(false)
                && matches!(
                    snap.state,
                    BackendState::Running | BackendState::Starting | BackendState::Stopped | BackendState::NeedsLogin
                ),
        );
        app.set_daemon_installed(self.daemon_installed);
        app.set_account(s(snap.account()));

        // Login URL banner disappears once logged in.
        if matches!(snap.state, BackendState::Running | BackendState::Stopped) {
            app.set_login_url(SharedString::new());
        }

        let health: Vec<HealthRow> = snap
            .health
            .iter()
            .filter(|h| !h.title.is_empty() && h.severity != "low")
            .take(3)
            .map(|h| HealthRow { title: s(&h.title), text: s(&h.text), critical: h.impacts_connectivity })
            .collect();
        sync_model(&self.health, health);

        let update = snap
            .client_version
            .as_ref()
            .filter(|cv| !cv.running_latest && !cv.latest_version.is_empty())
            .map(|cv| {
                format!(
                    "Tailscale {} is available{}. Update it with Discover or `sudo apt upgrade`.",
                    cv.latest_version,
                    if cv.urgent_security_update { " (security update)" } else { "" }
                )
            })
            .unwrap_or_default();
        app.set_update_text(s(update));

        // Devices.
        let filter = app.get_peer_filter().to_string();
        if let Some(st) = &snap.status {
            sync_model(&self.peers, rows::peer_rows(st, &filter));
            let visible: Vec<_> = st.peer.values().filter(|p| p.is_device()).collect();
            app.set_online_count(visible.iter().filter(|p| p.online).count() as i32);
            app.set_total_count(visible.len() as i32);
            let mut sel = app.get_selected_id().to_string();
            if sel.is_empty() || (st.peer_by_id(&sel).is_none() && st.self_node.as_ref().is_none_or(|m| m.id != sel)) {
                sel = st.self_node.as_ref().map(|m| m.id.clone()).unwrap_or_default();
                app.set_selected_id(s(&sel));
            }
            let row = if st.self_node.as_ref().is_some_and(|m| m.id == sel) {
                st.self_node.as_ref().map(|m| rows::peer_row(st, m, true))
            } else {
                st.peer_by_id(&sel).map(|p| rows::peer_row(st, p, false))
            };
            app.set_has_selected(row.is_some());
            if let Some(r) = row {
                app.set_selected(r);
            }
        } else {
            self.peers.set_vec(vec![]);
            app.set_has_selected(false);
            app.set_online_count(0);
            app.set_total_count(0);
        }

        // Exit nodes.
        let (exits, summary) = rows::exit_rows(&snap, &app.get_exit_filter());
        sync_model(&self.exits, exits);
        app.set_exit_summary(s(summary));

        // Preferences.
        if let Some(p) = &snap.prefs {
            app.set_allow_lan(p.exit_node_allow_lan_access);
            app.set_p_accept_dns(p.corp_dns);
            app.set_p_accept_routes(p.route_all);
            app.set_p_shields_up(p.shields_up);
            app.set_p_run_ssh(p.run_ssh);
            app.set_p_web_client(p.run_web_client);
            app.set_p_advertise_exit(p.advertises_exit_node());
            app.set_p_update_check(p.auto_update.check);
            app.set_p_auto_update(p.auto_update.apply.unwrap_or(false));
            app.set_p_snat(!p.no_snat);
            app.set_p_stateful(!p.no_stateful_filtering.unwrap_or(false));
            app.set_p_netfilter(p.netfilter_mode.clamp(0, 2) as i32);
            app.set_p_operator(s(&p.operator_user));
            app.set_p_control(s(if p.control_url.contains("tailscale.com") { "" } else { &p.control_url }));
            // Don't clobber text fields the user is editing: only push
            // values that changed in tailscaled.
            let routes = p.subnet_routes().join(", ");
            if self.applied_routes.borrow().as_deref() != Some(routes.as_str()) {
                app.set_p_routes(s(&routes));
                *self.applied_routes.borrow_mut() = Some(routes);
            }
            if self.applied_hostname.borrow().as_deref() != Some(p.hostname.as_str()) {
                app.set_p_hostname(s(&p.hostname));
                *self.applied_hostname.borrow_mut() = Some(p.hostname.clone());
            }
        }

        // Accounts.
        let current = snap.current_profile.as_ref().map(|p| p.id.clone()).unwrap_or_default();
        let prows = rows::profile_rows(&snap.profiles, &current);
        let labels: Vec<SharedString> = prows.iter().map(|r| s(rows::profile_label(r))).collect();
        let idx = prows.iter().position(|r| r.current).map(|i| i as i32).unwrap_or(-1);
        sync_model(&self.profiles, prows);
        sync_model(&self.profile_labels, labels);
        app.set_profile_index(idx);

        // Outgoing transfers reported by tailscaled.
        let names = |id: &str| {
            snap.status
                .as_ref()
                .and_then(|st| st.peer_by_id(id))
                .map(|p| p.display_name().to_string())
                .unwrap_or_default()
        };
        let transfers: Vec<FileRow> = snap
            .outgoing
            .iter()
            .rev()
            .take(8)
            .map(|f| {
                let frac = if f.declared_size > 0 { (f.sent as f64 / f.declared_size as f64).min(1.0) as f32 } else { 0.0 };
                let state = if !f.finished {
                    format!("{} of {}", format::bytes(f.sent), format::bytes(f.declared_size.max(f.sent)))
                } else if f.succeeded {
                    format!("Sent · {}", format::bytes(f.sent))
                } else {
                    "Failed".into()
                };
                FileRow {
                    name: s(&f.name),
                    detail: s(format!("to {}  ·  {state}", names(&f.peer_id))),
                    path: SharedString::new(),
                    progress: frac,
                    active: !f.finished,
                    ok: !f.finished || f.succeeded,
                    incoming: false,
                }
            })
            .collect();
        sync_model(&self.transfers, transfers);
    }

    pub fn apply_config(&self) {
        let cfg = self.cfg.borrow().clone();
        self.app(|a| {
            a.set_a_tray(cfg.tray_enabled);
            a.set_a_autostart(autostart::is_enabled());
            a.set_a_auto_receive(cfg.auto_receive);
            a.set_a_dolphin(cfg.dolphin_device_menu);
            a.set_a_notify_conn(cfg.notify_connection);
            a.set_a_notify_files(cfg.notify_files);
            a.set_a_notify_exit(cfg.notify_exit_node);
            a.set_a_disconnect_on_quit(cfg.disconnect_on_quit);
            a.set_a_tray_offline(cfg.tray_show_offline);
            a.set_a_receive_dir(s(cfg.receive_dir().display().to_string()));
        });
    }

    fn save_config(&self) {
        if let Err(e) = self.cfg.borrow().save() {
            self.toast(format!("Could not save settings: {e}"), true);
        }
        if let Some(conn) = self.conn.clone() {
            self.rt.spawn(async move { ipc::reload_tray(&conn).await });
        }
        self.apply_config();
    }

    pub fn show_page(&self, page: &str) {
        let tab = match page {
            "devices" => 0,
            "exit" | "exit-node" => 1,
            "taildrop" | "files" => 2,
            "accounts" | "account" => 3,
            "settings" => 4,
            _ => return,
        };
        self.app(|a| a.set_tab(tab));
    }

    pub fn activate(&self, page: &str) {
        self.show_page(page);
        if let Some(w) = self.win.upgrade() {
            w.window().set_minimized(false);
            let _ = w.show();
        }
    }

    // ---------------------------------------------------------------------
    // background refreshes

    fn start_background(self: &Rc<Self>) {
        // Waiting files + history, every few seconds while the window is open.
        self.refresh_files();
        self.files_timer.start(TimerMode::Repeated, Duration::from_secs(4), || with_ctrl(|c| c.refresh_files()));
    }

    pub fn refresh_files(&self) {
        let client = self.client.clone();
        let snap = self.snap.borrow().clone();
        let auto = self.cfg.borrow().auto_receive;
        self.rt.spawn(async move {
            let waiting = if snap.can_write == Some(true) && snap.daemon == Daemon::Running && !auto {
                client.waiting_files(0).await.unwrap_or_default()
            } else {
                vec![]
            };
            let hist = tokio::task::spawn_blocking(history::load).await.unwrap_or_default();
            post(move |c| c.apply_files(waiting, hist));
        });
    }

    fn apply_files(&self, waiting: Vec<ts_localapi::WaitingFile>, hist: Vec<history::Entry>) {
        let w: Vec<FileRow> = waiting
            .iter()
            .map(|f| FileRow {
                name: s(&f.name),
                detail: s(format::bytes(f.size)),
                path: SharedString::new(),
                progress: 0.0,
                active: false,
                ok: true,
                incoming: true,
            })
            .collect();
        sync_model(&self.waiting, w);
        let h: Vec<FileRow> = hist
            .iter()
            .take(30)
            .map(|e| {
                let what = if e.incoming {
                    "Received".to_string()
                } else if e.peer.is_empty() {
                    "Sent".to_string()
                } else {
                    format!("Sent to {}", e.peer)
                };
                let mut detail = format!("{what}  ·  {}  ·  {}", format::bytes(e.size as i64), format::date(e.time));
                if let Some(err) = &e.error {
                    detail = format!("{detail}  ·  {err}");
                }
                FileRow {
                    name: s(&e.name),
                    detail: s(detail),
                    path: s(e.path.as_ref().filter(|p| p.exists()).map(|p| p.display().to_string()).unwrap_or_default()),
                    progress: 0.0,
                    active: false,
                    ok: e.ok,
                    incoming: e.incoming,
                }
            })
            .collect();
        sync_model(&self.history, h);
    }

    pub fn on_bus_event(&self, ev: BusEvent) {
        match ev {
            BusEvent::BrowseToUrl(url) => {
                let ours = self.login_requested.get().is_some_and(|t| t.elapsed() < Duration::from_secs(120));
                if ours {
                    self.login_requested.set(None);
                    open::open(&url);
                }
                self.app(|a| a.set_login_url(s(&url)));
            }
            BusEvent::LoginFinished => {
                self.app(|a| a.set_login_url(SharedString::new()));
                self.toast("Logged in.", false);
            }
            BusEvent::FilesWaiting => self.refresh_files(),
            BusEvent::ErrMessage(m) => self.toast(m, true),
        }
    }

    // ---------------------------------------------------------------------
    // callbacks

    fn wire_callbacks(&self, app: &App) {
        app.on_set_connected(|on| with_ctrl(|c| c.set_connected(on)));
        app.on_login(|| {
            with_ctrl(|c| {
                c.begin_login();
                let client = c.client.clone();
                c.act("Log in", async move { client.login_current(None, None).await.map(|_| String::new()).map_err(|e| e.user_message()) });
            })
        });
        app.on_reauth(|| {
            with_ctrl(|c| {
                c.begin_login();
                let client = c.client.clone();
                c.act("Re-authenticate", async move {
                    client.login_interactive().await.map(|_| "Opening your browser to re-authenticate…".into()).map_err(|e| e.user_message())
                });
            })
        });
        app.on_grant_access(|| {
            with_ctrl(|c| {
                c.act("Grant access", async move {
                    system::grant_operator().await.map(|_| "Access granted. You can now manage Tailscale.".into())
                })
            })
        });
        app.on_start_daemon(|| {
            with_ctrl(|c| c.act("Start service", async move { system::start_daemon().await.map(|_| "Tailscale service started.".into()) }))
        });
        app.on_open_url(|u| {
            open::open(&u);
        });
        app.on_copy(|text| with_ctrl(|c| c.copy(text.to_string())));
        app.on_select_peer(|_id| {
            with_ctrl(|c| {
                c.app(|a| a.set_ping_result(SharedString::new()));
                let snap = c.snap.borrow().clone();
                c.apply(snap);
            })
        });
        app.on_filter_peers(|_t| {
            with_ctrl(|c| {
                let snap = c.snap.borrow().clone();
                c.apply(snap);
            })
        });
        app.on_filter_exits(|_t| {
            with_ctrl(|c| {
                let snap = c.snap.borrow().clone();
                c.apply(snap);
            })
        });
        app.on_ping(|id| with_ctrl(|c| c.ping(id.to_string())));
        app.on_send_to(|id| with_ctrl(|c| c.pick_and_send(Some(id.to_string()))));
        app.on_send_files(|| with_ctrl(|c| c.pick_and_send(None)));
        app.on_accepts_files(|data| data.has_file_paths());
        app.on_drop_files(|id, data| {
            let files: Vec<PathBuf> = data
                .file_paths()
                .map(|paths| paths.map(|p| p.to_path_buf()).collect())
                .unwrap_or_default();
            with_ctrl(|c| c.drop_send(id.to_string(), files));
        });
        app.on_cancel_drop(|| with_ctrl(|c| c.cancel_drop()));
        app.on_use_exit(|id| with_ctrl(|c| c.use_exit(id.to_string())));
        app.on_set_pref(|name, v| with_ctrl(|c| c.set_pref(&name, v)));
        app.on_apply_hostname(|h| {
            with_ctrl(|c| {
                let client = c.client.clone();
                let h = h.trim().to_string();
                c.act("Rename device", async move {
                    client
                        .edit_prefs(&PrefsEdit::new().set("Hostname", h.clone()))
                        .await
                        .map(|_| if h.is_empty() { "Using the system hostname.".into() } else { format!("Device name set to {h}.") })
                        .map_err(|e| e.user_message())
                });
            })
        });
        app.on_apply_routes(|t| with_ctrl(|c| c.apply_routes(&t)));
        app.on_set_netfilter(|i| {
            with_ctrl(|c| {
                let client = c.client.clone();
                c.act("Netfilter mode", async move {
                    client.edit_prefs(&PrefsEdit::new().set("NetfilterMode", i)).await.map(|_| String::new()).map_err(|e| e.user_message())
                });
            })
        });
        app.on_set_app(|name, v| with_ctrl(|c| c.set_app(&name, v)));
        app.on_choose_receive_dir(|| with_ctrl(|c| c.choose_receive_dir()));
        app.on_open_receive_dir(|| {
            with_ctrl(|c| {
                open::open_folder(&c.cfg.borrow().receive_dir());
            })
        });
        app.on_profile_selected(|idx| {
            with_ctrl(|c| {
                let row = c.profiles.row_data(idx.max(0) as usize);
                if let Some(r) = row
                    && !r.current
                {
                    c.switch_profile(r.id.to_string());
                }
            })
        });
        app.on_switch_profile(|id| with_ctrl(|c| c.switch_profile(id.to_string())));
        app.on_remove_profile(|id| {
            with_ctrl(|c| {
                let name = c
                    .profiles
                    .iter()
                    .find(|r| r.id == id)
                    .map(|r| r.account.to_string())
                    .unwrap_or_default();
                if !c.confirmed(&format!("rm:{id}"), &format!("Click Remove again to remove {name} from this device.")) {
                    return;
                }
                let client = c.client.clone();
                let id = id.to_string();
                c.act("Remove account", async move {
                    client.delete_profile(&id).await.map(|_| "Account removed.".into()).map_err(|e| e.user_message())
                });
            })
        });
        app.on_add_account(|control, key| {
            with_ctrl(|c| {
                let control = control.trim().to_string();
                let key = key.trim().to_string();
                if !control.is_empty() && !(control.starts_with("https://") || control.starts_with("http://")) {
                    c.toast("The login server must be a URL starting with https://", true);
                    return;
                }
                if key.is_empty() {
                    c.begin_login();
                }
                let client = c.client.clone();
                c.act("Add account", async move {
                    client
                        .add_account(Some(&control).filter(|c| !c.is_empty()).map(|s| s.as_str()), Some(&key).filter(|k| !k.is_empty()).map(|s| s.as_str()))
                        .await
                        .map(|_| if key.is_empty() { "Opening your browser to log in…".into() } else { "Logging in with the auth key…".into() })
                        .map_err(|e| e.user_message())
                });
            })
        });
        app.on_logout(|| {
            with_ctrl(|c| {
                if !c.confirmed("logout", "Click Log out again to log this device out of the current account.") {
                    return;
                }
                let client = c.client.clone();
                c.act("Log out", async move { client.logout().await.map(|_| "Logged out.".into()).map_err(|e| e.user_message()) });
            })
        });
        app.on_save_waiting(|name| with_ctrl(|c| c.save_waiting(name.to_string())));
        app.on_delete_waiting(|name| {
            with_ctrl(|c| {
                let client = c.client.clone();
                let name = name.to_string();
                c.act("Delete file", async move { client.delete_file(&name).await.map(|_| String::new()).map_err(|e| e.user_message()) });
                c.refresh_files();
            })
        });
        app.on_open_path(|p| {
            open::open(&p);
        });
        app.on_show_path(|p| {
            with_ctrl(|c| {
                let conn = c.conn.clone();
                let p = PathBuf::from(p.as_str());
                c.rt.spawn(async move { open::show_in_folder(conn.as_ref(), &p).await });
            })
        });
        app.on_clear_history(|| {
            with_ctrl(|c| {
                history::clear();
                c.refresh_files();
            })
        });
        app.on_run_netcheck(|| with_ctrl(|c| c.run_tool(true)));
        app.on_run_dns_status(|| with_ctrl(|c| c.run_tool(false)));
        app.on_bug_report(|| {
            with_ctrl(|c| {
                c.app(|a| a.set_tool_busy(true));
                let client = c.client.clone();
                let conn = c.conn.clone();
                c.rt.spawn(async move {
                    let r = client.bug_report("Submitted from Tailscale GUI").await;
                    if let Ok(id) = &r {
                        clipboard::copy(conn.as_ref(), id).await;
                    }
                    post(move |c| {
                        c.app(|a| {
                            a.set_tool_busy(false);
                            a.set_tool_output(s(match &r {
                                Ok(id) => format!("Bug report created: {id}\n\nThe ID was copied to your clipboard. Share it with Tailscale support."),
                                Err(e) => format!("Could not create a bug report: {}", e.user_message()),
                            }));
                        });
                    });
                });
            })
        });
        app.on_dismiss_toast(|| {
            with_ctrl(|c| {
                c.app(|a| a.set_toast(SharedString::new()));
            })
        });
    }

    fn copy(&self, text: String) {
        let conn = self.conn.clone();
        self.rt.spawn(async move {
            let ok = clipboard::copy(conn.as_ref(), &text).await;
            post(move |c| {
                if ok {
                    c.toast(format!("Copied {text}"), false)
                } else {
                    c.toast("Could not access the clipboard", true)
                }
            });
        });
    }

    fn set_connected(&self, on: bool) {
        let state = self.snap.borrow().state;
        let client = self.client.clone();
        if on && state == BackendState::NeedsLogin {
            self.begin_login();
            self.act("Log in", async move {
                client.login_current(None, None).await.map(|_| "Opening your browser to log in…".into()).map_err(|e| e.user_message())
            });
        } else {
            self.act(if on { "Connect" } else { "Disconnect" }, async move {
                client.set_running(on).await.map(|_| String::new()).map_err(|e| e.user_message())
            });
        }
    }

    fn use_exit(&self, id: String) {
        let client = self.client.clone();
        let edit = match id.as_str() {
            "" => PrefsEdit::new().clear_exit_node(),
            "auto" => PrefsEdit::new().auto_exit_node(),
            other => PrefsEdit::new().exit_node(other),
        };
        self.act("Exit node", async move { client.edit_prefs(&edit).await.map(|_| String::new()).map_err(|e| e.user_message()) });
    }

    fn set_pref(&self, name: &str, v: bool) {
        let prefs = self.snap.borrow().prefs.clone();
        let edit = match name {
            "AdvertiseExitNode" => {
                let routes = prefs.as_ref().map(|p| p.subnet_routes()).unwrap_or_default();
                PrefsEdit::new().advertise(&routes, v)
            }
            "SNAT" => PrefsEdit::new().set("NoSNAT", !v),
            "StatefulFiltering" => PrefsEdit::new().set("NoStatefulFiltering", !v),
            "AutoUpdate.Check" => PrefsEdit::new().auto_update_check(v),
            "AutoUpdate.Apply" => PrefsEdit::new().auto_update_apply(v),
            other => PrefsEdit::new().set(other, v),
        };
        let client = self.client.clone();
        let msg = if name == "AdvertiseExitNode" && v {
            "This device now offers to be an exit node. Approve it in the admin console.".to_string()
        } else {
            String::new()
        };
        self.act("Change setting", async move { client.edit_prefs(&edit).await.map(|_| msg).map_err(|e| e.user_message()) });
    }

    fn apply_routes(&self, text: &str) {
        let routes: Vec<String> = text
            .split([',', ' ', '\n', ';'])
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .map(str::to_string)
            .collect();
        if let Some(bad) = routes.iter().find(|r| !valid_cidr(r)) {
            self.toast(format!("“{bad}” is not a valid route; use CIDR notation like 192.168.1.0/24"), true);
            return;
        }
        let advertise_exit = self.snap.borrow().prefs.as_ref().is_some_and(|p| p.advertises_exit_node());
        let client = self.client.clone();
        // Make the field reflect what tailscaled accepted afterwards.
        *self.applied_routes.borrow_mut() = None;
        self.act("Advertise routes", async move {
            client
                .edit_prefs(&PrefsEdit::new().advertise(&routes, advertise_exit))
                .await
                .map(|_| {
                    if routes.is_empty() {
                        "No subnet routes advertised.".into()
                    } else {
                        "Routes advertised. Approve them in the admin console; IP forwarding must be enabled on this machine.".into()
                    }
                })
                .map_err(|e| e.user_message())
        });
    }

    fn set_app(&self, name: &str, v: bool) {
        match name {
            "autostart" => {
                if let Err(e) = autostart::set_enabled(v) {
                    self.toast(format!("Could not change autostart: {e}"), true);
                }
                self.apply_config();
                return;
            }
            "tray_enabled" => {
                self.cfg.borrow_mut().tray_enabled = v;
                self.save_config();
                if let Some(conn) = self.conn.clone() {
                    self.rt.spawn(async move {
                        if v {
                            ipc::ensure_tray(&conn).await;
                        } else if let Ok(p) = ipc::TrayProxy::new(&conn).await {
                            let _ = p.quit().await;
                        }
                    });
                }
                return;
            }
            _ => {}
        }
        {
            let mut cfg = self.cfg.borrow_mut();
            match name {
                "auto_receive" => cfg.auto_receive = v,
                "dolphin_device_menu" => cfg.dolphin_device_menu = v,
                "notify_connection" => cfg.notify_connection = v,
                "notify_files" => cfg.notify_files = v,
                "notify_exit_node" => cfg.notify_exit_node = v,
                "disconnect_on_quit" => cfg.disconnect_on_quit = v,
                "tray_show_offline" => cfg.tray_show_offline = v,
                _ => return,
            }
        }
        self.save_config();
        if name == "auto_receive" {
            self.refresh_files();
        }
    }

    fn choose_receive_dir(&self) {
        let Some(conn) = self.conn.clone() else { return };
        self.rt.spawn(async move {
            let r = portal::choose(&conn, "Folder for received files", Pick::Folder, false).await;
            post(move |c| match r {
                Ok(paths) => {
                    if let Some(p) = paths.into_iter().next() {
                        c.cfg.borrow_mut().receive_dir = Some(p);
                        c.save_config();
                    }
                }
                Err(e) => c.toast(format!("Could not open the folder chooser: {e}"), true),
            });
        });
    }

    fn switch_profile(&self, id: String) {
        let client = self.client.clone();
        self.act("Switch account", async move {
            client.switch_profile(&id).await.map(|_| "Switched account.".into()).map_err(|e| e.user_message())
        });
    }

    fn ping(&self, id: String) {
        let snap = self.snap.borrow().clone();
        let Some(ip) = snap
            .status
            .as_ref()
            .and_then(|st| st.peer_by_id(&id))
            .and_then(|p| p.ipv4().or(p.ipv6()).map(str::to_string))
        else {
            return;
        };
        self.app(|a| {
            a.set_pinging(true);
            a.set_ping_result(s("Pinging…"));
        });
        let client = self.client.clone();
        self.rt.spawn(async move {
            // Like `tailscale ping`: retry until a direct path is found.
            let mut lines = Vec::new();
            let mut last_err = None;
            for i in 0..6 {
                match client.ping(&ip, "disco").await {
                    Ok(r) if r.err.is_empty() => {
                        lines.push(format!("pong from {}: {}", if r.node_name.is_empty() { &ip } else { &r.node_name }, r.describe()));
                        if r.is_direct() || i >= 4 {
                            break;
                        }
                    }
                    Ok(r) => last_err = Some(r.err),
                    Err(e) => last_err = Some(e.user_message()),
                }
                let partial = lines.join("\n");
                let id2 = id.clone();
                post(move |c| {
                    c.app(|a| {
                        if a.get_selected_id() == id2.as_str() && !partial.is_empty() {
                            a.set_ping_result(s(&partial));
                        }
                    });
                });
                tokio::time::sleep(Duration::from_millis(400)).await;
            }
            let text = if lines.is_empty() {
                format!("No reply: {}", last_err.unwrap_or_else(|| "timed out".into()))
            } else {
                let mut t = lines.join("\n");
                if !t.contains("direct") {
                    t.push_str("\nNo direct connection yet; traffic is relayed (DERP).");
                }
                t
            };
            post(move |c| {
                c.app(|a| {
                    a.set_pinging(false);
                    if a.get_selected_id() == id.as_str() {
                        a.set_ping_result(s(&text));
                    }
                });
            });
        });
    }

    fn pick_and_send(&self, target: Option<String>) {
        let Some(conn) = self.conn.clone() else {
            self.toast("The file chooser needs a D-Bus session.", true);
            return;
        };
        self.rt.spawn(async move {
            let r = portal::choose(&conn, "Send with Taildrop", Pick::Files, true).await;
            post(move |c| match r {
                Ok(files) if !files.is_empty() => {
                    SendCtrl::open(c.rt.clone(), c.client.clone(), Some(conn.clone()), files, target.clone(), target.is_some());
                }
                Ok(_) => {}
                Err(e) => c.toast(format!("Could not open the file chooser: {e}"), true),
            });
        });
    }

    /// Files dropped on a device in the details pane: send them right away,
    /// with progress shown in the drop zone.
    fn drop_send(&self, target: String, files: Vec<PathBuf>) {
        if files.is_empty() || target.is_empty() {
            return;
        }
        if self.drop.task.borrow().is_some() {
            // Already sending by drop: use a separate window for this one.
            SendCtrl::open(self.rt.clone(), self.client.clone(), self.conn.clone(), files, Some(target), true);
            return;
        }
        let peer = self
            .snap
            .borrow()
            .status
            .as_ref()
            .and_then(|st| st.peer_by_id(&target))
            .map(|p| p.display_name().to_string())
            .unwrap_or_else(|| target.clone());
        let generation = self.drop.generation.get() + 1;
        self.drop.generation.set(generation);
        let progress = Arc::new(taildrop::Progress::default());
        *self.drop.progress.borrow_mut() = Some((progress.clone(), Instant::now(), 0));
        self.app(|a| {
            a.set_drop_target(s(&target));
            a.set_drop_busy(true);
            a.set_drop_failed(false);
            a.set_drop_progress(0.0);
            a.set_drop_status(s(format!("Preparing to send to {peer}…")));
        });
        self.drop.timer.start(TimerMode::Repeated, Duration::from_millis(200), || {
            with_ctrl(|c| c.drop_tick())
        });
        let client = self.client.clone();
        let handle = self.rt.spawn(async move {
            let planned = {
                let files = files.clone();
                tokio::task::spawn_blocking(move || taildrop::plan(&files))
                    .await
                    .unwrap_or_else(|e| Err(e.to_string()))
            };
            let (items, result) = match planned {
                Ok(items) => {
                    let r = taildrop::send(&client, &target, &items, progress).await;
                    (items, r)
                }
                Err(e) => (vec![], Err(e)),
            };
            crate::send::record_history(&items, &peer, &result);
            let count = items.len();
            post(move |c| c.drop_finished(generation, &peer, count, result));
        });
        *self.drop.task.borrow_mut() = Some(handle.abort_handle());
    }

    fn drop_tick(&self) {
        let mut guard = self.drop.progress.borrow_mut();
        let Some((p, last_t, last_b)) = guard.as_mut() else { return };
        let sent = p.sent_bytes.load(std::sync::atomic::Ordering::Relaxed);
        let total = p.total_bytes.load(std::sync::atomic::Ordering::Relaxed);
        let elapsed = last_t.elapsed().as_secs_f64().max(0.001);
        let speed = (sent.saturating_sub(*last_b) as f64 / elapsed) as i64;
        if elapsed > 1.0 {
            *last_t = Instant::now();
            *last_b = sent;
        }
        let frac = p.fraction();
        let text = (total > 0).then(|| crate::send::progress_text(p, speed));
        drop(guard);
        self.app(|a| {
            a.set_drop_progress(frac);
            if let Some(t) = text {
                a.set_drop_status(s(t));
            }
        });
    }

    fn drop_finished(&self, generation: u64, peer: &str, count: usize, result: Result<(), String>) {
        if generation != self.drop.generation.get() {
            return; // cancelled and superseded
        }
        self.drop.timer.stop();
        *self.drop.task.borrow_mut() = None;
        *self.drop.progress.borrow_mut() = None;
        let ok = result.is_ok();
        let text = match result {
            Ok(()) if count == 1 => format!("Sent to {peer} ✓"),
            Ok(()) => format!("Sent {count} items to {peer} ✓"),
            Err(e) => format!("Could not send to {peer}: {e}"),
        };
        self.app(|a| {
            a.set_drop_busy(false);
            a.set_drop_failed(!ok);
            a.set_drop_progress(if ok { 1.0 } else { 0.0 });
            a.set_drop_status(s(&text));
        });
        self.refresh_files();
        self.clear_drop_status_later(generation, if ok { 5 } else { 15 });
    }

    fn cancel_drop(&self) {
        let Some(task) = self.drop.task.borrow_mut().take() else { return };
        task.abort();
        self.drop.timer.stop();
        *self.drop.progress.borrow_mut() = None;
        let generation = self.drop.generation.get() + 1;
        self.drop.generation.set(generation);
        self.app(|a| {
            a.set_drop_busy(false);
            a.set_drop_failed(true);
            a.set_drop_status(s("Cancelled."));
        });
        self.clear_drop_status_later(generation, 4);
    }

    fn clear_drop_status_later(&self, generation: u64, secs: u64) {
        slint::Timer::single_shot(Duration::from_secs(secs), move || {
            with_ctrl(|c| {
                if c.drop.generation.get() == generation && c.drop.task.borrow().is_none() {
                    c.app(|a| {
                        a.set_drop_status(SharedString::new());
                        a.set_drop_target(SharedString::new());
                    });
                }
            })
        });
    }

    fn save_waiting(&self, name: String) {
        let client = self.client.clone();
        let dir = self.cfg.borrow().receive_dir();
        self.app(|a| a.set_busy(true));
        self.rt.spawn(async move {
            let result: Result<Vec<(PathBuf, u64)>, String> = if name.is_empty() {
                match taildrop::receive_all(&client, &dir).await {
                    Ok((saved, errs)) if errs.is_empty() => Ok(saved),
                    Ok((_, errs)) => Err(errs.join("; ")),
                    Err(e) => Err(e.user_message()),
                }
            } else {
                taildrop::receive_one(&client, &dir, &name).await.map(|p| {
                    let size = std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0);
                    vec![(p, size)]
                })
            };
            if let Ok(saved) = &result {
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
            }
            post(move |c| {
                c.app(|a| a.set_busy(false));
                match result {
                    Ok(saved) => c.toast(format!("Saved {} file(s) to {}", saved.len(), dir.display()), false),
                    Err(e) => c.toast(format!("Could not save: {e}"), true),
                }
                c.refresh_files();
            });
        });
    }

    fn run_tool(&self, netcheck: bool) {
        self.app(|a| {
            a.set_tool_busy(true);
            a.set_tool_output(s(if netcheck { "Running network check…" } else { "Reading DNS status…" }));
        });
        self.rt.spawn(async move {
            let r = if netcheck { system::netcheck().await } else { system::dns_status().await };
            post(move |c| {
                c.app(|a| {
                    a.set_tool_busy(false);
                    a.set_tool_output(s(match r {
                        Ok(out) => out,
                        Err(e) => format!("Failed: {e}"),
                    }));
                });
            });
        });
    }
}

fn valid_cidr(r: &str) -> bool {
    let Some((ip, bits)) = r.split_once('/') else { return false };
    let Ok(bits) = bits.parse::<u8>() else { return false };
    match ip.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(_)) => bits <= 32,
        Ok(std::net::IpAddr::V6(_)) => bits <= 128,
        Err(_) => false,
    }
}

/// Forward watcher snapshots and bus events to the UI thread, coalescing
/// bursts so the UI never processes stale intermediate states.
pub fn spawn_forwarders(rt: &tokio::runtime::Handle, watcher: &Watcher) {
    let pending = Arc::new(AtomicBool::new(false));
    let mut rx = watcher.subscribe();
    let w = watcher.clone();
    rt.spawn(async move {
        loop {
            rx.borrow_and_update();
            if !pending.swap(true, Ordering::AcqRel) {
                let pending = pending.clone();
                let w = w.clone();
                post(move |c| {
                    pending.store(false, Ordering::Release);
                    c.apply(w.snapshot());
                });
            }
            if rx.changed().await.is_err() {
                break;
            }
        }
    });
    let mut ev = watcher.events();
    rt.spawn(async move {
        loop {
            match ev.recv().await {
                Ok(e) => post(move |c| c.on_bus_event(e)),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
    });
}
