//! Progress reporting through KDE's job tracker (the same progress popups
//! Dolphin uses for copies). Falls back silently when unavailable.

use std::collections::HashMap;
use std::time::Duration;

use futures_util::StreamExt;
use zbus::zvariant::{OwnedObjectPath, Value};

use crate::paths::APP_ID;

#[zbus::proxy(
    interface = "org.kde.JobViewServerV2",
    default_service = "org.kde.JobViewServer",
    default_path = "/JobViewServer"
)]
trait JobViewServerV2 {
    #[zbus(name = "requestView")]
    fn request_view(
        &self,
        desktop_entry: &str,
        capabilities: i32,
        hints: HashMap<&str, Value<'_>>,
    ) -> zbus::Result<OwnedObjectPath>;
}

#[zbus::proxy(interface = "org.kde.JobViewV2", default_service = "org.kde.JobViewServer")]
trait JobViewV2 {
    #[zbus(name = "terminate")]
    fn terminate(&self, error_message: &str) -> zbus::Result<()>;
    #[zbus(name = "setTotalAmount")]
    fn set_total_amount(&self, amount: u64, unit: &str) -> zbus::Result<()>;
    #[zbus(name = "setProcessedAmount")]
    fn set_processed_amount(&self, amount: u64, unit: &str) -> zbus::Result<()>;
    #[zbus(name = "setPercent")]
    fn set_percent(&self, percent: u32) -> zbus::Result<()>;
    #[zbus(name = "setSpeed")]
    fn set_speed(&self, bytes_per_second: u64) -> zbus::Result<()>;
    #[zbus(name = "setInfoMessage")]
    fn set_info_message(&self, message: &str) -> zbus::Result<()>;
    #[zbus(name = "setDescriptionField")]
    fn set_description_field(&self, number: u32, name: &str, value: &str) -> zbus::Result<bool>;
    #[zbus(name = "setError")]
    fn set_error(&self, code: u32) -> zbus::Result<()>;
    #[zbus(signal, name = "cancelRequested")]
    fn cancel_requested(&self) -> zbus::Result<()>;
}

/// A running KDE job view.
pub struct Job {
    view: JobViewV2Proxy<'static>,
}

const CAP_KILLABLE: i32 = 1;

impl Job {
    /// Registers a new job; returns `None` when no job tracker is running.
    pub async fn start(conn: &zbus::Connection, title: &str, source: &str, dest: &str) -> Option<Job> {
        let setup = async {
            let server = JobViewServerV2Proxy::new(conn).await.ok()?;
            let path = server.request_view(APP_ID, CAP_KILLABLE, HashMap::new()).await.ok()?;
            let view = JobViewV2Proxy::builder(conn).path(path).ok()?.build().await.ok()?;
            let _ = view.set_info_message(title).await;
            let _ = view.set_description_field(0, "Source", source).await;
            let _ = view.set_description_field(1, "Destination", dest).await;
            Some(Job { view })
        };
        // The tracker lives in plasmashell; don't wait on it if it's missing.
        tokio::time::timeout(Duration::from_secs(4), setup).await.ok().flatten()
    }

    pub async fn set_totals(&self, bytes: u64, files: u64) {
        let _ = tokio::time::timeout(Duration::from_secs(1), async {
            let _ = self.view.set_total_amount(bytes, "bytes").await;
            let _ = self.view.set_total_amount(files, "files").await;
        })
        .await;
    }

    pub async fn progress(&self, bytes_done: u64, files_done: u64, total_bytes: u64, speed: u64) {
        let update = async {
            let _ = self.view.set_processed_amount(bytes_done, "bytes").await;
            let _ = self.view.set_processed_amount(files_done, "files").await;
            if total_bytes > 0 {
                let pct = ((bytes_done as f64 / total_bytes as f64) * 100.0).min(100.0) as u32;
                let _ = self.view.set_percent(pct).await;
            }
            let _ = self.view.set_speed(speed).await;
        };
        // Progress is best effort: never stall the transfer loop on it.
        let _ = tokio::time::timeout(Duration::from_millis(400), update).await;
    }

    pub async fn info(&self, msg: &str) {
        let _ = self.view.set_info_message(msg).await;
    }

    /// Resolves when the user presses the stop button in Plasma.
    pub async fn cancelled(&self) {
        match self.view.receive_cancel_requested().await {
            Ok(mut s) => {
                s.next().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    }

    pub async fn finish(self, error: Option<&str>) {
        if error.is_some() {
            // KIO::ERR_UNKNOWN-ish code so Plasma marks the job as failed.
            let _ = self.view.set_error(100).await;
        }
        let _ = tokio::time::timeout(Duration::from_secs(2), self.view.terminate(error.unwrap_or(""))).await;
    }
}
