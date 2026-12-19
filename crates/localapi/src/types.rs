//! Serde models for the subset of tailscaled's JSON the app uses.
//!
//! Go encodes nil slices and maps as `null`, so every collection goes through
//! [`nd`] (null → default). Unknown fields are ignored, which keeps the client
//! working across tailscaled releases.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use serde::de::{Deserializer, IgnoredAny};
use serde::{Deserialize, Serialize};

/// Deserialize `null` as `T::default()`.
fn nd<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

/// Deserialize a Go `time.Time`, mapping the zero time to `None`.
fn go_time<'de, D>(d: D) -> Result<Option<DateTime<Utc>>, D::Error>
where
    D: Deserializer<'de>,
{
    let s: Option<String> = Option::deserialize(d)?;
    Ok(s.and_then(|s| s.parse::<DateTime<Utc>>().ok())
        .filter(|t| t.timestamp() > 0))
}

/// The backend state machine of tailscaled (`ipn.State`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum BackendState {
    #[default]
    NoState,
    InUseOtherUser,
    NeedsLogin,
    NeedsMachineAuth,
    Stopped,
    Starting,
    Running,
}

impl BackendState {
    pub fn from_i64(v: i64) -> Self {
        match v {
            1 => Self::InUseOtherUser,
            2 => Self::NeedsLogin,
            3 => Self::NeedsMachineAuth,
            4 => Self::Stopped,
            5 => Self::Starting,
            6 => Self::Running,
            _ => Self::NoState,
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "InUseOtherUser" => Self::InUseOtherUser,
            "NeedsLogin" => Self::NeedsLogin,
            "NeedsMachineAuth" => Self::NeedsMachineAuth,
            "Stopped" => Self::Stopped,
            "Starting" => Self::Starting,
            "Running" => Self::Running,
            _ => Self::NoState,
        }
    }

    /// Whether the tunnel is (or is coming) up.
    pub fn is_up(self) -> bool {
        matches!(self, Self::Running | Self::Starting)
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::NoState => "Unknown",
            Self::InUseOtherUser => "In use by another user",
            Self::NeedsLogin => "Logged out",
            Self::NeedsMachineAuth => "Waiting for admin approval",
            Self::Stopped => "Disconnected",
            Self::Starting => "Connecting…",
            Self::Running => "Connected",
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Status {
    #[serde(rename = "Version", default, deserialize_with = "nd")]
    pub version: String,
    #[serde(rename = "TUN", default)]
    pub tun: bool,
    #[serde(rename = "BackendState", default, deserialize_with = "nd")]
    pub backend_state: String,
    #[serde(rename = "HaveNodeKey", default)]
    pub have_node_key: bool,
    #[serde(rename = "AuthURL", default, deserialize_with = "nd")]
    pub auth_url: String,
    #[serde(rename = "TailscaleIPs", default, deserialize_with = "nd")]
    pub tailscale_ips: Vec<String>,
    #[serde(rename = "Self", default)]
    pub self_node: Option<PeerStatus>,
    #[serde(rename = "ExitNodeStatus", default)]
    pub exit_node_status: Option<ExitNodeStatus>,
    #[serde(rename = "Health", default, deserialize_with = "nd")]
    pub health: Vec<String>,
    #[serde(rename = "MagicDNSSuffix", default, deserialize_with = "nd")]
    pub magic_dns_suffix: String,
    #[serde(rename = "CurrentTailnet", default)]
    pub current_tailnet: Option<TailnetStatus>,
    #[serde(rename = "CertDomains", default, deserialize_with = "nd")]
    pub cert_domains: Vec<String>,
    #[serde(rename = "Peer", default, deserialize_with = "nd")]
    pub peer: HashMap<String, PeerStatus>,
    #[serde(rename = "User", default, deserialize_with = "nd")]
    pub user: HashMap<String, UserProfile>,
    #[serde(rename = "ClientVersion", default)]
    pub client_version: Option<ClientVersion>,
}

impl Status {
    pub fn state(&self) -> BackendState {
        BackendState::parse(&self.backend_state)
    }

    /// Devices sorted for display: online first, then by name. Hidden
    /// infrastructure nodes and Mullvad exit nodes are skipped.
    pub fn sorted_peers(&self) -> Vec<&PeerStatus> {
        let mut v: Vec<&PeerStatus> = self.peer.values().filter(|p| p.is_device()).collect();
        v.sort_by(|a, b| {
            b.online
                .cmp(&a.online)
                .then_with(|| a.display_name().to_lowercase().cmp(&b.display_name().to_lowercase()))
        });
        v
    }

    pub fn peer_by_id(&self, id: &str) -> Option<&PeerStatus> {
        self.peer.values().find(|p| p.id == id)
    }

    pub fn user_of(&self, p: &PeerStatus) -> Option<&UserProfile> {
        self.user.get(&p.user_id.to_string())
    }

    pub fn current_exit_node(&self) -> Option<&PeerStatus> {
        self.peer.values().find(|p| p.exit_node)
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct TailnetStatus {
    #[serde(rename = "Name", default, deserialize_with = "nd")]
    pub name: String,
    #[serde(rename = "MagicDNSSuffix", default, deserialize_with = "nd")]
    pub magic_dns_suffix: String,
    #[serde(rename = "MagicDNSEnabled", default)]
    pub magic_dns_enabled: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ExitNodeStatus {
    #[serde(rename = "ID", default, deserialize_with = "nd")]
    pub id: String,
    #[serde(rename = "Online", default)]
    pub online: bool,
    #[serde(rename = "TailscaleIPs", default, deserialize_with = "nd")]
    pub tailscale_ips: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct Location {
    #[serde(rename = "Country", default, deserialize_with = "nd")]
    pub country: String,
    #[serde(rename = "CountryCode", default, deserialize_with = "nd")]
    pub country_code: String,
    #[serde(rename = "City", default, deserialize_with = "nd")]
    pub city: String,
    #[serde(rename = "Priority", default)]
    pub priority: i64,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PeerStatus {
    #[serde(rename = "ID", default, deserialize_with = "nd")]
    pub id: String,
    #[serde(rename = "PublicKey", default, deserialize_with = "nd")]
    pub public_key: String,
    #[serde(rename = "HostName", default, deserialize_with = "nd")]
    pub host_name: String,
    #[serde(rename = "DNSName", default, deserialize_with = "nd")]
    pub dns_name: String,
    #[serde(rename = "OS", default, deserialize_with = "nd")]
    pub os: String,
    #[serde(rename = "UserID", default)]
    pub user_id: i64,
    #[serde(rename = "TailscaleIPs", default, deserialize_with = "nd")]
    pub tailscale_ips: Vec<String>,
    #[serde(rename = "AllowedIPs", default, deserialize_with = "nd")]
    pub allowed_ips: Vec<String>,
    #[serde(rename = "Tags", default, deserialize_with = "nd")]
    pub tags: Vec<String>,
    #[serde(rename = "PrimaryRoutes", default, deserialize_with = "nd")]
    pub primary_routes: Vec<String>,
    #[serde(rename = "Addrs", default, deserialize_with = "nd")]
    pub addrs: Vec<String>,
    #[serde(rename = "CurAddr", default, deserialize_with = "nd")]
    pub cur_addr: String,
    #[serde(rename = "Relay", default, deserialize_with = "nd")]
    pub relay: String,
    #[serde(rename = "PeerRelay", default, deserialize_with = "nd")]
    pub peer_relay: String,
    #[serde(rename = "RxBytes", default)]
    pub rx_bytes: i64,
    #[serde(rename = "TxBytes", default)]
    pub tx_bytes: i64,
    #[serde(rename = "Created", default, deserialize_with = "go_time")]
    pub created: Option<DateTime<Utc>>,
    #[serde(rename = "LastWrite", default, deserialize_with = "go_time")]
    pub last_write: Option<DateTime<Utc>>,
    #[serde(rename = "LastSeen", default, deserialize_with = "go_time")]
    pub last_seen: Option<DateTime<Utc>>,
    #[serde(rename = "LastHandshake", default, deserialize_with = "go_time")]
    pub last_handshake: Option<DateTime<Utc>>,
    #[serde(rename = "Online", default)]
    pub online: bool,
    #[serde(rename = "ExitNode", default)]
    pub exit_node: bool,
    #[serde(rename = "ExitNodeOption", default)]
    pub exit_node_option: bool,
    #[serde(rename = "Active", default)]
    pub active: bool,
    #[serde(rename = "TaildropTarget", default)]
    pub taildrop_target: i64,
    #[serde(rename = "NoFileSharingReason", default, deserialize_with = "nd")]
    pub no_file_sharing_reason: String,
    #[serde(rename = "ShareeNode", default)]
    pub sharee_node: bool,
    #[serde(rename = "Expired", default)]
    pub expired: bool,
    #[serde(rename = "KeyExpiry", default, deserialize_with = "go_time")]
    pub key_expiry: Option<DateTime<Utc>>,
    #[serde(rename = "Location", default)]
    pub location: Option<Location>,
    #[serde(rename = "sshHostKeys", default, deserialize_with = "nd")]
    pub ssh_host_keys: Vec<String>,
}

impl PeerStatus {
    /// Short machine name: the first label of the MagicDNS name, falling
    /// back to the OS hostname.
    pub fn display_name(&self) -> &str {
        let first = self.dns_name.split('.').next().unwrap_or("");
        if first.is_empty() { &self.host_name } else { first }
    }

    /// MagicDNS name without the trailing dot.
    pub fn fqdn(&self) -> &str {
        self.dns_name.trim_end_matches('.')
    }

    pub fn ipv4(&self) -> Option<&str> {
        self.tailscale_ips.iter().map(String::as_str).find(|ip| !ip.contains(':'))
    }

    pub fn ipv6(&self) -> Option<&str> {
        self.tailscale_ips.iter().map(String::as_str).find(|ip| ip.contains(':'))
    }

    /// Nodes Tailscale itself creates that users should not see in lists.
    pub fn is_hidden(&self) -> bool {
        self.host_name == "funnel-ingress-node" || self.tailscale_ips.is_empty() && self.dns_name.is_empty()
    }

    /// Whether this peer belongs in device lists: not hidden, and not a
    /// Mullvad exit node (those only appear in exit node pickers).
    pub fn is_device(&self) -> bool {
        !self.is_hidden() && !self.is_mullvad()
    }

    pub fn is_mullvad(&self) -> bool {
        self.location.is_some() && self.dns_name.contains(".mullvad.ts.net")
    }

    /// Whether Taildrop can deliver files to this peer right now.
    pub fn can_receive_files(&self) -> bool {
        self.taildrop_target == 1
    }

    /// Subnet routes advertised by this peer (excluding its own addresses
    /// and the exit-node default routes).
    pub fn subnet_routes(&self) -> Vec<&str> {
        self.primary_routes
            .iter()
            .map(String::as_str)
            .filter(|r| !r.ends_with("/0"))
            .collect()
    }

    /// "direct 1.2.3.4:41641", "relay \"sea\"", "peer-relay …", or "".
    pub fn connection_summary(&self) -> String {
        if !self.cur_addr.is_empty() {
            format!("Direct ({})", self.cur_addr)
        } else if !self.peer_relay.is_empty() {
            format!("Peer relay ({})", self.peer_relay)
        } else if !self.relay.is_empty() && self.online {
            format!("Relayed via DERP ({})", self.relay)
        } else {
            String::new()
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct UserProfile {
    #[serde(rename = "ID", default)]
    pub id: i64,
    #[serde(rename = "LoginName", default, deserialize_with = "nd")]
    pub login_name: String,
    #[serde(rename = "DisplayName", default, deserialize_with = "nd")]
    pub display_name: String,
    #[serde(rename = "ProfilePicURL", default, deserialize_with = "nd")]
    pub profile_pic_url: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ClientVersion {
    #[serde(rename = "RunningLatest", default)]
    pub running_latest: bool,
    #[serde(rename = "LatestVersion", default, deserialize_with = "nd")]
    pub latest_version: String,
    #[serde(rename = "UrgentSecurityUpdate", default)]
    pub urgent_security_update: bool,
    #[serde(rename = "Notify", default)]
    pub notify: bool,
    #[serde(rename = "NotifyURL", default, deserialize_with = "nd")]
    pub notify_url: String,
    #[serde(rename = "NotifyText", default, deserialize_with = "nd")]
    pub notify_text: String,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct AutoUpdatePrefs {
    #[serde(rename = "Check", default)]
    pub check: bool,
    #[serde(rename = "Apply", default)]
    pub apply: Option<bool>,
}

/// `ipn.Prefs`, as returned by GET /prefs.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Prefs {
    #[serde(rename = "ControlURL", default, deserialize_with = "nd")]
    pub control_url: String,
    #[serde(rename = "RouteAll", default)]
    pub route_all: bool,
    #[serde(rename = "ExitNodeID", default, deserialize_with = "nd")]
    pub exit_node_id: String,
    #[serde(rename = "ExitNodeIP", default, deserialize_with = "nd")]
    pub exit_node_ip: String,
    #[serde(rename = "AutoExitNode", default, deserialize_with = "nd")]
    pub auto_exit_node: String,
    #[serde(rename = "InternalExitNodePrior", default, deserialize_with = "nd")]
    pub internal_exit_node_prior: String,
    #[serde(rename = "ExitNodeAllowLANAccess", default)]
    pub exit_node_allow_lan_access: bool,
    #[serde(rename = "CorpDNS", default)]
    pub corp_dns: bool,
    #[serde(rename = "RunSSH", default)]
    pub run_ssh: bool,
    #[serde(rename = "RunWebClient", default)]
    pub run_web_client: bool,
    #[serde(rename = "WantRunning", default)]
    pub want_running: bool,
    #[serde(rename = "LoggedOut", default)]
    pub logged_out: bool,
    #[serde(rename = "ShieldsUp", default)]
    pub shields_up: bool,
    #[serde(rename = "AdvertiseTags", default, deserialize_with = "nd")]
    pub advertise_tags: Vec<String>,
    #[serde(rename = "Hostname", default, deserialize_with = "nd")]
    pub hostname: String,
    #[serde(rename = "AdvertiseRoutes", default, deserialize_with = "nd")]
    pub advertise_routes: Vec<String>,
    #[serde(rename = "NoSNAT", default)]
    pub no_snat: bool,
    #[serde(rename = "NoStatefulFiltering", default)]
    pub no_stateful_filtering: Option<bool>,
    #[serde(rename = "NetfilterMode", default)]
    pub netfilter_mode: i64,
    #[serde(rename = "OperatorUser", default, deserialize_with = "nd")]
    pub operator_user: String,
    #[serde(rename = "ProfileName", default, deserialize_with = "nd")]
    pub profile_name: String,
    #[serde(rename = "AutoUpdate", default)]
    pub auto_update: AutoUpdatePrefs,
    #[serde(rename = "PostureChecking", default)]
    pub posture_checking: bool,
    #[serde(rename = "RelayServerPort", default)]
    pub relay_server_port: Option<u16>,
}

impl Prefs {
    pub fn advertises_exit_node(&self) -> bool {
        self.advertise_routes.iter().any(|r| r == "0.0.0.0/0")
            && self.advertise_routes.iter().any(|r| r == "::/0")
    }

    /// Advertised subnet routes, without the exit-node default routes.
    pub fn subnet_routes(&self) -> Vec<String> {
        self.advertise_routes.iter().filter(|r| !r.ends_with("/0")).cloned().collect()
    }

    pub fn using_auto_exit_node(&self) -> bool {
        !self.auto_exit_node.is_empty()
    }

    pub fn has_exit_node(&self) -> bool {
        !self.exit_node_id.is_empty() || !self.exit_node_ip.is_empty() || self.using_auto_exit_node()
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct NetworkProfile {
    #[serde(rename = "MagicDNSName", default, deserialize_with = "nd")]
    pub magic_dns_name: String,
    #[serde(rename = "DomainName", default, deserialize_with = "nd")]
    pub domain_name: String,
    #[serde(rename = "DisplayName", default, deserialize_with = "nd")]
    pub display_name: String,
}

/// `ipn.LoginProfile`: one account/tailnet the device can switch between.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct LoginProfile {
    #[serde(rename = "ID", default, deserialize_with = "nd")]
    pub id: String,
    #[serde(rename = "Name", default, deserialize_with = "nd")]
    pub name: String,
    #[serde(rename = "NetworkProfile", default)]
    pub network_profile: NetworkProfile,
    #[serde(rename = "UserProfile", default)]
    pub user_profile: UserProfile,
    #[serde(rename = "NodeID", default, deserialize_with = "nd")]
    pub node_id: String,
    #[serde(rename = "ControlURL", default, deserialize_with = "nd")]
    pub control_url: String,
}

impl LoginProfile {
    /// Tailnet label, e.g. "example.com" or "user.github".
    pub fn tailnet(&self) -> &str {
        let np = &self.network_profile;
        if !np.display_name.is_empty() {
            &np.display_name
        } else if !np.domain_name.is_empty() {
            &np.domain_name
        } else {
            &np.magic_dns_name
        }
    }

    pub fn account(&self) -> &str {
        if !self.user_profile.login_name.is_empty() {
            &self.user_profile.login_name
        } else {
            &self.name
        }
    }

    pub fn is_empty(&self) -> bool {
        self.id.is_empty() || (self.node_id.is_empty() && self.user_profile.login_name.is_empty())
    }

    pub fn uses_custom_control(&self) -> bool {
        !self.control_url.is_empty()
            && self.control_url != "https://controlplane.tailscale.com"
            && self.control_url != "https://login.tailscale.com"
    }
}

/// Minimal `tailcfg.Node` used by /file-targets.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Node {
    #[serde(rename = "StableID", default, deserialize_with = "nd")]
    pub stable_id: String,
    #[serde(rename = "Name", default, deserialize_with = "nd")]
    pub name: String,
    #[serde(rename = "ComputedName", default, deserialize_with = "nd")]
    pub computed_name: String,
    #[serde(rename = "Online", default)]
    pub online: Option<bool>,
    #[serde(rename = "Addresses", default, deserialize_with = "nd")]
    pub addresses: Vec<String>,
    #[serde(rename = "Hostinfo", default)]
    pub hostinfo: Option<HostInfo>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct HostInfo {
    #[serde(rename = "Hostname", default, deserialize_with = "nd")]
    pub hostname: String,
    #[serde(rename = "OS", default, deserialize_with = "nd")]
    pub os: String,
}

impl Node {
    pub fn display_name(&self) -> String {
        if !self.computed_name.is_empty() {
            return self.computed_name.clone();
        }
        let first = self.name.split('.').next().unwrap_or("");
        if !first.is_empty() {
            return first.to_string();
        }
        self.hostinfo.as_ref().map(|h| h.hostname.clone()).unwrap_or_default()
    }

    pub fn os(&self) -> &str {
        self.hostinfo.as_ref().map(|h| h.os.as_str()).unwrap_or("")
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct FileTarget {
    #[serde(rename = "Node", default)]
    pub node: Node,
    #[serde(rename = "PeerAPIURL", default, deserialize_with = "nd")]
    pub peer_api_url: String,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct WaitingFile {
    #[serde(rename = "Name", default, deserialize_with = "nd")]
    pub name: String,
    #[serde(rename = "Size", default)]
    pub size: i64,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PingResult {
    #[serde(rename = "IP", default, deserialize_with = "nd")]
    pub ip: String,
    #[serde(rename = "NodeIP", default, deserialize_with = "nd")]
    pub node_ip: String,
    #[serde(rename = "NodeName", default, deserialize_with = "nd")]
    pub node_name: String,
    #[serde(rename = "Err", default, deserialize_with = "nd")]
    pub err: String,
    #[serde(rename = "LatencySeconds", default)]
    pub latency_seconds: f64,
    #[serde(rename = "Endpoint", default, deserialize_with = "nd")]
    pub endpoint: String,
    #[serde(rename = "PeerRelay", default, deserialize_with = "nd")]
    pub peer_relay: String,
    #[serde(rename = "DERPRegionID", default)]
    pub derp_region_id: i64,
    #[serde(rename = "DERPRegionCode", default, deserialize_with = "nd")]
    pub derp_region_code: String,
}

impl PingResult {
    pub fn describe(&self) -> String {
        if !self.err.is_empty() {
            return self.err.clone();
        }
        let ms = self.latency_seconds * 1000.0;
        let via = if !self.endpoint.is_empty() {
            format!("direct via {}", self.endpoint)
        } else if !self.peer_relay.is_empty() {
            format!("via peer relay {}", self.peer_relay)
        } else if !self.derp_region_code.is_empty() {
            format!("via DERP({})", self.derp_region_code)
        } else {
            "".into()
        };
        format!("{ms:.1} ms {via}").trim().to_string()
    }

    pub fn is_direct(&self) -> bool {
        !self.endpoint.is_empty()
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ExitNodeSuggestion {
    #[serde(rename = "ID", default, deserialize_with = "nd")]
    pub id: String,
    #[serde(rename = "Name", default, deserialize_with = "nd")]
    pub name: String,
    #[serde(rename = "Location", default)]
    pub location: Option<Location>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PartialFile {
    #[serde(rename = "Name", default, deserialize_with = "nd")]
    pub name: String,
    #[serde(rename = "DeclaredSize", default)]
    pub declared_size: i64,
    #[serde(rename = "Received", default)]
    pub received: i64,
    #[serde(rename = "Done", default)]
    pub done: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct OutgoingFile {
    #[serde(rename = "ID", default, deserialize_with = "nd")]
    pub id: String,
    #[serde(rename = "PeerID", default, deserialize_with = "nd")]
    pub peer_id: String,
    #[serde(rename = "Name", default, deserialize_with = "nd")]
    pub name: String,
    #[serde(rename = "DeclaredSize", default)]
    pub declared_size: i64,
    #[serde(rename = "Sent", default)]
    pub sent: i64,
    #[serde(rename = "Finished", default)]
    pub finished: bool,
    #[serde(rename = "Succeeded", default)]
    pub succeeded: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct UnhealthyState {
    #[serde(rename = "WarnableCode", default, deserialize_with = "nd")]
    pub code: String,
    #[serde(rename = "Severity", default, deserialize_with = "nd")]
    pub severity: String,
    #[serde(rename = "Title", default, deserialize_with = "nd")]
    pub title: String,
    #[serde(rename = "Text", default, deserialize_with = "nd")]
    pub text: String,
    #[serde(rename = "ImpactsConnectivity", default)]
    pub impacts_connectivity: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct HealthState {
    #[serde(rename = "Warnings", default, deserialize_with = "nd")]
    pub warnings: HashMap<String, UnhealthyState>,
}

/// One message from the IPN notification bus (`ipn.Notify`).
#[derive(Debug, Default, Deserialize)]
pub struct Notify {
    #[serde(rename = "Version", default)]
    pub version: Option<String>,
    #[serde(rename = "ErrMessage", default)]
    pub err_message: Option<String>,
    #[serde(rename = "LoginFinished", default)]
    pub login_finished: Option<IgnoredAny>,
    #[serde(rename = "State", default)]
    pub state: Option<i64>,
    #[serde(rename = "Prefs", default)]
    pub prefs: Option<Prefs>,
    #[serde(rename = "SelfChange", default)]
    pub self_change: Option<IgnoredAny>,
    #[serde(rename = "InitialStatus", default)]
    pub initial_status: Option<Box<Status>>,
    #[serde(rename = "PeerChangedPatch", default)]
    pub peer_changed_patch: Option<IgnoredAny>,
    #[serde(rename = "PeersChanged", default)]
    pub peers_changed: Option<IgnoredAny>,
    #[serde(rename = "PeersRemoved", default)]
    pub peers_removed: Option<IgnoredAny>,
    #[serde(rename = "NetMap", default)]
    pub net_map: Option<IgnoredAny>,
    #[serde(rename = "BrowseToURL", default)]
    pub browse_to_url: Option<String>,
    #[serde(rename = "FilesWaiting", default)]
    pub files_waiting: Option<IgnoredAny>,
    #[serde(rename = "IncomingFiles", default)]
    pub incoming_files: Option<Vec<PartialFile>>,
    #[serde(rename = "OutgoingFiles", default)]
    pub outgoing_files: Option<Vec<OutgoingFile>>,
    #[serde(rename = "Health", default)]
    pub health: Option<HealthState>,
    #[serde(rename = "SuggestedExitNode", default)]
    pub suggested_exit_node: Option<String>,
    #[serde(rename = "ClientVersion", default)]
    pub client_version: Option<ClientVersion>,
    #[serde(rename = "Engine", default)]
    pub engine: Option<IgnoredAny>,
}

impl Notify {
    pub fn backend_state(&self) -> Option<BackendState> {
        self.state.map(BackendState::from_i64)
    }

    /// Whether this message implies the peer list / self node changed and a
    /// fresh status should be fetched.
    pub fn affects_status(&self) -> bool {
        self.state.is_some()
            || self.prefs.is_some()
            || self.self_change.is_some()
            || self.peer_changed_patch.is_some()
            || self.peers_changed.is_some()
            || self.peers_removed.is_some()
            || self.net_map.is_some()
            || self.login_finished.is_some()
    }
}

/// Bits for `watch-ipn-bus?mask=` (`ipn.NotifyWatchOpt`).
pub mod watch_opt {
    pub const ENGINE_UPDATES: u64 = 1 << 0;
    pub const INITIAL_STATE: u64 = 1 << 1;
    pub const INITIAL_PREFS: u64 = 1 << 2;
    pub const INITIAL_OUTGOING_FILES: u64 = 1 << 6;
    pub const INITIAL_HEALTH_STATE: u64 = 1 << 7;
    pub const INITIAL_SUGGESTED_EXIT_NODE: u64 = 1 << 10;
    pub const INITIAL_CLIENT_VERSION: u64 = 1 << 11;
    pub const PEER_CHANGES: u64 = 1 << 12;
    pub const INITIAL_STATUS: u64 = 1 << 14;
    pub const PEER_PATCHES: u64 = 1 << 15;

    /// What the GUI and tray subscribe to on current tailscaled releases.
    pub const DEFAULT: u64 = INITIAL_STATE
        | INITIAL_PREFS
        | INITIAL_HEALTH_STATE
        | INITIAL_SUGGESTED_EXIT_NODE
        | INITIAL_CLIENT_VERSION
        | INITIAL_OUTGOING_FILES
        | PEER_CHANGES
        | PEER_PATCHES;

    /// Conservative mask accepted by every tailscaled since 1.40.
    pub const COMPAT: u64 = INITIAL_STATE | INITIAL_PREFS;
}
