//! `tailscale-gui`: the main window, plus `tailscale-gui send` for Taildrop.

mod ctrl;
#[cfg(feature = "dnd-test")]
mod dnd_test;
mod rows;
mod send;

use std::path::PathBuf;
use std::time::Duration;

use anyhow::Context;
use slint::ComponentHandle;
use ts_localapi::Client;
use tsg_desktop::watcher::Watcher;
use tsg_desktop::{APP_ID, ipc, paths};

slint::include_modules!();

const HELP: &str = "\
Tailscale GUI — a native Tailscale client for KDE Plasma

Usage:
  tailscale-gui [--page PAGE]          Open the main window
                                       (PAGE: devices, exit-node, taildrop, accounts, settings)
  tailscale-gui send [FILES…]          Choose a device and send files with Taildrop
  tailscale-gui send --to DEVICE FILES…
                                       Send directly (DEVICE: name, MagicDNS name, IP or node ID)
  tailscale-gui --version

The tray icon runs as a separate lightweight process: tailscale-gui-tray.
";

enum Mode {
    Gui { page: String },
    Send { to: Option<String>, files: Vec<PathBuf> },
    Version,
    Help,
}

fn parse_args() -> anyhow::Result<Mode> {
    let mut args = std::env::args_os().skip(1).peekable();
    let mut page = String::new();
    if args.peek().is_some_and(|a| a == "send") {
        args.next();
        let mut to = None;
        let mut files = Vec::new();
        let mut only_files = false;
        while let Some(a) = args.next() {
            if !only_files && a == "--to" {
                to = Some(args.next().context("--to needs a device")?.to_string_lossy().into_owned());
            } else if !only_files && a == "--" {
                only_files = true;
            } else {
                // Dolphin may pass file:// URLs.
                let s = a.to_string_lossy();
                let p = if s.starts_with("file://") {
                    tsg_desktop::portal::uri_to_path(&s).unwrap_or_else(|| PathBuf::from(&a))
                } else {
                    PathBuf::from(&a)
                };
                files.push(p);
            }
        }
        return Ok(Mode::Send { to, files });
    }
    while let Some(a) = args.next() {
        match a.to_str() {
            Some("--version" | "-V") => return Ok(Mode::Version),
            Some("--help" | "-h") => return Ok(Mode::Help),
            Some("--page") => page = args.next().context("--page needs a value")?.to_string_lossy().into_owned(),
            // Accepted for compatibility with desktop launchers.
            Some(_) => {}
            None => {}
        }
    }
    Ok(Mode::Gui { page })
}

fn init_logging() {
    let filter = tracing_subscriber::EnvFilter::try_from_env("TSG_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn"));
    tracing_subscriber::fmt().with_env_filter(filter).with_target(false).with_writer(std::io::stderr).init();
}

/// D-Bus interface used to focus an already-running window.
struct GuiIface;

#[zbus::interface(name = "io.github.pawfox.TailscaleGui")]
impl GuiIface {
    async fn activate(&self, page: String) {
        ctrl::post(move |c| c.activate(&page));
    }
}

fn main() -> anyhow::Result<()> {
    init_logging();
    let mode = parse_args()?;
    match mode {
        Mode::Version => {
            println!("tailscale-gui {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Mode::Help => {
            print!("{HELP}");
            return Ok(());
        }
        _ => {}
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_name("tsg-worker")
        .enable_all()
        .build()?;
    let guard = rt.enter();
    let client = Client::new();

    let result = match mode {
        Mode::Send { to: Some(to), files } => rt.block_on(send::headless(client, to, files)),
        Mode::Send { to: None, files } => {
            let conn = rt.block_on(zbus::Connection::session()).ok();
            let files = rt.block_on(send::pick_if_empty(conn.as_ref(), files));
            if files.is_empty() {
                return Ok(());
            }
            let _ = slint::set_xdg_app_id(APP_ID);
            let _send = send::SendCtrl::open_standalone(rt.handle().clone(), client, conn, files)
                .context("could not open the send window")?;
            slint::run_event_loop_until_quit()?;
            Ok(())
        }
        Mode::Gui { page } => run_gui(&rt, client, page),
        Mode::Version | Mode::Help => unreachable!(),
    };
    drop(guard);
    // Don't let a stuck background task delay exit.
    rt.shutdown_timeout(Duration::from_millis(500));
    result
}

fn run_gui(rt: &tokio::runtime::Runtime, client: Client, page: String) -> anyhow::Result<()> {
    let conn = rt.block_on(zbus::Connection::session()).ok();
    if let Some(conn) = &conn {
        rt.block_on(async {
            let _ = conn.object_server().at(paths::GUI_OBJECT_PATH, GuiIface).await;
        });
        let reply = rt.block_on(
            conn.request_name_with_flags(paths::GUI_BUS_NAME, zbus::fdo::RequestNameFlags::DoNotQueue.into()),
        );
        if !matches!(
            reply,
            Ok(zbus::fdo::RequestNameReply::PrimaryOwner | zbus::fdo::RequestNameReply::AlreadyOwner)
        ) {
            // Another window is open: focus it instead.
            rt.block_on(async {
                if let Ok(p) = ipc::GuiProxy::new(conn).await {
                    let _ = p.activate(&page).await;
                }
            });
            return Ok(());
        }
        rt.block_on(ipc::ensure_tray(conn));
    }

    let _ = slint::set_xdg_app_id(APP_ID);
    let win = MainWindow::new().context("creating the main window")?;
    let watcher = Watcher::spawn(client, Duration::from_secs(3));
    let ctrl = ctrl::Ctrl::install(&win, rt.handle().clone(), watcher.clone(), conn);
    ctrl::spawn_forwarders(rt.handle(), &watcher);
    ctrl.show_page(&page);

    let mut cfg = tsg_desktop::config::Config::load();
    if !cfg.setup_done {
        cfg.setup_done = true;
        let _ = cfg.save();
    }

    win.show()?;
    #[cfg(feature = "dnd-test")]
    if let Ok(spec) = std::env::var("TSG_TEST_DROP") {
        dnd_test::run(&win, spec);
    }
    if let Some(dir) = std::env::var_os("TSG_SNAPSHOT") {
        snapshot_tabs(&win, PathBuf::from(dir));
    }
    slint::run_event_loop()?;
    Ok(())
}

/// Developer aid (`TSG_SNAPSHOT=<dir>`): render every tab to a PPM image and
/// exit. Works with `QT_QPA_PLATFORM=offscreen`, used for README screenshots.
fn snapshot_tabs(win: &MainWindow, dir: PathBuf) {
    let weak = win.as_weak();
    let step = std::rc::Rc::new(std::cell::Cell::new(0));
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(1500), move || {
        let Some(w) = weak.upgrade() else { return };
        let i = step.get();
        step.set(i + 1);
        // Step 0 lets the first snapshot arrive; then shoot tab (i-1) and
        // switch to tab i.
        if i > 0
            && let Ok(buf) = w.window().take_snapshot()
        {
            save_ppm(&dir.join(format!("tab{}.ppm", i - 1)), &buf);
        }
        if i >= 5 {
            let _ = slint::quit_event_loop();
            return;
        }
        let app = w.global::<App>();
        if i == 0
            && let Ok(id) = std::env::var("TSG_SNAPSHOT_SELECT")
        {
            app.set_selected_id(id.as_str().into());
            app.invoke_select_peer(id.as_str().into());
        }
        app.set_tab(i);
    });
    std::mem::forget(timer);
}

pub(crate) fn save_ppm(path: &std::path::Path, buf: &slint::SharedPixelBuffer<slint::Rgba8Pixel>) {
    let mut out = format!("P6\n{} {}\n255\n", buf.width(), buf.height()).into_bytes();
    for px in buf.as_slice() {
        out.extend_from_slice(&[px.r, px.g, px.b]);
    }
    let _ = std::fs::write(path, out);
}
