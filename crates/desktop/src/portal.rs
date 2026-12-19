//! Native file dialogs through the XDG desktop portal (Plasma shows its own
//! KDE file dialog), so neither binary needs a toolkit file chooser.

use std::collections::HashMap;
use std::path::PathBuf;

use futures_util::StreamExt;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

#[zbus::proxy(
    interface = "org.freedesktop.portal.FileChooser",
    default_service = "org.freedesktop.portal.Desktop",
    default_path = "/org/freedesktop/portal/desktop"
)]
trait FileChooser {
    fn open_file(
        &self,
        parent_window: &str,
        title: &str,
        options: HashMap<&str, Value<'_>>,
    ) -> zbus::Result<OwnedObjectPath>;
}

#[zbus::proxy(interface = "org.freedesktop.portal.Request", default_service = "org.freedesktop.portal.Desktop")]
trait Request {
    #[zbus(signal)]
    fn response(&self, response: u32, results: HashMap<String, OwnedValue>) -> zbus::Result<()>;
}

pub enum Pick {
    Files,
    Folder,
}

/// Show the portal file chooser. Returns an empty vec if the user cancelled.
pub async fn choose(conn: &zbus::Connection, title: &str, pick: Pick, multiple: bool) -> zbus::Result<Vec<PathBuf>> {
    let token = format!(
        "tsg{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0)
    );
    let sender = conn
        .unique_name()
        .map(|n| n.as_str().trim_start_matches(':').replace('.', "_"))
        .unwrap_or_default();
    let expected = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");

    // Subscribe before calling to avoid missing a fast response.
    let req = RequestProxy::builder(conn).path(expected.clone())?.build().await?;
    let mut responses = req.receive_response().await?;

    let chooser = FileChooserProxy::new(conn).await?;
    let mut opts: HashMap<&str, Value<'_>> = HashMap::new();
    opts.insert("handle_token", Value::from(token.as_str()));
    opts.insert("multiple", Value::Bool(multiple));
    opts.insert("modal", Value::Bool(true));
    if matches!(pick, Pick::Folder) {
        opts.insert("directory", Value::Bool(true));
    }
    let path = chooser.open_file("", title, opts).await?;

    let signal = if path.as_str() == expected {
        responses.next().await
    } else {
        // Older portals ignore handle_token; listen on the returned path.
        let req = RequestProxy::builder(conn).path(path)?.build().await?;
        req.receive_response().await?.next().await
    };
    let Some(signal) = signal else { return Ok(vec![]) };
    let args = signal.args()?;
    if args.response != 0 {
        return Ok(vec![]);
    }
    let mut out = Vec::new();
    if let Some(uris) = args.results.get("uris")
        && let Value::Array(arr) = &**uris
    {
        for item in arr.iter() {
            if let Value::Str(s) = item
                && let Some(p) = uri_to_path(s.as_str())
            {
                out.push(p);
            }
        }
    }
    Ok(out)
}

pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    // Skip an optional authority ("file://localhost/...").
    let rest = match rest.find('/') {
        Some(0) => rest,
        Some(i) => &rest[i..],
        None => return None,
    };
    Some(PathBuf::from(percent_decode(rest)))
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_uris() {
        assert_eq!(uri_to_path("file:///home/a/My%20File.txt").unwrap(), PathBuf::from("/home/a/My File.txt"));
        assert_eq!(uri_to_path("file://localhost/tmp/x").unwrap(), PathBuf::from("/tmp/x"));
        assert!(uri_to_path("https://x").is_none());
    }
}
