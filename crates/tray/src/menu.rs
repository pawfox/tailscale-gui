//! The StatusNotifierItem: icon, tooltip and context menu.

use ksni::menu::{CheckmarkItem, RadioGroup, RadioItem, StandardItem, SubMenu};
use ksni::{Category, MenuItem, Status, ToolTip};
use ts_localapi::{BackendState, PeerStatus};
use tsg_desktop::format;
use tsg_desktop::watcher::Daemon;

use crate::{Cmd, TrayState};

/// DBusMenu treats `_` as a mnemonic marker; escape literal underscores.
fn esc(s: &str) -> String {
    s.replace('_', "__")
}

fn item(label: impl AsRef<str>, icon: &str, cmd: Option<Cmd>) -> MenuItem<TrayState> {
    let enabled = cmd.is_some();
    StandardItem {
        label: esc(label.as_ref()),
        icon_name: icon.into(),
        enabled,
        activate: Box::new(move |t: &mut TrayState| {
            if let Some(c) = &cmd {
                let _ = t.tx.send(c.clone());
            }
        }),
        ..Default::default()
    }
    .into()
}

fn check(label: impl AsRef<str>, checked: bool, enabled: bool, f: impl Fn(bool) -> Cmd + Send + 'static) -> MenuItem<TrayState> {
    CheckmarkItem {
        label: esc(label.as_ref()),
        checked,
        enabled,
        activate: Box::new(move |t: &mut TrayState| {
            let _ = t.tx.send(f(!checked));
        }),
        ..Default::default()
    }
    .into()
}

fn submenu(label: impl AsRef<str>, icon: &str, items: Vec<MenuItem<TrayState>>) -> MenuItem<TrayState> {
    SubMenu { label: esc(label.as_ref()), icon_name: icon.into(), enabled: !items.is_empty(), submenu: items, ..Default::default() }
        .into()
}

impl TrayState {
    fn running(&self) -> bool {
        self.snap.daemon == Daemon::Running && self.snap.state == BackendState::Running
    }

    fn writable(&self) -> bool {
        self.snap.can_write != Some(false)
    }

    fn peer_menu(&self, p: &PeerStatus) -> MenuItem<TrayState> {
        let mut items = Vec::new();
        if let Some(ip) = p.ipv4() {
            items.push(item(format!("Copy {ip}"), "edit-copy", Some(Cmd::Copy(ip.to_string()))));
        }
        if let Some(ip) = p.ipv6() {
            items.push(item("Copy IPv6 address", "edit-copy", Some(Cmd::Copy(ip.to_string()))));
        }
        if !p.dns_name.is_empty() {
            items.push(item(format!("Copy {}", p.fqdn()), "edit-copy", Some(Cmd::Copy(p.fqdn().to_string()))));
        }
        if p.can_receive_files() && self.writable() {
            items.push(MenuItem::Separator);
            items.push(item("Send files…", "document-send", Some(Cmd::SendFiles(Some(p.id.clone())))));
        }
        if p.exit_node_option && self.writable() {
            if p.exit_node {
                items.push(item("Stop using as exit node", "network-disconnect", Some(Cmd::ExitNode(None))));
            } else {
                items.push(item("Use as exit node", "network-vpn", Some(Cmd::ExitNode(Some(p.id.clone())))));
            }
        }
        let mut label = p.display_name().to_string();
        if !p.online {
            if let Some(t) = p.last_seen {
                label = format!("{label} (seen {})", format::relative(t));
            }
        } else if p.exit_node {
            label = format!("{label} (exit node)");
        }
        submenu(label, format::os_icon(&p.os), items)
    }

    fn exit_node_menu(&self) -> Option<MenuItem<TrayState>> {
        let st = self.snap.status.as_ref()?;
        let prefs = self.snap.prefs.as_ref()?;
        let mut nodes: Vec<&PeerStatus> = st.peer.values().filter(|p| p.exit_node_option).collect();
        nodes.sort_by(|a, b| b.online.cmp(&a.online).then(a.display_name().cmp(b.display_name())));
        let (mullvad, own): (Vec<&PeerStatus>, Vec<&PeerStatus>) = nodes.into_iter().partition(|p| p.is_mullvad());
        let writable = self.writable();

        let suggested = self
            .snap
            .suggested_exit_node
            .as_ref()
            .and_then(|id| st.peer_by_id(id))
            .map(|p| p.display_name().to_string());
        let mut options = vec![
            RadioItem { label: "None".into(), enabled: writable, ..Default::default() },
            RadioItem {
                label: esc(&match &suggested {
                    Some(s) => format!("Automatic (best: {s})"),
                    None => "Automatic (best available)".into(),
                }),
                enabled: writable && (!own.is_empty() || !mullvad.is_empty()),
                ..Default::default()
            },
        ];
        let mut ids: Vec<Option<String>> = vec![None, Some("auto".into())];
        let mut selected = if prefs.using_auto_exit_node() {
            1
        } else if prefs.has_exit_node() {
            usize::MAX
        } else {
            0
        };
        for p in &own {
            if prefs.exit_node_id == p.id && !prefs.using_auto_exit_node() {
                selected = options.len();
            }
            let mut label = p.display_name().to_string();
            if !p.online {
                label.push_str(" (offline)");
            }
            options.push(RadioItem { label: esc(&label), enabled: writable && p.online, ..Default::default() });
            ids.push(Some(p.id.clone()));
        }
        let mut items: Vec<MenuItem<TrayState>> = vec![
            RadioGroup {
                selected,
                select: Box::new(move |t: &mut TrayState, idx: usize| {
                    let cmd = match ids.get(idx) {
                        Some(None) => Cmd::ExitNode(None),
                        Some(Some(id)) if id == "auto" => Cmd::AutoExitNode,
                        Some(Some(id)) => Cmd::ExitNode(Some(id.clone())),
                        None => return,
                    };
                    let _ = t.tx.send(cmd);
                }),
                options,
            }
            .into(),
        ];
        if !mullvad.is_empty() {
            let mut by_country: std::collections::BTreeMap<String, Vec<&PeerStatus>> = Default::default();
            for p in mullvad {
                let c = p.location.as_ref().map(|l| l.country.clone()).unwrap_or_else(|| "Other".into());
                by_country.entry(c).or_default().push(p);
            }
            let countries = by_country
                .into_iter()
                .map(|(country, nodes)| {
                    let entries = nodes
                        .into_iter()
                        .map(|p| {
                            let city = p.location.as_ref().map(|l| l.city.clone()).unwrap_or_default();
                            let label = if city.is_empty() {
                                p.display_name().to_string()
                            } else {
                                format!("{city} — {}", p.display_name())
                            };
                            let id = p.id.clone();
                            check(label, p.exit_node, writable && p.online, move |on| {
                                Cmd::ExitNode(if on { Some(id.clone()) } else { None })
                            })
                        })
                        .collect();
                    submenu(country, "", entries)
                })
                .collect();
            items.push(submenu("Mullvad VPN", "network-vpn", countries));
        }
        items.push(MenuItem::Separator);
        items.push(check(
            "Allow local network access",
            prefs.exit_node_allow_lan_access,
            writable,
            Cmd::AllowLan,
        ));
        let label = match self.snap.exit_node_name() {
            Some(n) => format!("Exit node: {n}"),
            None => "Exit node".into(),
        };
        Some(submenu(label, "network-vpn", items))
    }

    fn account_menu(&self) -> Option<MenuItem<TrayState>> {
        let s = &self.snap;
        if s.profiles.is_empty() {
            let acct = s.account();
            if acct.is_empty() {
                return None;
            }
            return Some(submenu(
                format!("Account: {acct}"),
                "system-users",
                vec![item("Grant access to switch accounts…", "dialog-password", Some(Cmd::GrantOperator))],
            ));
        }
        let current = s.current_profile.as_ref().map(|p| p.id.clone()).unwrap_or_default();
        let mut profiles: Vec<_> = s.profiles.iter().collect();
        profiles.sort_by_key(|p| (p.account().to_lowercase(), p.tailnet().to_lowercase()));
        let selected = profiles.iter().position(|p| p.id == current).unwrap_or(usize::MAX);
        let ids: Vec<String> = profiles.iter().map(|p| p.id.clone()).collect();
        let options = profiles
            .iter()
            .map(|p| {
                let label = if p.tailnet().is_empty() || p.tailnet() == p.account() {
                    p.account().to_string()
                } else {
                    format!("{} — {}", p.account(), p.tailnet())
                };
                RadioItem { label: esc(&label), ..Default::default() }
            })
            .collect();
        let current_label = s
            .current_profile
            .as_ref()
            .map(|p| p.account().to_string())
            .filter(|a| !a.is_empty())
            .unwrap_or_else(|| "Account".into());
        Some(submenu(
            current_label,
            "system-users",
            vec![
                RadioGroup {
                    selected,
                    select: Box::new(move |t: &mut TrayState, idx: usize| {
                        // Only act on a real change: never switch accounts as a
                        // side effect of the menu being (re)built.
                        if let Some(id) = ids.get(idx)
                            && Some(id) != t.snap.current_profile.as_ref().map(|p| &p.id)
                        {
                            let _ = t.tx.send(Cmd::SwitchProfile(id.clone()));
                        }
                    }),
                    options,
                }
                .into(),
                MenuItem::Separator,
                item("Add another account…", "list-add-user", Some(Cmd::AddAccount)),
                item("Manage accounts…", "system-users", Some(Cmd::OpenGui("accounts"))),
                item("Log out", "system-log-out", Some(Cmd::Logout)),
            ],
        ))
    }
}

impl ksni::Tray for TrayState {
    const MENU_ON_ACTIVATE: bool = false;

    fn id(&self) -> String {
        "tailscale-gui".into()
    }

    fn title(&self) -> String {
        "Tailscale".into()
    }

    fn category(&self) -> Category {
        Category::Communications
    }

    fn status(&self) -> Status {
        Status::Active
    }

    fn icon_theme_path(&self) -> String {
        self.icons_dir.clone()
    }

    fn icon_name(&self) -> String {
        let s = &self.snap;
        let name = match (&s.daemon, s.state) {
            (Daemon::Running, BackendState::Running) if s.exit_node_name().is_some() => "tailscale-gui-exit-node",
            (Daemon::Running, BackendState::Running) => "tailscale-gui-connected",
            (Daemon::Running, BackendState::NeedsLogin | BackendState::NeedsMachineAuth) => "tailscale-gui-attention",
            (Daemon::NotRunning | Daemon::Error(_), _) => "tailscale-gui-attention",
            _ => "tailscale-gui-disconnected",
        };
        name.into()
    }

    fn tool_tip(&self) -> ToolTip {
        let s = &self.snap;
        let title = match &s.daemon {
            Daemon::NotRunning => "Tailscale: service not running".to_string(),
            Daemon::Error(_) => "Tailscale: unavailable".to_string(),
            Daemon::Unknown => "Tailscale".to_string(),
            Daemon::Running => format!("Tailscale: {}", s.state.label()),
        };
        let mut lines = Vec::new();
        if s.state == BackendState::Running {
            let ip = s
                .status
                .as_ref()
                .and_then(|st| st.self_node.as_ref())
                .and_then(|n| n.ipv4().map(str::to_string))
                .unwrap_or_default();
            lines.push(format!("{} ({ip})", s.self_name()));
            if !s.tailnet().is_empty() {
                lines.push(format!("Tailnet: {}", s.tailnet()));
            }
            if let Some(x) = s.exit_node_name() {
                lines.push(format!("Exit node: {x}"));
            }
            if let Some(st) = &s.status {
                let online = st.peer.values().filter(|p| p.online && p.is_device()).count();
                lines.push(format!("{online} devices online"));
            }
        }
        if self.waiting_files > 0 {
            lines.push(format!("{} received files waiting", self.waiting_files));
        }
        ToolTip { title, description: lines.join("\n"), icon_name: self.icon_name(), icon_pixmap: vec![] }
    }

    fn activate(&mut self, _x: i32, _y: i32) {
        let _ = self.tx.send(Cmd::OpenGui(""));
    }

    fn secondary_activate(&mut self, _x: i32, _y: i32) {
        // Middle click toggles the connection.
        if self.snap.daemon == Daemon::Running && self.writable() {
            let _ = self.tx.send(Cmd::SetRunning(!self.snap.state.is_up()));
        }
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let s = &self.snap;
        let mut m: Vec<MenuItem<Self>> = Vec::new();

        match &s.daemon {
            Daemon::NotRunning => {
                m.push(item("Tailscale service is not running", "dialog-warning", None));
                if tsg_desktop::system::tailscaled_installed() {
                    m.push(item("Start Tailscale service…", "media-playback-start", Some(Cmd::StartDaemon)));
                } else {
                    m.push(item(
                        "Install Tailscale…",
                        "download",
                        Some(Cmd::OpenUrl("https://tailscale.com/download/linux".into())),
                    ));
                }
            }
            Daemon::Error(e) => m.push(item(format!("Error: {e}"), "dialog-error", None)),
            Daemon::Unknown => m.push(item("Connecting to Tailscale…", "", None)),
            Daemon::Running => {
                let mut header = s.state.label().to_string();
                if s.state == BackendState::Running && !s.tailnet().is_empty() {
                    header = format!("{header} — {}", s.tailnet());
                }
                m.push(item(header, "", None));
                if s.can_write == Some(false) {
                    m.push(item("Grant this user access to Tailscale…", "dialog-password", Some(Cmd::GrantOperator)));
                }
                match s.state {
                    BackendState::NeedsLogin => m.push(item("Log in…", "dialog-password", Some(Cmd::Login))),
                    BackendState::NeedsMachineAuth => {
                        m.push(item("Waiting for an admin to approve this device", "", None))
                    }
                    _ => m.push(check("Connected", s.state.is_up(), self.writable(), Cmd::SetRunning)),
                }
            }
        }

        if self.running() {
            m.push(MenuItem::Separator);
            if let Some(me) = s.status.as_ref().and_then(|st| st.self_node.as_ref()) {
                let mut items = vec![];
                for ip in &me.tailscale_ips {
                    items.push(item(format!("Copy {ip}"), "edit-copy", Some(Cmd::Copy(ip.clone()))));
                }
                if !me.dns_name.is_empty() {
                    items.push(item(format!("Copy {}", me.fqdn()), "edit-copy", Some(Cmd::Copy(me.fqdn().into()))));
                }
                let ip = me.ipv4().unwrap_or("");
                m.push(submenu(format!("This device: {} ({ip})", me.display_name()), "computer", items));
            }
            if let Some(st) = &s.status {
                let peers = st.sorted_peers();
                let online: Vec<MenuItem<Self>> =
                    peers.iter().filter(|p| p.online).take(150).map(|p| self.peer_menu(p)).collect();
                let mut devices = online;
                let offline: Vec<MenuItem<Self>> =
                    peers.iter().filter(|p| !p.online).take(150).map(|p| self.peer_menu(p)).collect();
                if self.cfg.tray_show_offline && !offline.is_empty() {
                    devices.push(MenuItem::Separator);
                    devices.push(submenu(format!("Offline ({})", offline.len()), "network-offline", offline));
                }
                let n = peers.iter().filter(|p| p.online).count();
                m.push(submenu(format!("Network devices ({n} online)"), "network-workgroup", devices));
            }
            if let Some(x) = self.exit_node_menu() {
                m.push(x);
            }
        }

        if s.daemon == Daemon::Running {
            if let Some(a) = self.account_menu() {
                m.push(a);
            }
            if self.running() && self.writable() {
                m.push(MenuItem::Separator);
                m.push(item("Send files…", "document-send", Some(Cmd::SendFiles(None))));
            }
            if self.waiting_files > 0 {
                m.push(item(
                    format!("Save {} received file(s)", self.waiting_files),
                    "document-save",
                    Some(Cmd::ReceiveNow),
                ));
            }
            m.push(item("Open received files", "folder-download", Some(Cmd::OpenReceiveDir)));

            if let Some(p) = &s.prefs {
                let w = self.writable();
                m.push(submenu(
                    "Quick settings",
                    "configure",
                    vec![
                        check("Use Tailscale DNS", p.corp_dns, w, |v| Cmd::Pref("CorpDNS", v)),
                        check("Use subnet routes", p.route_all, w, |v| Cmd::Pref("RouteAll", v)),
                        check("Block incoming connections", p.shields_up, w, |v| Cmd::Pref("ShieldsUp", v)),
                        check("Run Tailscale SSH server", p.run_ssh, w, |v| Cmd::Pref("RunSSH", v)),
                    ],
                ));
            }
        }

        m.push(MenuItem::Separator);
        m.push(item("Open Tailscale…", "io.github.pawfox.TailscaleGui", Some(Cmd::OpenGui(""))));
        let custom_control = s.prefs.as_ref().is_some_and(|p| {
            !p.control_url.is_empty() && !p.control_url.contains("tailscale.com")
        });
        if !custom_control {
            m.push(item(
                "Admin console",
                "internet-web-browser",
                Some(Cmd::OpenUrl("https://login.tailscale.com/admin/machines".into())),
            ));
        }
        m.push(item("Quit tray", "application-exit", Some(Cmd::Quit)));
        m
    }
}
