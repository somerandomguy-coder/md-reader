//! What is remembered between runs: window size, zoom, and for each recent
//! file where you stopped reading. Kept in ~/.local/state/md-reader/state.ini.

use gtk::glib;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

const MAX_RECENT: usize = 50;

#[derive(Clone, Debug, PartialEq)]
pub struct Recent {
    pub path: PathBuf,
    /// Character offset of the first visible line.
    pub position: i32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct State {
    pub width: i32,
    pub height: i32,
    pub maximized: bool,
    pub zoom: f64,
    /// Most recently read first.
    pub recent: Vec<Recent>,
}

impl Default for State {
    fn default() -> Self {
        State { width: 960, height: 1000, maximized: false, zoom: 1.0, recent: Vec::new() }
    }
}

impl State {
    pub fn file() -> PathBuf {
        std::env::var_os("XDG_STATE_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| glib::home_dir().join(".local/state"))
            .join("md-reader/state.ini")
    }

    /// A missing or damaged file just means starting fresh.
    pub fn load(file: &Path) -> State {
        let mut state = State::default();
        let keys = glib::KeyFile::new();
        if keys.load_from_file(file, glib::KeyFileFlags::NONE).is_err() {
            return state;
        }
        if let Ok(w) = keys.integer("window", "width") {
            state.width = w.clamp(360, 10_000);
        }
        if let Ok(h) = keys.integer("window", "height") {
            state.height = h.clamp(240, 10_000);
        }
        state.maximized = keys.boolean("window", "maximized").unwrap_or(false);
        if let Ok(z) = keys.double("window", "zoom") {
            state.zoom = if z.is_finite() { z.clamp(0.5, 3.0) } else { 1.0 };
        }
        for i in 0..MAX_RECENT {
            let group = format!("file{i}");
            let Ok(path) = keys.string(&group, "path") else { break };
            let position = keys.integer(&group, "position").unwrap_or(0).max(0);
            state.recent.push(Recent { path: PathBuf::from(path.as_str()), position });
        }
        state
    }

    pub fn save(&self, file: &Path) -> std::io::Result<()> {
        let keys = glib::KeyFile::new();
        keys.set_integer("window", "width", self.width);
        keys.set_integer("window", "height", self.height);
        keys.set_boolean("window", "maximized", self.maximized);
        keys.set_double("window", "zoom", self.zoom);
        let named = self.recent.iter().filter_map(|r| Some((r.path.to_str()?, r.position)));
        for (i, (path, position)) in named.enumerate() {
            let group = format!("file{i}");
            keys.set_string(&group, "path", path);
            keys.set_integer(&group, "position", position);
        }
        let dir = file.parent().unwrap_or(Path::new("."));
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        // Written aside and renamed, so a crash cannot leave half a file.
        let temp = file.with_extension("tmp");
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temp)?;
        out.write_all(keys.to_data().as_bytes())?;
        drop(out);
        std::fs::rename(temp, file)
    }

    pub fn position(&self, path: &Path) -> i32 {
        self.recent.iter().find(|r| r.path == path).map_or(0, |r| r.position)
    }

    /// Put `path` first in the list.
    pub fn touch(&mut self, path: &Path, position: i32) {
        self.recent.retain(|r| r.path != path);
        self.recent.insert(0, Recent { path: path.to_owned(), position });
        self.recent.truncate(MAX_RECENT);
    }

    /// Record the position without changing the order.
    pub fn set_position(&mut self, path: &Path, position: i32) {
        if let Some(r) = self.recent.iter_mut().find(|r| r.path == path) {
            r.position = position;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_damage() {
        let dir = std::env::temp_dir().join(format!("md-reader-state-{}", std::process::id()));
        let file = dir.join("sub/state.ini");
        assert_eq!(State::load(&file), State::default());
        let mut s = State { zoom: 1.25, maximized: true, ..Default::default() };
        s.touch(Path::new("/a/ü [x]\n=;#.md"), 7);
        s.touch(Path::new("/b.md"), 0);
        s.set_position(Path::new("/b.md"), 99);
        s.save(&file).unwrap();
        assert_eq!(State::load(&file), s);
        assert_eq!(s.position(Path::new("/b.md")), 99);
        s.touch(Path::new("/a/ü [x]\n=;#.md"), 8);
        assert_eq!(s.recent.len(), 2);
        assert_eq!(s.recent[0].position, 8);
        std::fs::write(&file, b"\xff\0garbage [[[").unwrap();
        assert_eq!(State::load(&file), State::default());
        std::fs::write(&file, "[window]\nwidth=-5\nzoom=nan\n").unwrap();
        assert_eq!((State::load(&file).width, State::load(&file).zoom), (360, 1.0));
        std::fs::remove_dir_all(dir).unwrap();
    }
}
