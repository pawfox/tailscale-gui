//! A resilient view of tailscaled's state.
//!
//! One task subscribes to the IPN bus, reconnects with backoff whenever
//! tailscaled restarts, debounces bursts of peer changes into a single
//! status fetch, and publishes immutable snapshots through a `watch`
//! channel. Consumers never block the watcher (and the watcher never blocks
//! a UI thread), which avoids the freezes Trayscale users hit.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{broadcast, mpsc, watch};
use tokio::time::Instant;
use ts_localapi::{
    BackendState, Client, ClientVersion, Error, LoginProfile, OutgoingFile, PartialFile, Prefs, Status,
    UnhealthyState,
};

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum Daemon {
    #[default]
    Unknown,
    Running,
    /// Socket missing / connection refused.
    NotRunning,
    /// Any other failure talking to tailscaled.
    Error(String),
}

#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub daemon: Daemon,
    pub state: BackendState,
    pub status: Option<Arc<Status>>,
    pub prefs: Option<Arc<Prefs>>,
    pub profiles: Arc<Vec<LoginProfile>>,
    pub current_profile: Option<LoginProfile>,
    /// Whether this user may change settings (root or operator). `None`
    /// until known.
    pub can_write: Option<bool>,
    pub health: Arc<Vec<UnhealthyState>>,
    pub suggested_exit_node: Option<String>,
    pub client_version: Option<ClientVersion>,
    pub outgoing: Arc<Vec<OutgoingFile>>,
    pub incoming: Arc<Vec<PartialFile>>,
    /// Increases on every publish.
    pub seq: u64,
}

impl Snapshot {
    pub fn self_name(&self) -> String {
        self.status
            .as_ref()
            .and_then(|s| s.self_node.as_ref())
            .map(|n| n.display_name().to_string())
            .unwrap_or_default()
    }

    pub fn tailnet(&self) -> String {
        self.status
            .as_ref()
            .and_then(|s| s.current_tailnet.as_ref())
            .map(|t| t.name.clone())
            .unwrap_or_default()
    }

    /// Display name of the exit node in use, if any.
    pub fn exit_node_name(&self) -> Option<String> {
        let st = self.status.as_ref()?;
        if let Some(p) = st.current_exit_node() {
            return Some(p.display_name().to_string());
        }
        let prefs = self.prefs.as_ref()?;
        if prefs.using_auto_exit_node() {
            return Some("Automatic".into());
        }
        if !prefs.exit_node_id.is_empty() {
            return Some(
                st.peer_by_id(&prefs.exit_node_id)
                    .map(|p| p.display_name().to_string())
                    .unwrap_or_else(|| prefs.exit_node_id.clone()),
            );
        }
        None
    }

    /// The login name of the signed-in user (works without operator rights).
    pub fn account(&self) -> String {
        if let Some(p) = &self.current_profile
            && !p.account().is_empty()
        {
            return p.account().to_string();
        }
        let Some(st) = &self.status else { return String::new() };
        st.self_node
            .as_ref()
            .and_then(|n| st.user.get(&n.user_id.to_string()))
            .map(|u| u.login_name.clone())
            .unwrap_or_default()
    }
}

#[derive(Debug, Clone)]
pub enum BusEvent {
    BrowseToUrl(String),
    FilesWaiting,
    LoginFinished,
    ErrMessage(String),
}

enum Cmd {
    Refresh,
    SetInterval(Duration),
}

/// Handle to the background watcher task.
#[derive(Clone)]
pub struct Watcher {
    snap: watch::Receiver<Arc<Snapshot>>,
    cmd: mpsc::UnboundedSender<Cmd>,
    events: broadcast::Sender<BusEvent>,
    client: Client,
}

impl Watcher {
    /// Spawns the watcher on the current tokio runtime. `interval` is the
    /// period of the background status refresh (traffic counters, "last
    /// seen" times), on top of event-driven refreshes.
    pub fn spawn(client: Client, interval: Duration) -> Self {
        let (tx, rx) = watch::channel(Arc::new(Snapshot::default()));
        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (ev_tx, _) = broadcast::channel(32);
        tokio::spawn(run(client.clone(), tx, cmd_rx, ev_tx.clone(), interval));
        Self { snap: rx, cmd: cmd_tx, events: ev_tx, client }
    }

    pub fn client(&self) -> &Client {
        &self.client
    }

    pub fn snapshot(&self) -> Arc<Snapshot> {
        self.snap.borrow().clone()
    }

    pub fn subscribe(&self) -> watch::Receiver<Arc<Snapshot>> {
        self.snap.clone()
    }

    pub fn events(&self) -> broadcast::Receiver<BusEvent> {
        self.events.subscribe()
    }

    /// Force a full refresh (status, prefs, profiles) now.
    pub fn refresh(&self) {
        let _ = self.cmd.send(Cmd::Refresh);
    }

    pub fn set_interval(&self, d: Duration) {
        let _ = self.cmd.send(Cmd::SetInterval(d));
    }
}

fn publish(tx: &watch::Sender<Arc<Snapshot>>, snap: &mut Snapshot) {
    snap.seq += 1;
    tx.send_replace(Arc::new(snap.clone()));
}

fn health_list(h: ts_localapi::HealthState) -> Arc<Vec<UnhealthyState>> {
    let mut v: Vec<UnhealthyState> = h.warnings.into_values().collect();
    v.sort_by(|a, b| a.title.cmp(&b.title));
    Arc::new(v)
}

async fn refresh_status(client: &Client, snap: &mut Snapshot) -> Result<(), Error> {
    let st = client.status().await?;
    snap.state = st.state();
    if st.client_version.is_some() {
        snap.client_version = st.client_version.clone();
    }
    snap.status = Some(Arc::new(st));
    Ok(())
}

async fn refresh_profiles(client: &Client, snap: &mut Snapshot) {
    match client.profiles().await {
        Ok(p) => {
            snap.can_write = Some(true);
            snap.profiles = Arc::new(p);
            snap.current_profile = client.current_profile().await.ok();
        }
        Err(e) if e.is_access_denied() => {
            snap.can_write = Some(false);
            snap.profiles = Arc::new(Vec::new());
            snap.current_profile = None;
        }
        Err(e) => tracing::debug!("profiles: {e}"),
    }
}

async fn full_refresh(client: &Client, snap: &mut Snapshot) -> Result<(), Error> {
    refresh_status(client, snap).await?;
    if let Ok(p) = client.prefs().await {
        snap.prefs = Some(Arc::new(p));
    }
    refresh_profiles(client, snap).await;
    Ok(())
}

fn daemon_error(e: &Error) -> Daemon {
    if e.is_not_running() { Daemon::NotRunning } else { Daemon::Error(e.user_message()) }
}

async fn run(
    client: Client,
    tx: watch::Sender<Arc<Snapshot>>,
    mut cmds: mpsc::UnboundedReceiver<Cmd>,
    events: broadcast::Sender<BusEvent>,
    mut interval: Duration,
) {
    let mut snap = Snapshot::default();
    let mut backoff = Duration::from_millis(250);
    loop {
        let mut bus = match client.watch_ipn_bus_auto().await {
            Ok(w) => w,
            Err(e) => {
                let d = daemon_error(&e);
                if snap.daemon != d {
                    tracing::info!("tailscaled unavailable: {e}");
                    snap.daemon = d;
                    snap.status = None;
                    snap.state = BackendState::NoState;
                    publish(&tx, &mut snap);
                }
                tokio::select! {
                    _ = tokio::time::sleep(backoff) => {}
                    c = cmds.recv() => match c {
                        Some(Cmd::SetInterval(d)) => interval = d,
                        Some(Cmd::Refresh) => {}
                        None => return,
                    },
                }
                backoff = (backoff * 2).min(Duration::from_secs(5));
                continue;
            }
        };
        backoff = Duration::from_millis(250);
        snap.daemon = Daemon::Running;
        if let Err(e) = full_refresh(&client, &mut snap).await {
            snap.daemon = daemon_error(&e);
        }
        publish(&tx, &mut snap);

        let mut debounce: Option<Instant> = None;
        let mut profiles_due = false;
        let mut tick = tokio::time::interval_at(Instant::now() + interval, interval);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            let deadline = debounce.unwrap_or_else(|| Instant::now() + Duration::from_secs(3600));
            tokio::select! {
                n = bus.next() => {
                    let n = match n {
                        Ok(Some(n)) => n,
                        Ok(None) => { tracing::info!("IPN bus closed; reconnecting"); break; }
                        Err(e) => { tracing::info!("IPN bus error: {e}; reconnecting"); break; }
                    };
                    let mut changed = false;
                    let affects = n.affects_status();
                    if let Some(s) = n.backend_state() {
                        if s != snap.state {
                            snap.state = s;
                            changed = true;
                        }
                        profiles_due = true;
                    }
                    if let Some(p) = n.prefs.clone() {
                        snap.prefs = Some(Arc::new(p));
                        profiles_due = true;
                        changed = true;
                    }
                    if let Some(h) = n.health.clone() {
                        snap.health = health_list(h);
                        changed = true;
                    }
                    if let Some(s) = n.suggested_exit_node.clone() {
                        snap.suggested_exit_node = Some(s).filter(|s| !s.is_empty());
                        changed = true;
                    }
                    if let Some(cv) = n.client_version.clone() {
                        snap.client_version = Some(cv);
                        changed = true;
                    }
                    if let Some(o) = n.outgoing_files.clone() {
                        snap.outgoing = Arc::new(o);
                        changed = true;
                    }
                    if let Some(i) = n.incoming_files.clone() {
                        snap.incoming = Arc::new(i);
                        changed = true;
                    }
                    if let Some(st) = n.initial_status {
                        snap.state = st.state();
                        snap.status = Some(Arc::new(*st));
                        changed = true;
                    }
                    if n.login_finished.is_some() {
                        profiles_due = true;
                        let _ = events.send(BusEvent::LoginFinished);
                    }
                    if n.files_waiting.is_some() {
                        let _ = events.send(BusEvent::FilesWaiting);
                    }
                    if let Some(u) = n.browse_to_url.clone().filter(|u| !u.is_empty()) {
                        let _ = events.send(BusEvent::BrowseToUrl(u));
                    }
                    if let Some(m) = n.err_message.clone().filter(|m| !m.is_empty()) {
                        let _ = events.send(BusEvent::ErrMessage(m));
                    }
                    if affects && debounce.is_none() {
                        debounce = Some(Instant::now() + Duration::from_millis(200));
                    }
                    if changed {
                        publish(&tx, &mut snap);
                    }
                }
                _ = tokio::time::sleep_until(deadline), if debounce.is_some() => {
                    debounce = None;
                    if let Err(e) = refresh_status(&client, &mut snap).await {
                        snap.daemon = daemon_error(&e);
                        publish(&tx, &mut snap);
                        break;
                    }
                    if profiles_due {
                        profiles_due = false;
                        refresh_profiles(&client, &mut snap).await;
                    }
                    publish(&tx, &mut snap);
                }
                _ = tick.tick() => {
                    if refresh_status(&client, &mut snap).await.is_ok() {
                        publish(&tx, &mut snap);
                    }
                }
                c = cmds.recv() => match c {
                    Some(Cmd::Refresh) => {
                        if let Err(e) = full_refresh(&client, &mut snap).await {
                            snap.daemon = daemon_error(&e);
                        }
                        publish(&tx, &mut snap);
                    }
                    Some(Cmd::SetInterval(d)) => {
                        interval = d;
                        tick = tokio::time::interval_at(Instant::now() + interval, interval);
                        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                    }
                    None => return,
                },
            }
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}
