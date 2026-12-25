//! Development only (`--features shot`): after MD_READER_SHOT_MS, write the
//! window to the PNG named by MD_READER_SHOT and close it the normal way.

use crate::window::Window;
use adw::prelude::*;
use std::rc::Rc;
use std::time::Duration;

pub fn schedule(w: &Rc<Window>) {
    if std::env::var_os("MD_READER_TIME").is_some() {
        let frames = std::cell::Cell::new(0);
        w.window.add_tick_callback(move |_, _| {
            frames.set(frames.get() + 1);
            // The second tick comes after the first frame was drawn.
            if frames.get() < 2 {
                return gtk::glib::ControlFlow::Continue;
            }
            eprintln!("first frame after {} ms", since_process_start());
            gtk::glib::ControlFlow::Break
        });
    }
    let Ok(file) = std::env::var("MD_READER_SHOT") else { return };
    let number = |name: &str| std::env::var(name).ok().and_then(|v| v.parse::<f64>().ok());
    let delay = number("MD_READER_SHOT_MS").unwrap_or(1200.0) as u64;
    if let Some(y) = number("MD_READER_SCROLL") {
        let w = w.clone();
        glib_once(delay / 2, move || {
            if let Some(v) = w.view.vadjustment() {
                v.set_value(y);
            }
        });
    }
    // Click on the first character of some text, through the real hit test.
    if let Ok(text) = std::env::var("MD_READER_CLICK") {
        let w = w.clone();
        glib_once(delay / 2, move || {
            let start = w.view.buffer().start_iter();
            let flags = gtk::TextSearchFlags::TEXT_ONLY;
            let Some((at, _)) = start.forward_search(&text, flags, None) else { return };
            let place = w.view.iter_location(&at);
            let (x, y) = w.view.buffer_to_window_coords(
                gtk::TextWindowType::Widget,
                place.x() + place.width() / 2,
                place.y() + place.height() / 2,
            );
            // Back to surface coordinates, as a real event has them.
            let Some(native) = w.view.native() else { return };
            let point = gtk::graphene::Point::new(x as f32, y as f32);
            let Some(point) = w.view.compute_point(&native, &point) else { return };
            let (left, top) = native.surface_transform();
            w.click_on_surface(point.x() as f64 + left, point.y() as f64 + top);
        });
    }
    if let Ok(url) = std::env::var("MD_READER_FOLLOW") {
        let w = w.clone();
        glib_once(delay / 2, move || w.follow(&url));
    }
    let w = w.clone();
    glib_once(delay, move || {
        let window = &w.window;
        let paintable = gtk::WidgetPaintable::new(Some(window));
        let snapshot = gtk::Snapshot::new();
        paintable.snapshot(&snapshot, window.width() as f64, window.height() as f64);
        if let (Some(node), Some(renderer)) = (snapshot.to_node(), window.renderer()) {
            let _ = renderer.render_texture(node, None).save_to_png(file);
        }
        window.close();
    });
}

fn glib_once(ms: u64, f: impl FnOnce() + 'static) {
    gtk::glib::timeout_add_local_once(Duration::from_millis(ms), f);
}

/// From /proc, so that loading libraries is included.
fn since_process_start() -> i64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let fields = stat.rsplit(')').next().unwrap_or("").split_whitespace();
    let start: f64 = fields.clone().nth(19).and_then(|t| t.parse().ok()).unwrap_or(0.0);
    let uptime = std::fs::read_to_string("/proc/uptime").unwrap_or_default();
    let now: f64 = uptime.split(' ').next().and_then(|t| t.parse().ok()).unwrap_or(0.0);
    ((now - start / 100.0) * 1000.0) as i64
}
