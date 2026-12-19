//! End-to-end Taildrop send/receive against a mock LocalAPI on a unix socket.

use std::collections::HashMap;
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{Method, Request, Response};
use hyper_util::rt::TokioIo;
use ts_localapi::Client;
use tsg_desktop::taildrop::{self, Progress};

type Store = Arc<Mutex<HashMap<String, Vec<u8>>>>;

fn tmpdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("tsg-test-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn decode(s: &str) -> String {
    let mut out = Vec::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap());
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

async fn handle(req: Request<hyper::body::Incoming>, sent: Store, inbox: Store) -> Result<Response<Full<Bytes>>, Infallible> {
    let path = req.uri().path().to_string();
    let method = req.method().clone();
    let ok = |b: Vec<u8>| Ok(Response::new(Full::new(Bytes::from(b))));
    if method == Method::PUT && path.starts_with("/localapi/v0/file-put/") {
        let rest = &path["/localapi/v0/file-put/".len()..];
        let (target, name) = rest.split_once('/').unwrap();
        assert_eq!(target, "nTARGET");
        let declared: Option<usize> = req
            .headers()
            .get(hyper::header::CONTENT_LENGTH)
            .map(|v| v.to_str().unwrap().parse().unwrap());
        let body = req.into_body().collect().await.unwrap().to_bytes();
        // Every upload, folders included, declares its exact size so the
        // receiving device can show progress.
        assert_eq!(declared, Some(body.len()), "Content-Length of {name}");
        sent.lock().unwrap().insert(decode(name), body.to_vec());
        return ok(vec![]);
    }
    if method == Method::GET && path == "/localapi/v0/files/" {
        let list: Vec<_> = inbox
            .lock()
            .unwrap()
            .iter()
            .map(|(n, d)| serde_json::json!({"Name": n, "Size": d.len()}))
            .collect();
        return ok(serde_json::to_vec(&list).unwrap());
    }
    if let Some(name) = path.strip_prefix("/localapi/v0/files/") {
        let name = decode(name);
        if method == Method::GET {
            let data = inbox.lock().unwrap().get(&name).cloned().unwrap();
            return ok(data);
        }
        if method == Method::DELETE {
            inbox.lock().unwrap().remove(&name);
            return ok(vec![]);
        }
    }
    let mut r = Response::new(Full::new(Bytes::from_static(b"{\"error\":\"not found\"}")));
    *r.status_mut() = hyper::StatusCode::NOT_FOUND;
    Ok(r)
}

fn spawn_server(dir: &std::path::Path, sent: Store, inbox: Store) -> PathBuf {
    let sock = dir.join("ts.sock");
    let listener = tokio::net::UnixListener::bind(&sock).unwrap();
    tokio::spawn(async move {
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let (sent, inbox) = (sent.clone(), inbox.clone());
            tokio::spawn(async move {
                let svc = hyper::service::service_fn(move |req| handle(req, sent.clone(), inbox.clone()));
                let _ = hyper::server::conn::http1::Builder::new().serve_connection(TokioIo::new(stream), svc).await;
            });
        }
    });
    sock
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn send_files_and_folders() {
    let dir = tmpdir("send");
    let sent: Store = Default::default();
    let sock = spawn_server(&dir, sent.clone(), Default::default());
    let client = Client::with_socket(sock);

    // A 3 MiB file (several body chunks) with a name that needs escaping,
    // and a folder that must arrive as a tar archive.
    let big: Vec<u8> = (0..3 * 1024 * 1024u32).map(|i| (i % 251) as u8).collect();
    let file = dir.join("my report #1.bin");
    std::fs::write(&file, &big).unwrap();
    let folder = dir.join("photos");
    std::fs::create_dir_all(folder.join("trip")).unwrap();
    std::fs::write(folder.join("a.txt"), b"hello").unwrap();
    std::fs::write(folder.join("trip/b.txt"), b"world").unwrap();
    let deep = folder.join("a-rather-long-directory-name-to-exceed-the-classic-tar-limit/and-another-long-one-for-good-measure");
    std::fs::create_dir_all(&deep).unwrap();
    std::fs::write(deep.join("with a long file name that pushes the path past one hundred bytes.txt"), b"long").unwrap();
    std::os::unix::fs::symlink("a.txt", folder.join("link-to-a")).unwrap();

    let items = taildrop::plan(&[file.clone(), folder.clone()]).unwrap();
    assert_eq!(items.len(), 2);
    let progress = Arc::new(Progress::default());
    taildrop::send(&client, "nTARGET", &items, progress.clone()).await.unwrap();
    assert!((progress.fraction() - 1.0).abs() < 1e-6, "progress reaches 100%");

    let sent = sent.lock().unwrap();
    assert_eq!(sent.get("my report #1.bin").map(Vec::len), Some(big.len()));
    assert!(sent["my report #1.bin"] == big, "file arrives intact");

    let tar_bytes = sent.get("photos.tar").expect("folder sent as photos.tar");
    let mut ar = tar::Archive::new(&tar_bytes[..]);
    let mut names: Vec<String> = ar
        .entries()
        .unwrap()
        .map(|e| e.unwrap().path().unwrap().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".txt"))
        .collect();
    names.sort();
    assert_eq!(names.len(), 3);
    assert!(names.contains(&"photos/a.txt".to_string()) && names.contains(&"photos/trip/b.txt".to_string()));
    let mut ar = tar::Archive::new(&tar_bytes[..]);
    let out = dir.join("unpacked");
    ar.unpack(&out).unwrap();
    assert_eq!(std::fs::read(out.join("photos/trip/b.txt")).unwrap(), b"world");
    assert_eq!(items[1].size as usize, tar_bytes.len(), "planned size matches the archive");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn receive_saves_without_overwriting() {
    let dir = tmpdir("recv");
    let inbox: Store = Default::default();
    inbox.lock().unwrap().insert("notes.txt".into(), b"new".to_vec());
    inbox.lock().unwrap().insert("../evil.txt".into(), b"x".to_vec());
    let sock = spawn_server(&dir, Default::default(), inbox.clone());
    let client = Client::with_socket(sock);

    let out = dir.join("Downloads");
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(out.join("notes.txt"), b"old").unwrap();

    let (saved, errors) = taildrop::receive_all(&client, &out).await.unwrap();
    assert!(errors.is_empty(), "{errors:?}");
    assert_eq!(saved.len(), 2);
    assert_eq!(std::fs::read(out.join("notes.txt")).unwrap(), b"old", "existing file untouched");
    assert_eq!(std::fs::read(out.join("notes (1).txt")).unwrap(), b"new");
    assert!(!dir.join("evil.txt").exists(), "no path traversal");
    assert!(inbox.lock().unwrap().is_empty(), "files removed from tailscaled after saving");
    let leftovers: Vec<_> = std::fs::read_dir(&out)
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tailscale-part"))
        .collect();
    assert!(leftovers.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}
