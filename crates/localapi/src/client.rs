use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::{BodyExt, Empty, Full, combinators::BoxBody};
use hyper::body::Incoming;
use hyper::{Method, Request, Response};
use hyper_util::rt::TokioIo;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};
use tokio::io::{AsyncWrite, AsyncWriteExt};
use tokio::net::UnixStream;

use crate::error::{Error, Result};
use crate::types::*;
use crate::watch::IpnBusWatcher;

/// Request body type accepted by the client: either a buffered body or a
/// stream (used for Taildrop uploads).
pub type ReqBody = BoxBody<Bytes, std::io::Error>;

/// The Host header tailscaled expects for LocalAPI requests.
const LOCALAPI_HOST: &str = "local-tailscaled.sock";
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(20);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Characters escaped in a single URL path segment (everything except RFC
/// 3986 unreserved characters).
const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'~');

pub fn escape_segment(s: &str) -> String {
    utf8_percent_encode(s, SEGMENT).to_string()
}

/// Locate tailscaled's socket: `$TS_SOCKET`, then the standard paths.
pub fn default_socket_path() -> PathBuf {
    if let Some(p) = std::env::var_os("TS_SOCKET").filter(|p| !p.is_empty()) {
        return PathBuf::from(p);
    }
    for p in ["/var/run/tailscale/tailscaled.sock", "/run/tailscale/tailscaled.sock"] {
        if Path::new(p).exists() {
            return PathBuf::from(p);
        }
    }
    PathBuf::from("/var/run/tailscale/tailscaled.sock")
}

pub fn empty_body() -> ReqBody {
    Empty::<Bytes>::new().map_err(|never| match never {}).boxed()
}

pub fn full_body(b: impl Into<Bytes>) -> ReqBody {
    Full::new(b.into()).map_err(|never| match never {}).boxed()
}

/// A cheap-to-clone handle to tailscaled's LocalAPI. Every request opens a
/// fresh unix-socket connection, so a restarted daemon is picked up
/// transparently and no connection state can go stale.
#[derive(Clone, Debug)]
pub struct Client {
    socket: Arc<PathBuf>,
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

impl Client {
    pub fn new() -> Self {
        Self::with_socket(default_socket_path())
    }

    pub fn with_socket(path: impl Into<PathBuf>) -> Self {
        Self { socket: Arc::new(path.into()) }
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket
    }

    /// Sends a request and returns the raw response (any status).
    pub async fn send(
        &self,
        method: Method,
        path_and_query: &str,
        body: ReqBody,
        headers: &[(&str, String)],
    ) -> Result<Response<Incoming>> {
        let stream = tokio::time::timeout(CONNECT_TIMEOUT, UnixStream::connect(&*self.socket))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused => Error::NotRunning(e),
                std::io::ErrorKind::PermissionDenied => Error::AccessDenied(e.to_string()),
                _ => Error::Io(e),
            })?;
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .map_err(Error::Hyper)?;
        tokio::spawn(async move {
            if let Err(e) = conn.await {
                tracing::trace!("localapi connection ended: {e}");
            }
        });

        let mut req = Request::builder()
            .method(method)
            .uri(path_and_query)
            .header(hyper::header::HOST, LOCALAPI_HOST);
        for (k, v) in headers {
            req = req.header(*k, v);
        }
        let req = req.body(body).map_err(|e| Error::Http { status: 0, message: e.to_string() })?;
        sender.send_request(req).await.map_err(Error::Hyper)
    }

    /// Sends a buffered request, checks the status and returns the body.
    async fn call(&self, method: Method, path: &str, body: Option<Value>) -> Result<Bytes> {
        let fut = async {
            let (body, headers) = match body {
                Some(v) => (
                    full_body(serde_json::to_vec(&v)?),
                    vec![("Content-Type", "application/json".to_string())],
                ),
                None => (empty_body(), vec![]),
            };
            let resp = self.send(method, path, body, &headers).await?;
            let status = resp.status();
            let bytes = resp.into_body().collect().await.map_err(Error::Hyper)?.to_bytes();
            if !status.is_success() {
                return Err(Error::from_response(status.as_u16(), &bytes));
            }
            Ok(bytes)
        };
        tokio::time::timeout(DEFAULT_TIMEOUT, fut).await.map_err(|_| Error::Timeout)?
    }

    async fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let b = self.call(Method::GET, path, None).await?;
        Ok(serde_json::from_slice(&b)?)
    }

    // ---- status & prefs -------------------------------------------------

    pub async fn status(&self) -> Result<Status> {
        self.get_json("/localapi/v0/status").await
    }

    pub async fn status_without_peers(&self) -> Result<Status> {
        self.get_json("/localapi/v0/status?peers=false").await
    }

    pub async fn prefs(&self) -> Result<Prefs> {
        self.get_json("/localapi/v0/prefs").await
    }

    /// PATCH /prefs with a masked prefs object; returns the new prefs.
    pub async fn edit_prefs(&self, edit: &PrefsEdit) -> Result<Prefs> {
        let b = self
            .call(Method::PATCH, "/localapi/v0/prefs", Some(Value::Object(edit.0.clone())))
            .await?;
        Ok(serde_json::from_slice(&b)?)
    }

    /// Bring the connection up or down (`tailscale up`/`down` for an
    /// already-configured node).
    pub async fn set_running(&self, running: bool) -> Result<Prefs> {
        self.edit_prefs(&PrefsEdit::new().set("WantRunning", running)).await
    }

    /// Re-enable the last used exit node, or disable the current one.
    pub async fn set_use_exit_node_enabled(&self, enabled: bool) -> Result<()> {
        self.call(
            Method::POST,
            &format!("/localapi/v0/set-use-exit-node-enabled?enabled={enabled}"),
            None,
        )
        .await
        .map(drop)
    }

    pub async fn suggest_exit_node(&self) -> Result<ExitNodeSuggestion> {
        self.get_json("/localapi/v0/suggest-exit-node").await
    }

    // ---- login & accounts ----------------------------------------------

    /// POST /start with the given options (`{"UpdatePrefs": {...}, "AuthKey": "..."}`).
    pub async fn start(&self, opts: Value) -> Result<()> {
        self.call(Method::POST, "/localapi/v0/start", Some(opts)).await.map(drop)
    }

    pub async fn login_interactive(&self) -> Result<()> {
        self.call(Method::POST, "/localapi/v0/login-interactive", None).await.map(drop)
    }

    pub async fn logout(&self) -> Result<()> {
        self.call(Method::POST, "/localapi/v0/logout", None).await.map(drop)
    }

    pub async fn profiles(&self) -> Result<Vec<LoginProfile>> {
        let v: Option<Vec<LoginProfile>> = self.get_json("/localapi/v0/profiles/").await?;
        Ok(v.unwrap_or_default())
    }

    pub async fn current_profile(&self) -> Result<LoginProfile> {
        self.get_json("/localapi/v0/profiles/current").await
    }

    pub async fn switch_profile(&self, id: &str) -> Result<()> {
        self.call(Method::POST, &format!("/localapi/v0/profiles/{}", escape_segment(id)), None)
            .await
            .map(drop)
    }

    pub async fn delete_profile(&self, id: &str) -> Result<()> {
        self.call(Method::DELETE, &format!("/localapi/v0/profiles/{}", escape_segment(id)), None)
            .await
            .map(drop)
    }

    /// Switches to a new, empty profile (the first step of adding an account).
    pub async fn new_profile(&self) -> Result<()> {
        self.call(Method::PUT, "/localapi/v0/profiles/", None).await.map(drop)
    }

    /// Full "add account" flow, equivalent to `tailscale login` into a new
    /// profile: create an empty profile, start it with sane prefs (taken
    /// from the daemon's defaults) and kick off interactive login. The auth
    /// URL arrives on the IPN bus as `BrowseToURL`.
    pub async fn add_account(&self, control_url: Option<&str>, auth_key: Option<&str>) -> Result<()> {
        self.new_profile().await?;
        self.login_current(control_url, auth_key).await
    }

    /// Log the current profile in (used for logged-out / expired profiles).
    pub async fn login_current(&self, control_url: Option<&str>, auth_key: Option<&str>) -> Result<()> {
        let raw = self.call(Method::GET, "/localapi/v0/prefs", None).await?;
        let mut prefs: Map<String, Value> = serde_json::from_slice(&raw)?;
        // Never echo persist/key material back to the daemon.
        prefs.remove("Config");
        prefs.insert("WantRunning".into(), true.into());
        prefs.insert("LoggedOut".into(), false.into());
        if let Some(url) = control_url.map(str::trim).filter(|u| !u.is_empty()) {
            prefs.insert("ControlURL".into(), url.into());
        }
        let mut opts = Map::new();
        opts.insert("UpdatePrefs".into(), Value::Object(prefs));
        let key = auth_key.map(str::trim).filter(|k| !k.is_empty());
        if let Some(k) = key {
            opts.insert("AuthKey".into(), k.into());
        }
        self.start(Value::Object(opts)).await?;
        if key.is_none() {
            self.login_interactive().await?;
        }
        Ok(())
    }

    // ---- Taildrop ---------------------------------------------------------

    pub async fn file_targets(&self) -> Result<Vec<FileTarget>> {
        let v: Option<Vec<FileTarget>> = self.get_json("/localapi/v0/file-targets").await?;
        Ok(v.unwrap_or_default())
    }

    /// Files received and waiting in tailscaled. With `wait_secs > 0` this
    /// long-polls until at least one file is available or the time is up.
    pub async fn waiting_files(&self, wait_secs: u32) -> Result<Vec<WaitingFile>> {
        let path = format!("/localapi/v0/files/?waitsec={wait_secs}");
        let fut = async {
            let resp = self.send(Method::GET, &path, empty_body(), &[]).await?;
            let status = resp.status();
            let bytes = resp.into_body().collect().await.map_err(Error::Hyper)?.to_bytes();
            if !status.is_success() {
                return Err(Error::from_response(status.as_u16(), &bytes));
            }
            let v: Option<Vec<WaitingFile>> = serde_json::from_slice(&bytes)?;
            Ok(v.unwrap_or_default())
        };
        let limit = DEFAULT_TIMEOUT + Duration::from_secs(wait_secs as u64);
        tokio::time::timeout(limit, fut).await.map_err(|_| Error::Timeout)?
    }

    /// Streams a waiting file into `out`; returns the number of bytes written.
    pub async fn download_file<W: AsyncWrite + Unpin>(
        &self,
        name: &str,
        out: &mut W,
        mut progress: impl FnMut(u64),
    ) -> Result<u64> {
        let path = format!("/localapi/v0/files/{}", escape_segment(name));
        let resp = self.send(Method::GET, &path, empty_body(), &[]).await?;
        let status = resp.status();
        let mut body = resp.into_body();
        if !status.is_success() {
            let bytes = body.collect().await.map_err(Error::Hyper)?.to_bytes();
            return Err(Error::from_response(status.as_u16(), &bytes));
        }
        let mut n = 0u64;
        while let Some(frame) = body.frame().await {
            let frame = frame.map_err(Error::Hyper)?;
            if let Ok(data) = frame.into_data() {
                out.write_all(&data).await?;
                n += data.len() as u64;
                progress(n);
            }
        }
        out.flush().await?;
        Ok(n)
    }

    pub async fn delete_file(&self, name: &str) -> Result<()> {
        self.call(Method::DELETE, &format!("/localapi/v0/files/{}", escape_segment(name)), None)
            .await
            .map(drop)
    }

    /// Sends one file to a peer via Taildrop. `len` should be the exact body
    /// length when known so the receiver can show progress.
    pub async fn put_file(&self, target_stable_id: &str, name: &str, len: Option<u64>, body: ReqBody) -> Result<()> {
        let path = format!(
            "/localapi/v0/file-put/{}/{}",
            escape_segment(target_stable_id),
            escape_segment(name)
        );
        let mut headers = vec![("Content-Type", "application/octet-stream".to_string())];
        if let Some(len) = len {
            headers.push(("Content-Length", len.to_string()));
        }
        let resp = self.send(Method::PUT, &path, body, &headers).await?;
        let status = resp.status();
        let bytes = resp.into_body().collect().await.map_err(Error::Hyper)?.to_bytes();
        if !status.is_success() {
            return Err(Error::from_response(status.as_u16(), &bytes));
        }
        Ok(())
    }

    // ---- diagnostics ------------------------------------------------------

    /// Ping a Tailscale IP. `kind` is one of "disco", "TSMP", "ICMP", "peerapi".
    pub async fn ping(&self, ip: &str, kind: &str) -> Result<PingResult> {
        let path = format!("/localapi/v0/ping?ip={}&type={}", escape_segment(ip), escape_segment(kind));
        let b = self.call(Method::POST, &path, None).await?;
        Ok(serde_json::from_slice(&b)?)
    }

    /// Uploads logs to Tailscale support and returns the bug-report marker.
    pub async fn bug_report(&self, note: &str) -> Result<String> {
        let path = format!("/localapi/v0/bugreport?note={}", escape_segment(note));
        let b = self.call(Method::POST, &path, None).await?;
        Ok(String::from_utf8_lossy(&b).trim().to_string())
    }

    // ---- IPN bus ----------------------------------------------------------

    pub async fn watch_ipn_bus(&self, mask: u64) -> Result<IpnBusWatcher> {
        let path = format!("/localapi/v0/watch-ipn-bus?mask={mask}");
        let resp = tokio::time::timeout(DEFAULT_TIMEOUT, self.send(Method::GET, &path, empty_body(), &[]))
            .await
            .map_err(|_| Error::Timeout)??;
        let status = resp.status();
        if !status.is_success() {
            let bytes = resp.into_body().collect().await.map_err(Error::Hyper)?.to_bytes();
            return Err(Error::from_response(status.as_u16(), &bytes));
        }
        Ok(IpnBusWatcher::new(resp.into_body()))
    }

    /// Watch with the full mask, falling back to a minimal one for daemons
    /// that reject newer bits (the bug that broke Trayscale on 1.104).
    pub async fn watch_ipn_bus_auto(&self) -> Result<IpnBusWatcher> {
        match self.watch_ipn_bus(watch_opt::DEFAULT).await {
            Err(Error::Http { status: 400, message }) => {
                tracing::warn!("watch-ipn-bus rejected default mask ({message}); using compat mask");
                self.watch_ipn_bus(watch_opt::COMPAT).await
            }
            other => other,
        }
    }
}

/// A `MaskedPrefs` edit: only fields that are set are changed.
#[derive(Debug, Clone, Default)]
pub struct PrefsEdit(pub Map<String, Value>);

impl PrefsEdit {
    pub fn new() -> Self {
        Self::default()
    }

    /// Set a top-level pref and its `<Name>Set` mask bit.
    pub fn set(mut self, field: &str, value: impl Into<Value>) -> Self {
        self.0.insert(field.to_string(), value.into());
        self.0.insert(format!("{field}Set"), Value::Bool(true));
        self
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn exit_node(self, stable_id: &str) -> Self {
        self.set("ExitNodeID", stable_id).set("ExitNodeIP", "")
    }

    pub fn auto_exit_node(self) -> Self {
        self.set("AutoExitNode", "any")
    }

    pub fn clear_exit_node(self) -> Self {
        self.set("ExitNodeID", "").set("ExitNodeIP", "").set("AutoExitNode", "")
    }

    fn auto_update(mut self, key: &str, v: bool) -> Self {
        let au = self.0.entry("AutoUpdate").or_insert_with(|| Value::Object(Map::new()));
        if let Value::Object(m) = au {
            m.insert(key.to_string(), v.into());
        }
        let aus = self.0.entry("AutoUpdateSet").or_insert_with(|| Value::Object(Map::new()));
        if let Value::Object(m) = aus {
            m.insert(format!("{key}Set"), true.into());
        }
        self
    }

    pub fn auto_update_check(self, v: bool) -> Self {
        self.auto_update("Check", v)
    }

    pub fn auto_update_apply(self, v: bool) -> Self {
        self.auto_update("Apply", v)
    }

    /// Replace advertised routes while preserving the exit-node default
    /// routes as given by `advertise_exit`. This is the fix for Trayscale's
    /// "toggling exit node wipes my subnet routes" bug: both settings are
    /// always written together from the current prefs.
    pub fn advertise(self, subnet_routes: &[String], advertise_exit: bool) -> Self {
        let mut routes: Vec<Value> = subnet_routes
            .iter()
            .map(|r| r.trim())
            .filter(|r| !r.is_empty() && !r.ends_with("/0"))
            .map(|r| Value::String(r.to_string()))
            .collect();
        if advertise_exit {
            routes.push("0.0.0.0/0".into());
            routes.push("::/0".into());
        }
        self.set("AdvertiseRoutes", Value::Array(routes))
    }
}
