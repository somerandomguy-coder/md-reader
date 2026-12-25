//! A small, safe, native Markdown reader.

mod policy;
mod render;
#[cfg(feature = "shot")]
mod shot;
mod state;
mod window;

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use state::State;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;
use window::Window;

const ID: &str = "local.mdreader.MdReader";

pub struct App {
    pub gtk: adw::Application,
    pub state: RefCell<State>,
    pub windows: RefCell<Vec<Rc<Window>>>,
    css: gtk::CssProvider,
    file: PathBuf,
}

impl App {
    pub fn save(&self) {
        if let Err(e) = self.state.borrow().save(&self.file) {
            eprintln!("md-reader: cannot save {}: {e}", self.file.display());
        }
    }

    pub fn zoom(&self, change: impl Fn(f64) -> f64) {
        let zoom = (change(self.state.borrow().zoom) * 10.0).round() / 10.0;
        self.state.borrow_mut().zoom = zoom.clamp(0.5, 3.0);
        self.apply_css();
        for w in self.windows.borrow().iter() {
            w.apply_zoom();
        }
        self.save();
    }

    fn apply_css(&self) {
        let zoom = self.state.borrow().zoom;
        self.css.load_from_string(&format!(
            "textview.document, textview.document text {{ background: none; }}
             textview.document {{ font-size: {:.3}em; }}
             window.reader {{ background-color: @view_bg_color; }}",
            1.08 * zoom
        ));
    }

    fn new_window(self: &Rc<Self>) -> Rc<Window> {
        let w = Window::new(self);
        self.windows.borrow_mut().push(w.clone());
        w
    }

    /// Started without a file: carry on where the last session stopped.
    fn activate(self: &Rc<Self>) {
        let open = self.windows.borrow().last().cloned();
        let w = open.unwrap_or_else(|| {
            let w = self.new_window();
            let last = self.state.borrow().recent.first().map(|r| r.path.clone());
            if let Some(path) = last.filter(|p| p.is_file()) {
                w.load(&path, None);
            }
            w
        });
        self.present(&w);
    }

    fn open(self: &Rc<Self>, files: &[gio::File]) {
        for file in files {
            let path = file.path();
            let windows = self.windows.borrow().clone();
            let showing = windows.iter().find(|w| path.is_some() && *w.path.borrow() == path);
            if let Some(w) = showing {
                self.present(w);
                continue;
            }
            let empty = windows.iter().find(|w| w.path.borrow().is_none()).cloned();
            let w = empty.unwrap_or_else(|| self.new_window());
            match path {
                Some(path) => {
                    w.load(&path, None);
                }
                None => w.toast("Only files on this computer can be opened"),
            }
            self.present(&w);
        }
    }

    fn present(&self, w: &Rc<Window>) {
        w.window.present();
        #[cfg(feature = "shot")]
        shot::schedule(w);
    }
}

fn main() -> glib::ExitCode {
    #[allow(unused_mut)]
    let mut flags = gio::ApplicationFlags::HANDLES_OPEN;
    #[cfg(feature = "shot")]
    {
        flags |= gio::ApplicationFlags::NON_UNIQUE;
    }
    let gtk = adw::Application::builder().application_id(ID).flags(flags).build();
    let app: Rc<RefCell<Option<Rc<App>>>> = Rc::default();

    let slot = app.clone();
    gtk.connect_startup(move |gtk| {
        let file = State::file();
        let app = Rc::new(App {
            gtk: gtk.clone(),
            state: RefCell::new(State::load(&file)),
            windows: RefCell::default(),
            css: gtk::CssProvider::new(),
            file,
        });
        app.apply_css();
        if let Some(display) = gdk::Display::default() {
            let priority = gtk::STYLE_PROVIDER_PRIORITY_APPLICATION;
            gtk::style_context_add_provider_for_display(&display, &app.css, priority);
        }
        let weak = Rc::downgrade(&app);
        adw::StyleManager::default().connect_dark_notify(move |_| {
            let weak = weak.clone();
            // Let the new theme reach the widgets first.
            glib::timeout_add_local_once(Duration::from_millis(50), move || {
                if let Some(app) = weak.upgrade() {
                    let windows = app.windows.borrow().clone();
                    windows.iter().for_each(|w| w.restyle());
                }
            });
        });
        for (action, keys) in [
            ("win.open", &["<Ctrl>o"][..]),
            ("win.close", &["<Ctrl>w", "<Ctrl>q"]),
            ("win.find", &["<Ctrl>f"]),
            ("win.find-next", &["<Ctrl>g", "F3"]),
            ("win.find-previous", &["<Ctrl><Shift>g", "<Shift>F3"]),
            ("win.zoom-in", &["<Ctrl>plus", "<Ctrl>equal", "<Ctrl>KP_Add"]),
            ("win.zoom-out", &["<Ctrl>minus", "<Ctrl>KP_Subtract"]),
            ("win.zoom-reset", &["<Ctrl>0", "<Ctrl>KP_0"]),
            ("win.back", &["<Alt>Left"]),
        ] {
            gtk.set_accels_for_action(action, keys);
        }
        slot.replace(Some(app));
    });
    let slot = app.clone();
    gtk.connect_activate(move |_| {
        let app = slot.borrow().clone();
        app.iter().for_each(|a| a.activate());
    });
    let slot = app.clone();
    gtk.connect_open(move |_, files, _| {
        let app = slot.borrow().clone();
        app.iter().for_each(|a| a.open(files));
    });
    gtk.run()
}
