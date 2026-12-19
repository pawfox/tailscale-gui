//! Developer self-test for drag & drop onto a device (`--features dnd-test`).
//!
//! `TSG_TEST_DROP="<device id>|<out dir>|<file>[|<file>…]"` selects the
//! device, then feeds drag events into the window exactly the way Slint's Qt
//! backend does for a drag coming from Dolphin, and snapshots each stage.
//! Results are printed to stderr.

use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use i_slint_core::api::LogicalPosition;
use i_slint_core::data_transfer::DataTransfer;
use i_slint_core::input::BackendDragEvent;
use i_slint_core::items::{AllowedDragActions, DragAction, DropEvent};
use i_slint_core::window::WindowInner;
use slint::ComponentHandle;

use crate::{App, MainWindow};

fn event(data: DataTransfer, x: f32, y: f32) -> DropEvent {
    let mut e = DropEvent::default();
    e.data = data;
    e.position = LogicalPosition::new(x, y);
    e.proposed_action = DragAction::Move; // what Dolphin proposes without modifiers
    e
}

pub fn run(win: &MainWindow, spec: String) {
    let mut parts = spec.split('|');
    let device = parts.next().unwrap_or_default().to_string();
    let out = PathBuf::from(parts.next().unwrap_or("."));
    let files: Vec<String> = parts.map(str::to_string).collect();
    let allowed = AllowedDragActions { copy: true, move_: true, link: true };
    let weak = win.as_weak();
    let step = Rc::new(Cell::new(0));
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(700), move || {
        let Some(w) = weak.upgrade() else { return };
        let inner = WindowInner::from_pub(w.window());
        let app = w.global::<App>();
        let size = w.window().size().to_logical(w.window().scale_factor());
        // Somewhere in the device details pane (right of the 300px list).
        let (x, y) = (size.width * 0.7, size.height * 0.55);
        let snap = |name: &str| {
            if let Ok(buf) = w.window().take_snapshot() {
                crate::save_ppm(&out.join(format!("{name}.ppm")), &buf);
            }
        };
        let i = step.get();
        step.set(i + 1);
        match i {
            0 => {}
            1 => {
                app.set_tab(0);
                app.set_selected_id(device.as_str().into());
                app.invoke_select_peer(device.as_str().into());
            }
            2 => {
                snap("dnd-0-idle");
                let mut text = DataTransfer::default();
                text.set_plain_text("just some text".into());
                let r = inner.process_drag_event(BackendDragEvent::Move { event: event(text, x, y), allowed });
                eprintln!("DND text drag over details: {r:?}");
                inner.process_drag_event(BackendDragEvent::Leave);
            }
            3 => {
                let mut data = DataTransfer::default();
                data.set_file_paths(files.iter().cloned());
                let r = inner.process_drag_event(BackendDragEvent::Move { event: event(data, x, y), allowed });
                eprintln!("DND file drag over details: {r:?}");
                let r = inner.process_drag_event(BackendDragEvent::Move { event: event(
                    { let mut d = DataTransfer::default(); d.set_file_paths(files.iter().cloned()); d },
                    size.width * 0.1, y), allowed });
                eprintln!("DND file drag over device list: {r:?}");
                let mut data = DataTransfer::default();
                data.set_file_paths(files.iter().cloned());
                inner.process_drag_event(BackendDragEvent::Move { event: event(data, x, y), allowed });
            }
            4 => {
                snap("dnd-1-hover");
                let mut data = DataTransfer::default();
                data.set_file_paths(files.iter().cloned());
                let r = inner.process_drag_event(BackendDragEvent::Drop { event: event(data, x, y), allowed });
                eprintln!("DND drop on details: {r:?}");
            }
            5 => {
                snap("dnd-2-sending");
                if std::env::var_os("TSG_TEST_DROP_CANCEL").is_some() {
                    app.invoke_cancel_drop();
                    eprintln!("DND after cancel: busy={} status={}", app.get_drop_busy(), app.get_drop_status());
                }
            }
            6..=12 => {
                if !app.get_drop_busy() {
                    eprintln!("DND status: {}", app.get_drop_status());
                    snap("dnd-3-done");
                    step.set(13);
                }
            }
            _ => {
                eprintln!("DND final status: busy={} status={}", app.get_drop_busy(), app.get_drop_status());
                let _ = slint::quit_event_loop();
            }
        }
    });
    std::mem::forget(timer);
}
