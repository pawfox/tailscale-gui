//! Conversions from tailscaled state to the rows shown by the UI.

use slint::SharedString;
use ts_localapi::{BackendState, LoginProfile, PeerStatus, Status};
use tsg_desktop::format;
use tsg_desktop::watcher::{Daemon, Snapshot};

use crate::{ExitRow, PeerRow, ProfileRow, TargetRow};

pub fn s(v: impl AsRef<str>) -> SharedString {
    SharedString::from(v.as_ref())
}

pub fn state_kind(snap: &Snapshot) -> &'static str {
    match &snap.daemon {
        Daemon::NotRunning => "nodaemon",
        Daemon::Error(_) => "error",
        Daemon::Unknown => "unknown",
        Daemon::Running => match snap.state {
            BackendState::Running => "running",
            BackendState::Starting => "starting",
            BackendState::Stopped => "stopped",
            BackendState::NeedsLogin => "login",
            BackendState::NeedsMachineAuth => "approval",
            BackendState::InUseOtherUser => "error",
            BackendState::NoState => "unknown",
        },
    }
}

pub fn state_label(snap: &Snapshot) -> String {
    match &snap.daemon {
        Daemon::NotRunning => "Tailscale service is not running".into(),
        Daemon::Error(e) => format!("Cannot reach Tailscale: {e}"),
        Daemon::Unknown => "Connecting to Tailscale…".into(),
        Daemon::Running => snap.state.label().into(),
    }
}

pub fn subtitle(snap: &Snapshot) -> String {
    let Some(st) = &snap.status else { return String::new() };
    let mut parts = Vec::new();
    if let Some(me) = &st.self_node
        && !me.display_name().is_empty()
    {
        let ip = me.ipv4().map(|i| format!(" ({i})")).unwrap_or_default();
        parts.push(format!("{}{ip}", me.display_name()));
    }
    let tn = snap.tailnet();
    if !tn.is_empty() {
        parts.push(tn);
    }
    if snap.state == BackendState::Running
        && let Some(x) = snap.exit_node_name()
    {
        parts.push(format!("exit node: {x}"));
    }
    parts.join("  ·  ")
}

fn owner(st: &Status, p: &PeerStatus) -> String {
    if !p.tags.is_empty() {
        return String::new();
    }
    st.user_of(p)
        .map(|u| if u.display_name.is_empty() { u.login_name.clone() } else { format!("{} ({})", u.display_name, u.login_name) })
        .unwrap_or_default()
}

pub fn peer_row(st: &Status, p: &PeerStatus, is_self: bool) -> PeerRow {
    let seen = if is_self || p.online {
        if p.active && !is_self { "Online, active".to_string() } else { "Online".to_string() }
    } else {
        match p.last_seen {
            Some(t) => format!("Last seen {}", format::relative(t)),
            None => "Offline".to_string(),
        }
    };
    let traffic = if is_self || (p.rx_bytes == 0 && p.tx_bytes == 0) {
        String::new()
    } else {
        format!("↓ {}   ↑ {}", format::bytes(p.rx_bytes), format::bytes(p.tx_bytes))
    };
    let connection = if is_self {
        if p.relay.is_empty() { String::new() } else { format!("Home relay (DERP): {}", p.relay) }
    } else {
        p.connection_summary()
    };
    let location = p
        .location
        .as_ref()
        .map(|l| [l.city.as_str(), l.country.as_str()].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join(", "))
        .unwrap_or_default();
    let expiry = if p.expired {
        "Expired".to_string()
    } else {
        p.key_expiry.map(|t| format!("{} ({})", format::date(t), format::relative(t))).unwrap_or_default()
    };
    let extra = if is_self { format!("version {}", st.version.split('-').next().unwrap_or(&st.version)) } else { String::new() };
    let tags = p.tags.iter().map(|t| t.trim_start_matches("tag:")).collect::<Vec<_>>().join(", ");
    PeerRow {
        id: s(&p.id),
        name: s(p.display_name()),
        dns: s(p.fqdn()),
        ipv4: s(p.ipv4().unwrap_or("")),
        ipv6: s(p.ipv6().unwrap_or("")),
        os: s(format::os_label(&p.os)),
        online: is_self || p.online,
        is_self,
        is_exit: p.exit_node,
        exit_option: p.exit_node_option,
        can_files: p.can_receive_files(),
        owner: s(owner(st, p)),
        tags: s(tags),
        connection: s(connection),
        seen: s(seen),
        traffic: s(traffic),
        routes: s(p.subnet_routes().join(", ")),
        location: s(location),
        created: s(p.created.map(format::date).unwrap_or_default()),
        expiry: s(expiry),
        extra: s(extra),
    }
}

fn matches(p: &PeerStatus, filter: &str) -> bool {
    if filter.is_empty() {
        return true;
    }
    let f = filter.to_lowercase();
    p.display_name().to_lowercase().contains(&f)
        || p.dns_name.to_lowercase().contains(&f)
        || p.os.to_lowercase().contains(&f)
        || p.tailscale_ips.iter().any(|ip| ip.contains(&f))
        || p.tags.iter().any(|t| t.to_lowercase().contains(&f))
}

/// Self first, then online peers, then offline, filtered.
pub fn peer_rows(st: &Status, filter: &str) -> Vec<PeerRow> {
    let mut rows = Vec::new();
    if let Some(me) = &st.self_node
        && matches(me, filter)
    {
        rows.push(peer_row(st, me, true));
    }
    for p in st.sorted_peers() {
        if matches(p, filter) {
            rows.push(peer_row(st, p, false));
        }
    }
    rows
}

pub fn exit_rows(snap: &Snapshot, filter: &str) -> (Vec<ExitRow>, String) {
    let (Some(st), Some(prefs)) = (&snap.status, &snap.prefs) else {
        return (vec![], "Not connected".into());
    };
    let f = filter.to_lowercase();
    let auto = prefs.using_auto_exit_node();
    let manual = !auto && prefs.has_exit_node();
    let suggested = snap.suggested_exit_node.clone().unwrap_or_default();
    let suggested_name = st.peer_by_id(&suggested).map(|p| p.display_name().to_string());
    let mut rows = vec![
        ExitRow {
            id: s(""),
            name: s("None"),
            detail: s("Use your normal internet connection"),
            online: true,
            selected: !auto && !manual,
            suggested: false,
        },
        ExitRow {
            id: s("auto"),
            name: s("Automatic"),
            detail: s(match &suggested_name {
                Some(n) => format!("Always use the best available exit node (now: {n})"),
                None => "Always use the best available exit node".into(),
            }),
            online: st.peer.values().any(|p| p.exit_node_option),
            selected: auto,
            suggested: false,
        },
    ];
    let mut nodes: Vec<&PeerStatus> = st.peer.values().filter(|p| p.exit_node_option).collect();
    nodes.sort_by(|a, b| {
        b.online
            .cmp(&a.online)
            .then(a.is_mullvad().cmp(&b.is_mullvad()))
            .then(a.display_name().to_lowercase().cmp(&b.display_name().to_lowercase()))
    });
    for p in nodes {
        let loc = p
            .location
            .as_ref()
            .map(|l| [l.city.as_str(), l.country.as_str()].iter().filter(|x| !x.is_empty()).cloned().collect::<Vec<_>>().join(", "))
            .unwrap_or_default();
        let hay = format!("{} {} {}", p.display_name(), loc, p.os).to_lowercase();
        if !f.is_empty() && !hay.contains(&f) {
            continue;
        }
        let mut detail = Vec::new();
        if !loc.is_empty() {
            detail.push(loc);
        }
        if p.is_mullvad() {
            detail.push("Mullvad".into());
        } else {
            detail.push(format::os_label(&p.os));
        }
        detail.push(if p.online { "online".into() } else { "offline".into() });
        rows.push(ExitRow {
            id: s(&p.id),
            name: s(p.display_name()),
            detail: s(detail.join("  ·  ")),
            online: p.online,
            selected: manual && (prefs.exit_node_id == p.id || p.exit_node),
            suggested: p.id == suggested,
        });
    }
    let summary = match snap.exit_node_name() {
        Some(n) if auto => format!("Exit node: automatic ({n})"),
        Some(n) => format!("Exit node: {n}"),
        None => "No exit node in use".into(),
    };
    (rows, summary)
}

pub fn profile_rows(profiles: &[LoginProfile], current: &str) -> Vec<ProfileRow> {
    let mut v: Vec<&LoginProfile> = profiles.iter().collect();
    v.sort_by_key(|p| (p.account().to_lowercase(), p.tailnet().to_lowercase()));
    v.into_iter()
        .map(|p| ProfileRow {
            id: s(&p.id),
            account: s(if p.account().is_empty() { "(not logged in)" } else { p.account() }),
            tailnet: s(p.tailnet()),
            control: s(if p.uses_custom_control() { p.control_url.as_str() } else { "" }),
            current: p.id == current,
        })
        .collect()
}

pub fn profile_label(r: &ProfileRow) -> String {
    if r.tailnet.is_empty() || r.tailnet == r.account {
        r.account.to_string()
    } else {
        format!("{} — {}", r.account, r.tailnet)
    }
}

pub fn target_rows(st: Option<&Status>, targets: &[ts_localapi::FileTarget], filter: &str) -> Vec<TargetRow> {
    let f = filter.to_lowercase();
    let mut rows: Vec<TargetRow> = targets
        .iter()
        .map(|t| {
            let peer = st.and_then(|st| st.peer_by_id(&t.node.stable_id));
            let online = peer.map(|p| p.online).or(t.node.online).unwrap_or(false);
            let name = peer.map(|p| p.display_name().to_string()).unwrap_or_else(|| t.node.display_name());
            let os = peer.map(|p| p.os.clone()).unwrap_or_else(|| t.node.os().to_string());
            let ip = peer
                .and_then(|p| p.ipv4().map(str::to_string))
                .or_else(|| t.node.addresses.first().map(|a| a.split('/').next().unwrap_or("").to_string()))
                .unwrap_or_default();
            TargetRow {
                id: s(&t.node.stable_id),
                name: s(&name),
                detail: s(format!(
                    "{}  ·  {}  ·  {}",
                    format::os_label(&os),
                    ip,
                    if online { "online" } else { "offline" }
                )),
                online,
            }
        })
        .filter(|r| f.is_empty() || r.name.to_lowercase().contains(&f) || r.detail.to_lowercase().contains(&f))
        .collect();
    rows.sort_by(|a, b| b.online.cmp(&a.online).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    rows
}
