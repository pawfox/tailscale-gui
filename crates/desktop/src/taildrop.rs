//! Taildrop send/receive shared by the GUI, the tray and the Dolphin action.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use futures_util::StreamExt;
use http_body::Frame;
use http_body_util::{BodyExt, StreamBody};
use tokio_util::io::ReaderStream;
use ts_localapi::{Client, Error};

/// One thing to send: a file, or a directory sent as a `.tar` archive.
#[derive(Debug, Clone)]
pub struct SendItem {
    pub path: PathBuf,
    /// Name the receiver sees.
    pub name: String,
    /// Exact number of bytes that will be uploaded (for directories, the
    /// size of the tar archive).
    pub size: u64,
    pub is_dir: bool,
    /// Archive layout for directories, fixed at planning time so the upload
    /// can declare its exact length.
    tar: Option<Arc<Vec<TarEntry>>>,
}

#[derive(Debug)]
struct TarEntry {
    /// Path inside the archive.
    name: PathBuf,
    src: PathBuf,
    kind: TarKind,
    mode: u32,
    mtime: u64,
}

#[derive(Debug)]
enum TarKind {
    Dir,
    File(u64),
    Symlink(PathBuf),
}

/// Live counters for a transfer, safe to read from any thread.
#[derive(Debug, Default)]
pub struct Progress {
    pub total_bytes: AtomicU64,
    pub sent_bytes: AtomicU64,
    pub total_files: AtomicU64,
    pub done_files: AtomicU64,
    pub current: Mutex<String>,
}

impl Progress {
    pub fn fraction(&self) -> f32 {
        let t = self.total_bytes.load(Ordering::Relaxed);
        if t == 0 {
            return 0.0;
        }
        (self.sent_bytes.load(Ordering::Relaxed) as f64 / t as f64).min(1.0) as f32
    }

    pub fn current(&self) -> String {
        self.current.lock().map(|s| s.clone()).unwrap_or_default()
    }
}

/// Walk a directory into archive entries (sorted, symlinks not followed).
fn tar_entries(root_name: &str, src: &Path) -> std::io::Result<Vec<TarEntry>> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let mut out = Vec::new();
    let mut stack = vec![(src.to_path_buf(), PathBuf::from(root_name))];
    while let Some((dir, name)) = stack.pop() {
        let md = std::fs::symlink_metadata(&dir)?;
        out.push(TarEntry {
            name: name.clone(),
            src: dir.clone(),
            kind: TarKind::Dir,
            mode: md.permissions().mode() & 0o7777,
            mtime: md.mtime().max(0) as u64,
        });
        let mut children: Vec<_> = std::fs::read_dir(&dir)?.filter_map(Result::ok).collect();
        children.sort_by_key(|e| e.file_name());
        let mut subdirs = Vec::new();
        for e in children {
            let Ok(md) = std::fs::symlink_metadata(e.path()) else { continue };
            let child_name = name.join(e.file_name());
            let ft = md.file_type();
            let kind = if ft.is_dir() {
                subdirs.push((e.path(), child_name));
                continue;
            } else if ft.is_file() {
                TarKind::File(md.len())
            } else if ft.is_symlink() {
                match std::fs::read_link(e.path()) {
                    Ok(t) => TarKind::Symlink(t),
                    Err(_) => continue,
                }
            } else {
                continue; // sockets, fifos, devices
            };
            out.push(TarEntry {
                name: child_name,
                src: e.path(),
                kind,
                mode: md.permissions().mode() & 0o7777,
                mtime: md.mtime().max(0) as u64,
            });
        }
        // Depth-first in name order.
        stack.extend(subdirs.into_iter().rev());
    }
    Ok(out)
}

/// Write the archive. With `dry`, file contents are replaced by zeros so the
/// exact archive size can be measured without reading any file.
fn write_tar<W: std::io::Write>(w: W, entries: &[TarEntry], dry: bool) -> std::io::Result<W> {
    use std::io::Read;
    let mut b = tar::Builder::new(w);
    for e in entries {
        let mut h = tar::Header::new_gnu();
        h.set_mode(e.mode);
        h.set_mtime(e.mtime);
        h.set_uid(0);
        h.set_gid(0);
        match &e.kind {
            TarKind::Dir => {
                h.set_entry_type(tar::EntryType::Directory);
                h.set_size(0);
                b.append_data(&mut h, &e.name, std::io::empty())?;
            }
            TarKind::Symlink(target) => {
                h.set_entry_type(tar::EntryType::Symlink);
                h.set_size(0);
                b.append_link(&mut h, &e.name, target)?;
            }
            TarKind::File(len) => {
                h.set_entry_type(tar::EntryType::Regular);
                h.set_size(*len);
                // Exactly `len` bytes even if the file changed since
                // planning: truncated if it grew, zero-padded if it shrank.
                let data: Box<dyn Read> = if dry {
                    Box::new(std::io::repeat(0).take(*len))
                } else {
                    let f = std::fs::File::open(&e.src)
                        .map_err(|err| std::io::Error::new(err.kind(), format!("{}: {err}", e.src.display())))?;
                    Box::new(f.take(*len).chain(std::io::repeat(0)).take(*len))
                };
                b.append_data(&mut h, &e.name, data)?;
            }
        }
    }
    b.into_inner()
}

struct CountingWriter(u64);

impl std::io::Write for CountingWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 += buf.len() as u64;
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Resolve paths into send items (directories become `<name>.tar`).
pub fn plan(paths: &[PathBuf]) -> Result<Vec<SendItem>, String> {
    let mut out = Vec::new();
    for p in paths {
        let md = std::fs::metadata(p).map_err(|e| format!("{}: {e}", p.display()))?;
        let base = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| "files".into());
        if md.is_dir() {
            let entries = tar_entries(&base, p).map_err(|e| format!("{}: {e}", p.display()))?;
            let size = write_tar(CountingWriter(0), &entries, true).map_err(|e| format!("{}: {e}", p.display()))?.0;
            out.push(SendItem {
                path: p.clone(),
                name: format!("{base}.tar"),
                size,
                is_dir: true,
                tar: Some(Arc::new(entries)),
            });
        } else {
            out.push(SendItem { path: p.clone(), name: base, size: md.len(), is_dir: false, tar: None });
        }
    }
    Ok(out)
}

fn counting_body<R>(reader: R, progress: Arc<Progress>) -> ts_localapi::ReqBody
where
    R: tokio::io::AsyncRead + Send + Sync + 'static,
{
    let stream = ReaderStream::with_capacity(reader, 256 * 1024).map(move |r: std::io::Result<Bytes>| {
        if let Ok(b) = &r {
            progress.sent_bytes.fetch_add(b.len() as u64, Ordering::Relaxed);
        }
        r.map(Frame::data)
    });
    BodyExt::boxed(StreamBody::new(stream))
}

/// Send all items to the peer with the given stable node ID.
pub async fn send(client: &Client, target: &str, items: &[SendItem], progress: Arc<Progress>) -> Result<(), String> {
    progress.total_bytes.store(items.iter().map(|i| i.size).sum(), Ordering::Relaxed);
    progress.total_files.store(items.len() as u64, Ordering::Relaxed);
    for item in items {
        if let Ok(mut c) = progress.current.lock() {
            *c = item.name.clone();
        }
        let before = progress.sent_bytes.load(Ordering::Relaxed);
        let res = if item.is_dir {
            send_dir(client, target, item, progress.clone()).await
        } else {
            send_file(client, target, item, progress.clone()).await
        };
        res.map_err(|e| format!("{}: {e}", item.name))?;
        // Files may have changed size since planning; resync per item.
        progress.sent_bytes.store(before + item.size, Ordering::Relaxed);
        progress.done_files.fetch_add(1, Ordering::Relaxed);
    }
    Ok(())
}

async fn send_file(client: &Client, target: &str, item: &SendItem, progress: Arc<Progress>) -> Result<(), String> {
    let file = tokio::fs::File::open(&item.path).await.map_err(|e| e.to_string())?;
    let len = file.metadata().await.map(|m| m.len()).unwrap_or(item.size);
    client
        .put_file(target, &item.name, Some(len), counting_body(file, progress))
        .await
        .map_err(|e| describe(&e))
}

async fn send_dir(client: &Client, target: &str, item: &SendItem, progress: Arc<Progress>) -> Result<(), String> {
    let entries = match &item.tar {
        Some(e) => e.clone(),
        None => {
            let root = item.name.trim_end_matches(".tar").to_string();
            Arc::new(tar_entries(&root, &item.path).map_err(|e| e.to_string())?)
        }
    };
    let (reader, writer) = tokio::io::duplex(1024 * 1024);
    let producer = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        let mut bridge = write_tar(tokio_util::io::SyncIoBridge::new(writer), &entries, false)?;
        std::io::Write::flush(&mut bridge)?;
        bridge.shutdown()?;
        Ok(())
    });
    let len = item.tar.as_ref().map(|_| item.size);
    let upload = client.put_file(target, &item.name, len, counting_body(reader, progress)).await;
    if let Err(e) = upload {
        tracing::debug!("folder upload failed: {e}; waiting for archive writer");
        let r = tokio::time::timeout(std::time::Duration::from_secs(5), producer).await;
        tracing::debug!("archive writer finished: {}", r.is_ok());
        return Err(describe(&e));
    }
    let produced = producer.await.map_err(|e| e.to_string())?;
    produced.map_err(|e| format!("reading folder: {e}"))
}

fn describe(e: &Error) -> String {
    match e {
        Error::Http { status: 404, .. } => "the device is no longer available for Taildrop".into(),
        other => other.user_message(),
    }
}

/// Make a received file name safe to create inside the target directory.
pub fn sanitize_name(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base.chars().filter(|c| !c.is_control()).collect();
    let cleaned = cleaned.trim().trim_start_matches('.').to_string();
    if cleaned.is_empty() { "received-file".into() } else { cleaned }
}

/// `dir/name`, or `dir/name (1).ext`, `dir/name (2).ext`… if taken.
pub fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };
    (1..)
        .map(|i| dir.join(format!("{stem} ({i}){ext}")))
        .find(|p| !p.exists())
        .expect("unbounded")
}

/// Download one waiting file into `dir` and remove it from tailscaled.
pub async fn receive_one(client: &Client, dir: &Path, name: &str) -> Result<PathBuf, String> {
    tokio::fs::create_dir_all(dir).await.map_err(|e| format!("{}: {e}", dir.display()))?;
    let safe = sanitize_name(name);
    let tmp = dir.join(format!(".{safe}.tailscale-part"));
    let res = async {
        let mut f = tokio::fs::File::create(&tmp).await.map_err(|e| e.to_string())?;
        client.download_file(name, &mut f, |_| {}).await.map_err(|e| e.user_message())?;
        f.sync_all().await.map_err(|e| e.to_string())?;
        Ok::<_, String>(())
    }
    .await;
    if let Err(e) = res {
        let _ = tokio::fs::remove_file(&tmp).await;
        return Err(e);
    }
    let dest = unique_path(dir, &safe);
    tokio::fs::rename(&tmp, &dest).await.map_err(|e| e.to_string())?;
    if let Err(e) = client.delete_file(name).await {
        tracing::warn!("saved {} but could not remove it from tailscaled: {e}", dest.display());
    }
    Ok(dest)
}

/// Save every waiting file. Returns `(saved, errors)`.
pub async fn receive_all(client: &Client, dir: &Path) -> Result<(Vec<(PathBuf, u64)>, Vec<String>), Error> {
    let files = client.waiting_files(0).await?;
    let mut saved = Vec::new();
    let mut errors = Vec::new();
    for f in files {
        match receive_one(client, dir, &f.name).await {
            Ok(p) => saved.push((p, f.size.max(0) as u64)),
            Err(e) => errors.push(format!("{}: {e}", f.name)),
        }
    }
    Ok((saved, errors))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes() {
        assert_eq!(sanitize_name("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_name(".hidden"), "hidden");
        assert_eq!(sanitize_name("a\nb.txt"), "ab.txt");
        assert_eq!(sanitize_name(""), "received-file");
    }

    #[test]
    fn unique_paths() {
        let d = std::env::temp_dir().join(format!("tsg-test-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("a.txt"), b"x").unwrap();
        assert_eq!(unique_path(&d, "a.txt"), d.join("a (1).txt"));
        assert_eq!(unique_path(&d, "b"), d.join("b"));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
