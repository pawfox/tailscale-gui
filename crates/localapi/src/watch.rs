use bytes::{Buf, BytesMut};
use http_body_util::BodyExt;
use hyper::body::Incoming;

use crate::error::{Error, Result};
use crate::types::Notify;

/// A streaming subscription to tailscaled's IPN notification bus
/// (newline-delimited JSON `ipn.Notify` objects).
pub struct IpnBusWatcher {
    body: Incoming,
    buf: BytesMut,
}

impl IpnBusWatcher {
    pub(crate) fn new(body: Incoming) -> Self {
        Self { body, buf: BytesMut::with_capacity(16 * 1024) }
    }

    /// Next notification, or `Ok(None)` when tailscaled closed the stream
    /// (e.g. it restarted). Callers should reconnect in that case.
    pub async fn next(&mut self) -> Result<Option<Notify>> {
        loop {
            if let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
                let line = self.buf.split_to(pos + 1);
                let line = trim(&line);
                if line.is_empty() {
                    continue;
                }
                match serde_json::from_slice::<Notify>(line) {
                    Ok(n) => return Ok(Some(n)),
                    Err(e) => {
                        // Never let one odd message kill the watcher.
                        tracing::warn!("skipping undecodable IPN bus message: {e}");
                        continue;
                    }
                }
            }
            match self.body.frame().await {
                Some(Ok(frame)) => {
                    if let Ok(mut data) = frame.into_data() {
                        while data.has_remaining() {
                            let chunk = data.chunk();
                            self.buf.extend_from_slice(chunk);
                            let n = chunk.len();
                            data.advance(n);
                        }
                    }
                }
                Some(Err(e)) => return Err(Error::Hyper(e)),
                None => return Ok(None),
            }
        }
    }
}

fn trim(b: &[u8]) -> &[u8] {
    let start = b.iter().position(|c| !c.is_ascii_whitespace()).unwrap_or(b.len());
    let end = b.iter().rposition(|c| !c.is_ascii_whitespace()).map_or(start, |e| e + 1);
    &b[start..end]
}
