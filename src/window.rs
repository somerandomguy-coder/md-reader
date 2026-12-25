//! One reader window.

use crate::policy::{self, Target};
use crate::render::{self, Doc, Style, MAX_INDENT};
use crate::App;
use adw::prelude::*;
use gtk::{gdk, gio, glib, graphene, pango};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

const COLUMN: f64 = 820.0;
const INDENT: i32 = 26;
/// How far the pointer may move, in pixels, for a press to still be a click.
const CLICK_SLACK: f64 = 8.0;

/// Something in the text that reacts to a click.
enum Hit {
    Link(String),
    Task(usize),
    Folder(PathBuf),
}

pub struct Window {
    pub app: Rc<App>,
    pub window: adw::ApplicationWindow,
    title: adw::WindowTitle,
    stack: gtk::Stack,
    scroll: gtk::ScrolledWindow,
    clamp: adw::ClampScrollable,
    pub view: gtk::TextView,
    toasts: adw::ToastOverlay,
    search: gtk::SearchBar,
    entry: gtk::SearchEntry,
    menu: gtk::MenuButton,
    doc: RefCell<Doc>,
    source: RefCell<String>,
    /// Paths in the text that exist: where they are, and the folder.
    folders: RefCell<Vec<(i32, i32, PathBuf)>>,
    pub path: RefCell<Option<PathBuf>>,
    history: RefCell<Vec<PathBuf>>,
    monitor: RefCell<Option<gio::FileMonitor>>,
    /// Set while a new document is being laid out and scrolled into place, so
    /// the passing scroll offsets are not taken for the reading position.
    settling: Cell<u32>,
    generation: Cell<u32>,
    save_pending: Cell<bool>,
    reload_pending: Cell<bool>,
}

impl Window {
    pub fn new(app: &Rc<App>) -> Rc<Window> {
        let title = adw::WindowTitle::new("Markdown Reader", "");
        let header = adw::HeaderBar::new();
        header.set_title_widget(Some(&title));
        let back = gtk::Button::from_icon_name("go-previous-symbolic");
        back.set_tooltip_text(Some("Back (Alt+Left)"));
        back.set_action_name(Some("win.back"));
        let open = gtk::Button::from_icon_name("document-open-symbolic");
        open.set_tooltip_text(Some("Open (Ctrl+O)"));
        open.set_action_name(Some("win.open"));
        let menu = gtk::MenuButton::new();
        menu.set_icon_name("open-menu-symbolic");
        menu.set_tooltip_text(Some("Recent files and more"));
        let find = gtk::ToggleButton::new();
        find.set_icon_name("edit-find-symbolic");
        find.set_tooltip_text(Some("Find (Ctrl+F)"));
        header.pack_start(&open);
        header.pack_start(&back);
        header.pack_end(&menu);
        header.pack_end(&find);

        let view = gtk::TextView::builder()
            .editable(false)
            .cursor_visible(false)
            .wrap_mode(gtk::WrapMode::WordChar)
            .left_margin(28)
            .right_margin(28)
            .top_margin(20)
            .bottom_margin(60)
            .pixels_inside_wrap(4)
            .pixels_below_lines(3)
            .build();
        view.add_css_class("document");
        let clamp = adw::ClampScrollable::builder().child(&view).build();
        let scroll = gtk::ScrolledWindow::builder().child(&clamp).vexpand(true).build();

        let entry = gtk::SearchEntry::builder().hexpand(true).width_request(320).build();
        let search = gtk::SearchBar::builder().child(&entry).build();
        search.connect_entry(&entry);
        find.bind_property("active", &search, "search-mode-enabled")
            .bidirectional()
            .sync_create()
            .build();

        let empty = adw::StatusPage::builder()
            .icon_name("text-x-generic-symbolic")
            .title("No document open")
            .build();
        let button = gtk::Button::builder()
            .label("Open a File")
            .action_name("win.open")
            .halign(gtk::Align::Center)
            .css_classes(["pill", "suggested-action"])
            .build();
        empty.set_child(Some(&button));

        let stack = gtk::Stack::new();
        stack.add_named(&empty, Some("empty"));
        stack.add_named(&scroll, Some("document"));
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&stack));
        let layout = adw::ToolbarView::new();
        layout.add_top_bar(&header);
        layout.add_top_bar(&search);
        layout.set_content(Some(&toasts));

        let window = {
            let state = app.state.borrow();
            adw::ApplicationWindow::builder()
                .application(&app.gtk)
                .title("Markdown Reader")
                .default_width(state.width)
                .default_height(state.height)
                .maximized(state.maximized)
                .content(&layout)
                .build()
        };
        window.add_css_class("reader");

        let this = Rc::new(Window {
            app: app.clone(),
            window,
            title,
            stack,
            scroll,
            clamp,
            view,
            toasts,
            search,
            entry,
            menu,
            doc: RefCell::default(),
            source: RefCell::default(),
            folders: RefCell::default(),
            path: RefCell::default(),
            history: RefCell::default(),
            monitor: RefCell::default(),
            settling: Cell::default(),
            generation: Cell::default(),
            save_pending: Cell::default(),
            reload_pending: Cell::default(),
        });
        this.actions();
        this.events();
        this.apply_zoom();
        this.update_menu();
        this
    }

    fn action(self: &Rc<Self>, name: &str, run: impl Fn(&Rc<Self>) + 'static) -> gio::SimpleAction {
        let action = gio::SimpleAction::new(name, None);
        let weak = Rc::downgrade(self);
        action.connect_activate(move |_, _| {
            if let Some(w) = weak.upgrade() {
                run(&w);
            }
        });
        self.window.add_action(&action);
        action
    }

    fn actions(self: &Rc<Self>) {
        self.action("open", |w| w.choose_file());
        self.action("close", |w| w.window.close());
        self.action("find", |w| {
            w.search.set_search_mode(true);
            w.entry.grab_focus();
        });
        self.action("find-next", |w| w.find(true, false));
        self.action("find-previous", |w| w.find(false, false));
        self.action("zoom-in", |w| w.app.zoom(|z| z + 0.1));
        self.action("zoom-out", |w| w.app.zoom(|z| z - 0.1));
        self.action("zoom-reset", |w| w.app.zoom(|_| 1.0));
        self.action("back", |w| {
            let previous = w.history.borrow_mut().pop();
            if let Some(path) = previous {
                w.load(&path, None);
            }
            w.update_back();
        })
        .set_enabled(false);
        self.action("clear-recent", |w| {
            w.app.state.borrow_mut().recent.clear();
            w.app.save();
            w.update_menu();
        });
        let recent = gio::SimpleAction::new("recent", Some(glib::VariantTy::STRING));
        let weak = Rc::downgrade(self);
        recent.connect_activate(move |_, value| {
            let path = value.and_then(|v| v.str()).map(PathBuf::from);
            if let (Some(w), Some(path)) = (weak.upgrade(), path) {
                w.go_to(&path, None);
            }
        });
        self.window.add_action(&recent);
    }

    fn events(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        self.window.connect_close_request(move |_| {
            if let Some(w) = weak.upgrade() {
                w.remember();
                w.app.save();
                w.app.windows.borrow_mut().retain(|other| !Rc::ptr_eq(other, &w));
            }
            glib::Propagation::Proceed
        });

        let weak = Rc::downgrade(self);
        self.window.connect_is_active_notify(move |window| {
            if let Some(w) = weak.upgrade().filter(|_| window.is_active()) {
                w.update_menu();
            }
        });

        // Raw events, not a GestureClick: the text view cancels that one as soon
        // as the pointer moves enough to select a single character.
        let mouse = gtk::EventControllerLegacy::new();
        mouse.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        let pressed = Cell::new(None);
        let last_click = Cell::new(0u32);
        mouse.connect_event(move |_, event| {
            use gdk::EventType::{ButtonPress, ButtonRelease, TouchBegin, TouchEnd};
            let kind = event.event_type();
            if !matches!(kind, ButtonPress | ButtonRelease | TouchBegin | TouchEnd) {
                return glib::Propagation::Proceed;
            }
            let button = event.downcast_ref::<gdk::ButtonEvent>().map_or(1, |e| e.button());
            let Some((x, y)) = event.position().filter(|_| button == 1) else {
                return glib::Propagation::Proceed;
            };
            if matches!(kind, ButtonPress | TouchBegin) {
                pressed.set(Some((x, y)));
                return glib::Propagation::Proceed;
            }
            let Some((from_x, from_y)) = pressed.take() else { return glib::Propagation::Proceed };
            let moved = (x - from_x).hypot(y - from_y);
            // The second half of a double click selects a word instead.
            let double = event.time().wrapping_sub(last_click.replace(event.time())) < 350;
            if moved <= CLICK_SLACK && !double {
                let weak = weak.clone();
                // Once GTK is done with the event itself.
                glib::idle_add_local_once(move || {
                    if let Some(w) = weak.upgrade() {
                        w.click_on_surface(from_x, from_y);
                    }
                });
            }
            glib::Propagation::Proceed
        });
        self.view.add_controller(mouse);

        let motion = gtk::EventControllerMotion::new();
        let weak = Rc::downgrade(self);
        motion.connect_motion(move |_, x, y| {
            let Some(w) = weak.upgrade() else { return };
            let hit = w.hit(x, y);
            w.view.set_cursor_from_name(Some(if hit.is_some() { "pointer" } else { "text" }));
            let tip = hit.and_then(|hit| match hit {
                Hit::Link(url) => Some(match policy::classify(&url, &w.base()) {
                    Target::External { url, .. } => shorten(&url, 200),
                    Target::Document(path, _) => path.display().to_string(),
                    Target::Anchor(a) => format!("#{a}"),
                    Target::Blocked(why) => why.to_owned(),
                }),
                Hit::Folder(path) => Some(format!("Open a terminal in {}", path.display())),
                Hit::Task(_) => None,
            });
            if w.view.tooltip_text().as_deref() != tip.as_deref() {
                w.view.set_tooltip_text(tip.as_deref());
            }
        });
        self.view.add_controller(motion);

        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            let Some(w) = weak.upgrade() else { return glib::Propagation::Proceed };
            if key != gdk::Key::space {
                return glib::Propagation::Proceed;
            }
            let v = w.scroll.vadjustment();
            let page = v.page_size() * 0.9;
            let up = modifiers.contains(gdk::ModifierType::SHIFT_MASK);
            v.set_value(v.value() + if up { -page } else { page });
            glib::Propagation::Stop
        });
        self.view.add_controller(keys);

        let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        let press = gtk::GestureClick::new();
        let typed = gtk::EventControllerKey::new();
        let controllers: [&gtk::EventController; 3] =
            [wheel.upcast_ref(), press.upcast_ref(), typed.upcast_ref()];
        for controller in controllers {
            controller.set_propagation_phase(gtk::PropagationPhase::Capture);
        }
        let weak = Rc::downgrade(self);
        wheel.connect_scroll(move |_, _, _| {
            weak.upgrade().iter().for_each(|w| w.release());
            glib::Propagation::Proceed
        });
        let weak = Rc::downgrade(self);
        press.connect_pressed(move |_, _, _, _| {
            weak.upgrade().iter().for_each(|w| w.release());
        });
        let weak = Rc::downgrade(self);
        typed.connect_key_pressed(move |_, _, _, _| {
            weak.upgrade().iter().for_each(|w| w.release());
            glib::Propagation::Proceed
        });
        self.scroll.add_controller(wheel);
        self.scroll.add_controller(press);
        self.scroll.add_controller(typed);

        // Save the position a moment after scrolling, in case we get killed.
        let weak = Rc::downgrade(self);
        self.scroll.vadjustment().connect_value_changed(move |_| {
            let Some(w) = weak.upgrade() else { return };
            if w.settling.get() > 0 || w.save_pending.replace(true) {
                return;
            }
            let weak = weak.clone();
            glib::timeout_add_local_once(Duration::from_secs(2), move || {
                if let Some(w) = weak.upgrade() {
                    w.save_pending.set(false);
                    w.remember();
                    w.app.save();
                }
            });
        });

        let weak = Rc::downgrade(self);
        self.entry.connect_search_changed(move |_| {
            if let Some(w) = weak.upgrade() {
                w.find(true, true);
            }
        });
        let weak = Rc::downgrade(self);
        self.entry.connect_activate(move |_| {
            if let Some(w) = weak.upgrade() {
                w.find(true, false);
            }
        });
        let weak = Rc::downgrade(self);
        self.entry.connect_next_match(move |_| {
            if let Some(w) = weak.upgrade() {
                w.find(true, false);
            }
        });
        let weak = Rc::downgrade(self);
        self.entry.connect_previous_match(move |_| {
            if let Some(w) = weak.upgrade() {
                w.find(false, false);
            }
        });
    }

    fn base(&self) -> PathBuf {
        let path = self.path.borrow();
        path.as_deref().and_then(Path::parent).unwrap_or(Path::new("/")).to_owned()
    }

    pub fn toast(&self, text: &str) {
        let toast = adw::Toast::new(&glib::markup_escape_text(text));
        self.toasts.add_toast(toast);
    }

    // ---- documents ----

    fn choose_file(self: &Rc<Self>) {
        let filter = gtk::FileFilter::new();
        filter.set_name(Some("Markdown"));
        filter.add_mime_type("text/markdown");
        for ext in ["md", "markdown", "mdown", "mkd", "mkdn"] {
            filter.add_suffix(ext);
        }
        let all = gtk::FileFilter::new();
        all.set_name(Some("All files"));
        all.add_pattern("*");
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        filters.append(&all);
        let dialog = gtk::FileDialog::builder().title("Open").filters(&filters).build();
        if self.path.borrow().is_some() {
            dialog.set_initial_folder(Some(&gio::File::for_path(self.base())));
        }
        let w = self.clone();
        glib::spawn_future_local(async move {
            if let Ok(file) = dialog.open_future(Some(&w.window)).await {
                match file.path() {
                    Some(path) => w.go_to(&path, None),
                    None => w.toast("Only files on this computer can be opened"),
                }
            }
        });
    }

    /// Open a document and leave the current one in the history.
    pub fn go_to(self: &Rc<Self>, path: &Path, anchor: Option<&str>) {
        let previous = self.path.borrow().clone();
        if self.load(path, anchor) {
            if let Some(previous) = previous.filter(|p| p != path) {
                self.history.borrow_mut().push(previous);
            }
        }
        self.update_back();
    }

    fn update_back(&self) {
        if let Some(action) = self.window.lookup_action("back") {
            if let Ok(action) = action.downcast::<gio::SimpleAction>() {
                action.set_enabled(!self.history.borrow().is_empty());
            }
        }
    }

    /// Show `path`, at `anchor` or where it was last left. False if unreadable.
    pub fn load(self: &Rc<Self>, path: &Path, anchor: Option<&str>) -> bool {
        let source = match policy::read_document(path) {
            Ok(source) => source,
            Err(why) => {
                self.toast(&why);
                return false;
            }
        };
        self.remember();
        let position = self.app.state.borrow().position(path);
        self.path.replace(Some(path.to_owned()));
        self.show(source);
        let target = anchor.and_then(|a| self.doc.borrow().anchors.get(a).copied());
        self.settle_at(target.unwrap_or(position));

        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let folder = path.parent().unwrap_or(Path::new("/")).display().to_string();
        let home = glib::home_dir().display().to_string();
        let folder = match folder.strip_prefix(&home) {
            Some(rest) => format!("~{rest}"),
            None => folder,
        };
        self.title.set_title(&name);
        self.title.set_subtitle(&folder);
        self.window.set_title(Some(&name));
        self.stack.set_visible_child_name("document");
        self.view.grab_focus();
        self.watch(path);
        self.app.state.borrow_mut().touch(path, position);
        self.app.save();
        self.update_menu();
        true
    }

    /// Reload when the file changes on disk.
    fn watch(self: &Rc<Self>, path: &Path) {
        let monitor = gio::File::for_path(path)
            .monitor_file(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE)
            .ok();
        if let Some(monitor) = &monitor {
            let weak = Rc::downgrade(self);
            monitor.connect_changed(move |_, _, _, _| {
                let Some(w) = weak.upgrade() else { return };
                if w.reload_pending.replace(true) {
                    return;
                }
                let weak = weak.clone();
                glib::timeout_add_local_once(Duration::from_millis(200), move || {
                    if let Some(w) = weak.upgrade() {
                        w.reload_pending.set(false);
                        w.reload();
                    }
                });
            });
        }
        if let Some(old) = self.monitor.replace(monitor) {
            old.cancel();
        }
    }

    fn reload(self: &Rc<Self>) {
        let Some(path) = self.path.borrow().clone() else { return };
        // Editors may briefly remove the file while saving; keep what we have.
        let Ok(source) = policy::read_document(&path) else { return };
        if source != *self.source.borrow() {
            let position = self.position();
            self.show(source);
            self.settle_at(position);
        }
    }

    /// Fill a fresh buffer and only then attach it, so nothing is laid out twice.
    fn show(self: &Rc<Self>, source: String) {
        let doc = render::render(&source);
        let buffer = gtk::TextBuffer::new(None);
        buffer.set_enable_undo(false);
        buffer.set_text(&doc.text);
        let mut tags = HashMap::new();
        // Table order decides priority: later tags win.
        for style in all_styles() {
            let tag = self.tag(style);
            buffer.tag_table().add(&tag);
            tags.insert(style, tag);
        }
        for span in &doc.spans {
            if let Some(tag) = tags.get(&span.style) {
                buffer.apply_tag(
                    tag,
                    &buffer.iter_at_offset(span.start),
                    &buffer.iter_at_offset(span.end),
                );
            }
        }
        let (base, home) = (self.base(), glib::home_dir());
        let mut folders = Vec::new();
        for p in &doc.paths {
            if let Some(folder) = policy::find_folder(&p.path, &base, &home) {
                let (start, end) = (buffer.iter_at_offset(p.start), buffer.iter_at_offset(p.end));
                buffer.apply_tag(&tags[&Style::Link], &start, &end);
                folders.push((p.start, p.end, folder));
            }
        }
        self.folders.replace(folders);
        self.view.set_buffer(Some(&buffer));
        self.add_images(&buffer, &doc);
        self.doc.replace(doc);
        self.source.replace(source);
    }

    fn tag(&self, style: Style) -> gtk::TextTag {
        // From the real text colour, not from the light/dark setting: custom
        // themes do not always follow it.
        let text = self.view.color();
        let light_text = 0.3 * text.red() + 0.59 * text.green() + 0.11 * text.blue() > 0.5;
        let faded = |alpha| gdk::RGBA::new(text.red(), text.green(), text.blue(), alpha);
        let (grey, dim) = (faded(if light_text { 0.09 } else { 0.06 }), faded(0.6));
        let link = if light_text { "#78aeed" } else { "#1a5fb4" };
        let link = gdk::RGBA::parse(link).unwrap_or(text);
        let tag = gtk::TextTag::new(None);
        match style {
            Style::Heading(level) => {
                let scale = [1.9, 1.5, 1.25, 1.1, 1.0, 1.0][(level.clamp(1, 6) - 1) as usize];
                tag.set_scale(scale);
                tag.set_weight(700);
                tag.set_pixels_above_lines(if level < 3 { 10 } else { 6 });
                if level == 6 {
                    tag.set_foreground_rgba(Some(&dim));
                }
            }
            Style::Bold => tag.set_weight(700),
            Style::Italic => tag.set_style(pango::Style::Italic),
            Style::Strike => tag.set_strikethrough(true),
            Style::Code => {
                tag.set_family(Some("monospace"));
                tag.set_scale(0.92);
                tag.set_background_rgba(Some(&grey));
            }
            Style::CodeBlock => {
                tag.set_family(Some("monospace"));
                tag.set_scale(0.92);
                tag.set_paragraph_background_rgba(Some(&grey));
                // An indent, not a margin: the background starts at the margin.
                tag.set_indent(14);
                tag.set_pixels_below_lines(0);
                tag.set_pixels_inside_wrap(0);
            }
            Style::CodeTop => tag.set_pixels_above_lines(10),
            Style::CodeBottom => tag.set_pixels_below_lines(10),
            Style::Table => {
                tag.set_family(Some("monospace"));
                tag.set_scale(0.92);
                tag.set_wrap_mode(gtk::WrapMode::None);
                tag.set_pixels_below_lines(0);
            }
            Style::Quote | Style::Dim => tag.set_foreground_rgba(Some(&dim)),
            Style::Link => {
                tag.set_foreground_rgba(Some(&link));
                tag.set_underline(pango::Underline::Single);
            }
            Style::Gap => {
                tag.set_scale(0.45);
                tag.set_pixels_below_lines(0);
            }
            Style::Marker => {
                tag.set_indent(-INDENT);
                let mut stops = pango::TabArray::new(1, true);
                stops.set_tab(0, pango::TabAlign::Left, INDENT);
                tag.set_tabs(Some(&stops));
            }
            Style::Indent(_) => {
                tag.set_accumulative_margin(true);
                tag.set_left_margin(INDENT);
            }
        }
        tag
    }

    /// Put local images in place. They are decoded off the main thread.
    fn add_images(self: &Rc<Self>, buffer: &gtk::TextBuffer, doc: &Doc) {
        let (base, home) = (self.base(), glib::home_dir());
        let mut jobs = Vec::new();
        // A document can repeat images; bound what they cost together.
        let mut pixels = 0;
        for image in &doc.images {
            let mut start = buffer.iter_at_offset(image.at);
            let mut end = buffer.iter_at_offset(image.at + 1);
            buffer.delete(&mut start, &mut end);
            // One character out, one in: later offsets stay valid.
            let anchor = buffer.create_child_anchor(&mut start);
            let found = policy::find_image(&image.dest, &base, &home)
                .filter(|(_, w, h)| pixels + w * h <= 150_000_000);
            let Some((path, w, h)) = found else {
                let name = if image.alt.trim().is_empty() { &image.dest } else { &image.alt };
                let label = gtk::Label::new(Some(&format!("[image not shown: {}]", shorten(name, 80))));
                label.add_css_class("dim-label");
                self.view.add_child_at_anchor(&label, &anchor);
                continue;
            };
            pixels += w * h;
            let scale = (COLUMN - 60.0).min(w as f64) / w as f64;
            let picture = gtk::Picture::new();
            picture.set_can_shrink(true);
            picture.set_size_request(
                (w as f64 * scale).max(1.0) as i32,
                (h as f64 * scale).clamp(1.0, 10_000.0) as i32,
            );
            picture.set_alternative_text(Some(&image.alt));
            if !image.alt.is_empty() {
                picture.set_tooltip_text(Some(&image.alt));
            }
            self.view.add_child_at_anchor(&picture, &anchor);
            jobs.push((picture, path));
        }
        if jobs.is_empty() {
            return;
        }
        glib::spawn_future_local(async move {
            for (picture, path) in jobs {
                // Gone already if another document was opened meanwhile.
                if picture.root().is_none() {
                    return;
                }
                let texture = gio::spawn_blocking(move || gdk::Texture::from_filename(path)).await;
                if let Ok(Ok(texture)) = texture {
                    picture.set_paintable(Some(&texture));
                }
            }
        });
    }

    /// Colours depend on light or dark.
    pub fn restyle(self: &Rc<Self>) {
        if self.path.borrow().is_some() {
            let position = self.position();
            let source = self.source.take();
            self.show(source);
            self.settle_at(position);
        }
    }

    // ---- position ----

    fn position(&self) -> i32 {
        if self.scroll.vadjustment().value() < 1.0 {
            return 0;
        }
        let top = self.view.visible_rect().y();
        let mut iter = self.view.line_at_y(top).0;
        // Within a wrapped paragraph, find the first line still in view.
        loop {
            let place = self.view.iter_location(&iter);
            let mut next = iter;
            if place.y() + place.height() > top
                || !self.view.forward_display_line(&mut next)
                || next.offset() <= iter.offset()
            {
                return iter.offset();
            }
            iter = next;
        }
    }

    /// Hold `offset` at the top of a freshly shown document until GTK has
    /// finished laying it out, which for a long one takes many frames. Lines
    /// above get their real height meanwhile, so one jump would drift away.
    /// Ends early when the user takes over (see `events`).
    fn settle_at(self: &Rc<Self>, offset: i32) {
        self.settling.set(self.settling.get() + 1);
        let generation = self.generation.get() + 1;
        self.generation.set(generation);
        self.view.set_opacity(0.0);
        let weak = Rc::downgrade(self);
        let (calm, last) = (Cell::new(0), Cell::new((0.0, 0.0)));
        self.view.add_tick_callback(move |view, _| {
            let Some(w) = weak.upgrade() else { return glib::ControlFlow::Break };
            if w.generation.get() == generation {
                let v = w.scroll.vadjustment();
                if view.height() < 2 || v.page_size() < 2.0 {
                    return glib::ControlFlow::Continue;
                }
                if offset > 0 {
                    let y = view.iter_location(&view.buffer().iter_at_offset(offset)).y();
                    let (_, y) = view.buffer_to_window_coords(gtk::TextWindowType::Widget, 0, y);
                    if y != 0 {
                        v.set_value(v.value() + y as f64);
                    }
                } else {
                    v.set_value(0.0);
                }
                view.set_opacity(1.0);
                let now = (v.value(), v.upper());
                calm.set(if last.replace(now) == now { calm.get() + 1 } else { 0 });
                if calm.get() < 12 {
                    return glib::ControlFlow::Continue;
                }
            }
            w.settling.set(w.settling.get() - 1);
            glib::ControlFlow::Break
        });
    }

    /// The user is scrolling: stop holding the restored position.
    fn release(&self) {
        if self.settling.get() > 0 {
            self.generation.set(self.generation.get() + 1);
            self.view.set_opacity(1.0);
        }
    }

    fn scroll_to(&self, offset: i32) {
        let buffer = self.view.buffer();
        let place = buffer.iter_at_offset(offset);
        let mark = match buffer.mark("place") {
            Some(mark) => {
                buffer.move_mark(&mark, &place);
                mark
            }
            None => buffer.create_mark(Some("place"), &place, true),
        };
        // Unlike scroll_to_iter, this waits for the text to be laid out.
        self.view.scroll_to_mark(&mark, 0.0, true, 0.0, 0.0);
    }

    /// Note the reading position and window size in the shared state.
    pub fn remember(&self) {
        let mut state = self.app.state.borrow_mut();
        state.maximized = self.window.is_maximized();
        if !state.maximized && self.window.width() > 0 {
            let (w, h) = self.window.default_size();
            (state.width, state.height) = (w, h);
        }
        if self.settling.get() == 0 {
            if let Some(path) = &*self.path.borrow() {
                state.set_position(path, self.position());
            }
        }
    }

    // ---- links ----

    fn hit(&self, x: f64, y: f64) -> Option<Hit> {
        let (x, y) =
            self.view.window_to_buffer_coords(gtk::TextWindowType::Widget, x as i32, y as i32);
        let at = self.view.iter_at_location(x, y)?.offset();
        let doc = self.doc.borrow();
        if let Some(url) = doc.link_at(at) {
            return Some(Hit::Link(url.to_owned()));
        }
        if let Some(i) = doc.tasks.iter().position(|t| (t.at - 2..=t.at + 1).contains(&at)) {
            return Some(Hit::Task(i));
        }
        let folders = self.folders.borrow();
        let found = folders.iter().find(|(start, end, _)| (*start..*end).contains(&at));
        found.map(|(_, _, path)| Hit::Folder(path.clone()))
    }

    /// Events carry positions within the surface, which includes the shadow.
    pub fn click_on_surface(self: &Rc<Self>, x: f64, y: f64) {
        let Some(native) = self.view.native() else { return };
        let (left, top) = native.surface_transform();
        let point = graphene::Point::new((x - left) as f32, (y - top) as f32);
        let Some(point) = native.compute_point(&self.view, &point) else { return };
        let (x, y) = (point.x() as f64, point.y() as f64);
        if self.hit(x, y).is_none() {
            return;
        }
        // Drop the character or two that a shaky click selected.
        let buffer = self.view.buffer();
        if let Some((start, end)) = buffer.selection_bounds() {
            if end.offset() - start.offset() > 3 {
                return;
            }
            buffer.place_cursor(&start);
        }
        self.click(x, y);
    }

    fn click(self: &Rc<Self>, x: f64, y: f64) {
        match self.hit(x, y) {
            Some(Hit::Link(url)) => self.follow(&url),
            Some(Hit::Task(i)) => self.toggle(i),
            Some(Hit::Folder(path)) => self.open_terminal(&path),
            None => {}
        }
    }

    /// Tick or clear a checkbox, in the file and on screen.
    fn toggle(self: &Rc<Self>, index: usize) {
        let Some(path) = self.path.borrow().clone() else { return };
        let Some(task) = self.doc.borrow().tasks.get(index).cloned() else { return };
        let done = !task.done;
        let saved = policy::set_task(&path, &self.source.borrow(), task.source, done);
        if let Err(why) = saved {
            self.toast(&why);
            self.reload();
            return;
        }
        // The file watcher sees the same text we have, so it will not reload.
        let new = if done { "x" } else { " " };
        self.source.borrow_mut().replace_range(task.source..task.source + 1, new);
        if let Some(task) = self.doc.borrow_mut().tasks.get_mut(index) {
            task.done = done;
        }
        // Insert behind the old box, then delete it: the new one keeps its style.
        let buffer = self.view.buffer();
        buffer.insert(&mut buffer.iter_at_offset(task.at + 1), if done { "☑" } else { "☐" });
        buffer.delete(
            &mut buffer.iter_at_offset(task.at),
            &mut buffer.iter_at_offset(task.at + 1),
        );
    }

    /// The folder is passed as one argument, never through a shell.
    fn open_terminal(&self, folder: &Path) {
        let terminals: [(&str, &[&str], &str); 5] = [
            ("ghostty", &["--gtk-single-instance=false"], "--working-directory="),
            ("ptyxis", &["--new-window"], "--working-directory="),
            ("kgx", &[], "--working-directory="),
            ("gnome-terminal", &[], "--working-directory="),
            ("konsole", &["--workdir"], ""),
        ];
        for (name, options, prefix) in terminals {
            let Some(program) = glib::find_program_in_path(name) else { continue };
            let mut last = OsString::from(prefix);
            last.push(folder);
            let mut line = vec![program.into_os_string()];
            line.extend(options.iter().map(OsString::from));
            line.push(last);
            let line: Vec<&OsStr> = line.iter().map(OsString::as_os_str).collect();
            let quiet = gio::SubprocessFlags::STDOUT_SILENCE | gio::SubprocessFlags::STDERR_SILENCE;
            let launcher = gio::SubprocessLauncher::new(quiet);
            launcher.set_cwd(folder);
            // Lets the new window take the focus.
            let context = self.view.display().app_launch_context();
            if let Some(token) = context.startup_notify_id(None::<&gio::AppInfo>, &[]) {
                launcher.setenv("XDG_ACTIVATION_TOKEN", token.as_str(), true);
            }
            if launcher.spawn(&line).is_ok() {
                return;
            }
        }
        self.toast("No terminal app was found");
    }

    pub fn follow(self: &Rc<Self>, url: &str) {
        match policy::classify(url, &self.base()) {
            Target::Anchor(name) => {
                let at = self.doc.borrow().anchors.get(&name).copied();
                match at {
                    Some(at) => self.scroll_to(at),
                    None => self.toast("There is no such heading in this document"),
                }
            }
            Target::Document(path, anchor) => self.go_to(&path, anchor.as_deref()),
            Target::Blocked(why) => self.toast(why),
            Target::External { url, site } => self.confirm(url, site),
        }
    }

    fn confirm(self: &Rc<Self>, url: String, site: String) {
        let dialog = adw::AlertDialog::new(Some("Open this link?"), None);
        dialog.set_body(&format!("{}\n\nGoes to: {}", shorten(&url, 400), shorten(&site, 260)));
        dialog.add_responses(&[("cancel", "Cancel"), ("copy", "Copy"), ("open", "Open")]);
        dialog.set_response_appearance("open", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        let w = self.clone();
        glib::spawn_future_local(async move {
            match dialog.choose_future(Some(&w.window)).await.as_str() {
                "open" => {
                    let launcher = gtk::UriLauncher::new(&url);
                    if launcher.launch_future(Some(&w.window)).await.is_err() {
                        w.toast("No app could open this link");
                    }
                }
                "copy" => w.view.clipboard().set_text(&url),
                _ => {}
            }
        });
    }

    // ---- find, zoom, menu ----

    fn find(&self, forward: bool, from_here: bool) {
        let query = self.entry.text();
        self.entry.remove_css_class("error");
        if query.is_empty() {
            return;
        }
        let buffer = self.view.buffer();
        let flags = gtk::TextSearchFlags::CASE_INSENSITIVE | gtk::TextSearchFlags::TEXT_ONLY;
        let (start, end) = buffer.selection_bounds().unwrap_or_else(|| {
            let top = buffer.iter_at_offset(self.position());
            (top, top)
        });
        let found = if forward {
            let from = if from_here { start } else { end };
            from.forward_search(&query, flags, None)
                .or_else(|| buffer.start_iter().forward_search(&query, flags, None))
        } else {
            start
                .backward_search(&query, flags, None)
                .or_else(|| buffer.end_iter().backward_search(&query, flags, None))
        };
        match found {
            Some((start, end)) => {
                buffer.select_range(&start, &end);
                self.view.scroll_to_mark(&buffer.get_insert(), 0.15, false, 0.0, 0.0);
            }
            None => self.entry.add_css_class("error"),
        }
    }

    pub fn apply_zoom(&self) {
        let width = (COLUMN * self.app.state.borrow().zoom) as i32;
        self.clamp.set_maximum_size(width);
        self.clamp.set_tightening_threshold(width);
    }

    fn update_menu(&self) {
        let recent = gio::Menu::new();
        let current = self.path.borrow();
        let state = self.app.state.borrow();
        let others = state.recent.iter().filter(|r| Some(&r.path) != current.as_ref());
        for r in others.take(10) {
            let (Some(path), Some(name)) = (r.path.to_str(), r.path.file_name()) else { continue };
            let folder = r.path.parent().and_then(Path::file_name).unwrap_or_default();
            // An underscore would otherwise mark a keyboard mnemonic.
            let label = format!("{}  ({})", name.to_string_lossy(), folder.to_string_lossy());
            let item = gio::MenuItem::new(Some(&shorten(&label, 60).replace('_', "__")), None);
            item.set_action_and_target_value(Some("win.recent"), Some(&path.to_variant()));
            recent.append_item(&item);
        }
        let menu = gio::Menu::new();
        if recent.n_items() > 0 {
            menu.append_section(Some("Recent"), &recent);
        }
        let zoom = gio::Menu::new();
        zoom.append(Some("Zoom In"), Some("win.zoom-in"));
        zoom.append(Some("Zoom Out"), Some("win.zoom-out"));
        zoom.append(Some("Reset Zoom"), Some("win.zoom-reset"));
        menu.append_section(None, &zoom);
        let rest = gio::Menu::new();
        rest.append(Some("Clear Recent Files"), Some("win.clear-recent"));
        menu.append_section(None, &rest);
        self.menu.set_menu_model(Some(&menu));
    }
}

fn all_styles() -> Vec<Style> {
    use Style::*;
    let mut styles: Vec<Style> = (1..=MAX_INDENT).map(Indent).collect();
    styles.extend([Quote, Marker, Table, CodeBlock, CodeTop, CodeBottom]);
    styles.extend((1..=6).map(Heading));
    styles.extend([Bold, Italic, Strike, Code, Dim, Link, Gap]);
    styles
}

fn shorten(s: &str, max: usize) -> String {
    let count = s.chars().count();
    if count <= max {
        return s.to_owned();
    }
    let head: String = s.chars().take(max * 2 / 3).collect();
    let tail: String = s.chars().skip(count - max / 3).collect();
    format!("{head} … {tail}")
}
