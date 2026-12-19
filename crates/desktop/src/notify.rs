//! Desktop notifications over `org.freedesktop.Notifications`.
//!
//! Notifications carry the `desktop-entry` hint so Plasma shows the app's
//! name and icon, and received files use `x-kde-urls` so Plasma renders a
//! thumbnail with drag-and-drop and "Open containing folder".

use std::collections::HashMap;

use futures_util::StreamExt;
use zbus::zvariant::Value;

use crate::paths::{APP_ID, ICON_APP};

#[zbus::proxy(
    interface = "org.freedesktop.Notifications",
    default_service = "org.freedesktop.Notifications",
    default_path = "/org/freedesktop/Notifications"
)]
pub trait Notifications {
    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        app_name: &str,
        replaces_id: u32,
        app_icon: &str,
        summary: &str,
        body: &str,
        actions: &[&str],
        hints: HashMap<&str, Value<'_>>,
        expire_timeout: i32,
    ) -> zbus::Result<u32>;

    fn close_notification(&self, id: u32) -> zbus::Result<()>;

    #[zbus(signal)]
    fn action_invoked(&self, id: u32, action_key: String) -> zbus::Result<()>;

    #[zbus(signal)]
    fn notification_closed(&self, id: u32, reason: u32) -> zbus::Result<()>;
}

#[derive(Debug, Clone, Default)]
pub struct Notification {
    pub summary: String,
    pub body: String,
    pub icon: Option<String>,
    /// (key, label) pairs; "default" is the click-on-notification action.
    pub actions: Vec<(String, String)>,
    pub urgency: Urgency,
    pub replaces: u32,
    /// Milliseconds; -1 = server default, 0 = persistent.
    pub timeout: i32,
    pub category: Option<String>,
    /// file:// URLs shown as attachments by Plasma.
    pub urls: Vec<String>,
    pub transient: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Urgency {
    Low,
    #[default]
    Normal,
    Critical,
}

impl Notification {
    pub fn new(summary: impl Into<String>, body: impl Into<String>) -> Self {
        Self { summary: summary.into(), body: body.into(), timeout: -1, ..Default::default() }
    }

    pub fn icon(mut self, icon: impl Into<String>) -> Self {
        self.icon = Some(icon.into());
        self
    }

    pub fn action(mut self, key: impl Into<String>, label: impl Into<String>) -> Self {
        self.actions.push((key.into(), label.into()));
        self
    }

    pub fn urgency(mut self, u: Urgency) -> Self {
        self.urgency = u;
        self
    }

    pub fn category(mut self, c: impl Into<String>) -> Self {
        self.category = Some(c.into());
        self
    }

    pub fn url(mut self, u: impl Into<String>) -> Self {
        self.urls.push(u.into());
        self
    }

    pub fn replaces(mut self, id: u32) -> Self {
        self.replaces = id;
        self
    }

    pub fn transient(mut self) -> Self {
        self.transient = true;
        self
    }
}

const CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(4);

#[derive(Clone)]
pub struct Notifier {
    proxy: NotificationsProxy<'static>,
}

impl Notifier {
    pub async fn new(conn: &zbus::Connection) -> zbus::Result<Self> {
        Ok(Self { proxy: NotificationsProxy::new(conn).await? })
    }

    pub async fn send(&self, n: &Notification) -> zbus::Result<u32> {
        let mut hints: HashMap<&str, Value<'_>> = HashMap::new();
        hints.insert("desktop-entry", Value::from(APP_ID));
        hints.insert(
            "urgency",
            Value::U8(match n.urgency {
                Urgency::Low => 0,
                Urgency::Normal => 1,
                Urgency::Critical => 2,
            }),
        );
        if let Some(c) = &n.category {
            hints.insert("category", Value::from(c.as_str()));
        }
        if !n.urls.is_empty() {
            hints.insert("x-kde-urls", Value::from(n.urls.clone()));
        }
        if n.transient {
            hints.insert("transient", Value::Bool(true));
        }
        let actions: Vec<&str> = n.actions.iter().flat_map(|(k, l)| [k.as_str(), l.as_str()]).collect();
        // Never let a missing or stuck notification daemon (D-Bus activation
        // can block for ~25 s) hold up the caller.
        let call = self.proxy.notify(
                "Tailscale",
                n.replaces,
                n.icon.as_deref().unwrap_or(ICON_APP),
                &n.summary,
                &n.body,
                &actions,
                hints,
                n.timeout,
            );
        tokio::time::timeout(CALL_TIMEOUT, call)
            .await
            .unwrap_or_else(|_| Err(zbus::Error::Failure("notification service did not answer".into())))
    }

    pub async fn close(&self, id: u32) {
        let _ = tokio::time::timeout(CALL_TIMEOUT, self.proxy.close_notification(id)).await;
    }

    /// Stream of `(notification id, action key)`.
    pub async fn actions(&self) -> zbus::Result<impl futures_util::Stream<Item = (u32, String)> + use<>> {
        let s = self.proxy.receive_action_invoked().await?;
        Ok(s.filter_map(|sig| async move { sig.args().ok().map(|a| (a.id, a.action_key)) }))
    }
}
