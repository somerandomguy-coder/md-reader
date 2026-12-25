//! What a document is allowed to make the reader do. Everything a file can
//! point at (links, images) is decided here.

use std::io::Read;
use std::path::{Component, Path, PathBuf};

pub const MAX_FILE: u64 = 32 * 1024 * 1024;
const MAX_IMAGE_FILE: u64 = 32 * 1024 * 1024;
const MAX_IMAGE_PIXELS: usize = 40_000_000;

#[derive(Debug, PartialEq)]
pub enum Target {
    /// A heading in this document.
    Anchor(String),
    /// Leaves the app, after the user confirms exactly this address.
    External { url: String, site: String },
    /// Another Markdown file, opened in the reader itself.
    Document(PathBuf, Option<String>),
    Blocked(&'static str),
}

pub fn classify(url: &str, base: &Path) -> Target {
    let url = url.trim();
    if url.chars().any(|c| c.is_control() || c.is_whitespace() || c == '\\') {
        return Target::Blocked("This link contains characters that are not allowed");
    }
    if let Some(anchor) = url.strip_prefix('#') {
        return Target::Anchor(decode(anchor).unwrap_or_default().to_lowercase());
    }
    let head = url.split(['/', '?', '#']).next().unwrap_or("");
    if let Some((scheme, _)) = head.split_once(':') {
        let rest = &url[scheme.len() + 1..];
        return match scheme.to_ascii_lowercase().as_str() {
            s @ ("http" | "https") => web(s, rest),
            "mailto" => mail(rest),
            _ => Target::Blocked("Only web, email and Markdown links can be opened"),
        };
    }
    if url.starts_with('/') {
        return Target::Blocked("Links to absolute paths are not opened");
    }
    let (path, anchor) = match url.split_once('#') {
        Some((p, a)) => (p, decode(a).map(|a| a.to_lowercase())),
        None => (url, None),
    };
    let Some(path) = decode(path.split('?').next().unwrap_or("")) else {
        return Target::Blocked("This link is not valid");
    };
    // Checked after decoding, so %2F cannot smuggle in an absolute path.
    if Path::new(&path).is_absolute() {
        return Target::Blocked("Links to absolute paths are not opened");
    }
    if !is_markdown(Path::new(&path)) {
        return Target::Blocked("Only web, email and Markdown links can be opened");
    }
    Target::Document(normalize(&base.join(path)), anchor)
}

fn web(scheme: &str, rest: &str) -> Target {
    let Some(rest) = rest.strip_prefix("//") else {
        return Target::Blocked("This web address is not valid");
    };
    let split = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(split);
    if authority.contains('@') {
        // https://bank.com@evil.com goes to evil.com.
        return Target::Blocked("This link hides its real address behind a login name");
    }
    let (host, port) = match authority.rfind(':') {
        Some(i) if !authority[i..].contains(']') => authority.split_at(i),
        _ => (authority, ""),
    };
    let ascii = if host.is_ascii() {
        host.to_ascii_lowercase()
    } else {
        // Shows look-alike letters for what they are (xn--...).
        match gtk::glib::hostname_to_ascii(host) {
            Some(h) => h.to_string(),
            None => return Target::Blocked("This web address is not valid"),
        }
    };
    let plain = |s: &str| s.chars().all(|c| c.is_ascii_alphanumeric() || "-._".contains(c));
    let v6 = |s: &str| {
        s.strip_prefix('[')
            .and_then(|s| s.strip_suffix(']'))
            .is_some_and(|s| s.parse::<std::net::Ipv6Addr>().is_ok())
    };
    let port_ok = port.is_empty() || port[1..].parse::<u16>().is_ok();
    if ascii.is_empty() || !(plain(&ascii) || v6(&ascii)) || !port_ok {
        return Target::Blocked("This web address is not valid");
    }
    Target::External {
        url: format!("{scheme}://{ascii}{port}{}", encode(tail)),
        site: ascii,
    }
}

fn mail(rest: &str) -> Target {
    let (address, query) = rest.split_once('?').unwrap_or((rest, ""));
    let safe = query.is_empty()
        || query.split('&').all(|p| {
            let key = p.split('=').next().unwrap_or("").to_ascii_lowercase();
            ["subject", "body", "cc"].contains(&key.as_str())
        });
    if !safe {
        // Some mail programs accept attach=/path/to/private/file.
        return Target::Blocked("This email link asks for more than a subject and text");
    }
    let address = encode(address);
    if address.is_empty() || address.starts_with('-') {
        return Target::Blocked("This email address is not valid");
    }
    let url = if query.is_empty() {
        format!("mailto:{address}")
    } else {
        format!("mailto:{address}?{}", encode(query))
    };
    Target::External { url, site: address }
}

fn encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_graphic() && !b"\"<>`{}|^".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = (bytes[i] == b'%')
            .then(|| s.get(i + 1..i + 3))
            .flatten()
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(0) => return None,
            Some(b) => {
                out.push(b);
                i += 3;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// Resolve `.` and `..` without touching the disk.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            p => out.push(p),
        }
    }
    out
}

pub fn is_markdown(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| {
        ["md", "markdown", "mdown", "mkd", "mkdn"].contains(&e.to_ascii_lowercase().as_str())
    })
}

/// Read a document: regular files only (a pipe or device could hang us), with
/// a size limit.
pub fn read_document(path: &Path) -> Result<String, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("Cannot open the file: {e}"))?;
    if !meta.is_file() {
        return Err("This is not a regular file".into());
    }
    if meta.len() > MAX_FILE {
        return Err(format!("This file is larger than {} MB", MAX_FILE / 1024 / 1024));
    }
    let bytes = std::fs::read(path).map_err(|e| format!("Cannot open the file: {e}"))?;
    let text = String::from_utf8_lossy(&bytes);
    Ok(text.strip_prefix('\u{FEFF}').unwrap_or(&text).to_owned())
}

/// The existing folder that a path in the text stands for (for a file, the one
/// it is in). Relative paths start at the document.
pub fn find_folder(text: &str, base: &Path, home: &Path) -> Option<PathBuf> {
    let look = |text: &str| {
        let path = match text.strip_prefix('~') {
            Some("") => home.to_owned(),
            Some(rest) => home.join(rest.strip_prefix('/')?),
            None => base.join(text),
        };
        let path = normalize(&path);
        // Looking here can make the automounter contact another machine.
        if ["/net", "/misc", "/afs"].iter().any(|p| path.starts_with(p)) {
            return None;
        }
        let meta = std::fs::metadata(&path).ok()?;
        if meta.is_dir() {
            Some(path)
        } else {
            path.parent().map(Path::to_owned)
        }
    };
    // Also accept file:line and file:line:column.
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let mut text = text;
    for _ in 0..3 {
        if let Some(found) = look(text) {
            return Some(found);
        }
        text = text.rsplit_once(':').filter(|(_, n)| number(n))?.0;
    }
    None
}

/// Tick or clear one checkbox in the file, by overwriting the single character
/// between its brackets. `shown` is the text on screen; if the file no longer
/// matches it, nothing is written.
pub fn set_task(path: &Path, shown: &str, at: usize, done: bool) -> Result<(), String> {
    use std::os::unix::fs::FileExt;
    if read_document(path)? != shown {
        return Err("The file has changed. Try again".into());
    }
    let fail = |e: std::io::Error| format!("Cannot save the checkbox: {e}");
    let file = std::fs::OpenOptions::new().read(true).write(true).open(path).map_err(fail)?;
    let mut bom = [0; 3];
    let skip = match file.read_exact_at(&mut bom, 0) {
        Ok(()) if bom == *b"\xEF\xBB\xBF" => 3,
        _ => 0,
    };
    let at = (at + skip) as u64;
    let mut found = [0; 3];
    file.read_exact_at(&mut found, at - 1).map_err(fail)?;
    // Also catches files that are not UTF-8, where offsets do not line up.
    if !matches!(found, [b'[', b' ' | b'x' | b'X', b']']) || (found[1] != b' ') == done {
        return Err("Cannot find this checkbox in the file".into());
    }
    file.write_all_at(if done { b"x" } else { b" " }, at).map_err(fail)
}

/// Find a local image and its size. It has to be a relative path that stays
/// in the document's folder or the home folder, also after symlinks, and its
/// header must declare a sane size before anything decodes it.
pub fn find_image(dest: &str, base: &Path, home: &Path) -> Option<(PathBuf, usize, usize)> {
    let path = decode(dest.split(['?', '#']).next()?)?;
    if Path::new(&path).is_absolute() {
        return None;
    }
    let allowed = |p: &Path| p.starts_with(base) || p.starts_with(home);
    let path = normalize(&base.join(path));
    if !allowed(&path) {
        return None;
    }
    let real = path.canonicalize().ok()?;
    let real_base = base.canonicalize().ok()?;
    let real_home = home.canonicalize().ok()?;
    if !real.starts_with(real_base) && !real.starts_with(real_home) {
        return None;
    }
    let meta = std::fs::metadata(&real).ok()?;
    if !meta.is_file() || meta.len() > MAX_IMAGE_FILE {
        return None;
    }
    use imagesize::ImageType::{Gif, Jpeg, Png, Webp};
    // Only headers are read here.
    let mut head = Vec::new();
    std::fs::File::open(&real).ok()?.take(64).read_to_end(&mut head).ok()?;
    if !matches!(imagesize::image_type(&head).ok()?, Png | Jpeg | Gif | Webp) {
        return None;
    }
    let size = imagesize::size(&real).ok()?;
    let pixels = size.width.checked_mul(size.height)?;
    (pixels > 0 && pixels <= MAX_IMAGE_PIXELS).then_some((real, size.width, size.height))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(url: &str) -> Target {
        classify(url, Path::new("/home/u/docs"))
    }

    fn external(url: &str) -> (String, String) {
        match c(url) {
            Target::External { url, site } => (url, site),
            t => panic!("{url}: {t:?}"),
        }
    }

    #[test]
    fn web_links() {
        assert_eq!(external("https://a.org/x?y#z"), ("https://a.org/x?y#z".into(), "a.org".into()));
        assert_eq!(external("HTTP://A.org:80").0, "http://a.org:80");
        assert_eq!(external("https://[::1]:8080/x").1, "[::1]");
        assert_eq!(external("https://a.org/é\u{202E}").0, "https://a.org/%C3%A9%E2%80%AE");
        // Cyrillic "а" in place of a Latin one.
        assert!(external("https://\u{430}pple.com").1.starts_with("xn--"));
    }

    #[test]
    fn blocked_links() {
        for url in [
            "javascript:alert(1)", "JaVaScRiPt:x", "file:///etc/passwd", "data:text/html,x",
            "vscode://x", "smb://h/x", "ssh:-oProxyCommand=x", "/etc/passwd", "//evil.org/x",
            "run.sh", "a.desktop", "https://good.com@evil.com/", "https://good.com\\@evil.com",
            "https:evil.com", "https://", "https://a b.com", "http://a.org:99999", "https://a%2Eorg",
            "mailto:a@b.c?attach=/etc/passwd", "mailto:", "%2Fetc%2Fx.md", "x\u{0}.md", "x%00.md",
        ] {
            assert!(matches!(c(url), Target::Blocked(_)), "{url}: {:?}", c(url));
        }
    }

    #[test]
    fn mail_and_local() {
        assert_eq!(external("mailto:a@b.c?subject=hi").0, "mailto:a@b.c?subject=hi");
        assert_eq!(c("#Some-Part"), Target::Anchor("some-part".into()));
        assert_eq!(
            c("../a%20b.md#Top"),
            Target::Document("/home/u/a b.md".into(), Some("top".into()))
        );
    }

    #[test]
    fn images_stay_inside() {
        let root = std::env::temp_dir().join(format!("md-reader-test-{}", std::process::id()));
        let (home, base, out) = (root.join("home"), root.join("home/docs"), root.join("out"));
        std::fs::create_dir_all(&base).unwrap();
        std::fs::create_dir_all(&out).unwrap();
        let png = |w: u32, h: u32| {
            let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
            b.extend(w.to_be_bytes());
            b.extend(h.to_be_bytes());
            b.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
            b
        };
        std::fs::write(base.join("ok.png"), png(10, 20)).unwrap();
        std::fs::write(home.join("up.png"), png(1, 1)).unwrap();
        std::fs::write(base.join("bomb.png"), png(100_000, 100_000)).unwrap();
        std::fs::write(base.join("fake.png"), "<svg/>").unwrap();
        std::fs::write(out.join("x.png"), png(1, 1)).unwrap();
        std::os::unix::fs::symlink(out.join("x.png"), base.join("link.png")).unwrap();
        let find = |d: &str| find_image(d, &base, &home);
        assert_eq!(find("ok.png").map(|i| (i.1, i.2)), Some((10, 20)));
        assert!(find("../up.png").is_some());
        for bad in ["bomb.png", "fake.png", "link.png", "../../out/x.png", "none.png", "/dev/zero", "."] {
            assert!(find(bad).is_none(), "{bad}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn folders() {
        let root = std::env::temp_dir().join(format!("md-reader-dirs-{}", std::process::id()));
        std::fs::create_dir_all(root.join("a b/c")).unwrap();
        std::fs::write(root.join("a b/f.rs"), "").unwrap();
        let find = |s: &str| find_folder(s, &root.join("a b"), &root);
        assert_eq!(find("~"), Some(root.clone()));
        assert_eq!(find("~/a b/c"), Some(root.join("a b/c")));
        assert_eq!(find("./f.rs"), Some(root.join("a b")));
        assert_eq!(find("f.rs:12:3"), Some(root.join("a b")));
        assert_eq!(find("../a b/c/"), Some(root.join("a b/c")));
        for none in ["nope", "~other/x", "f.rs:x", "/net/host/x", "x\0y"] {
            assert_eq!(find(none), None, "{none}");
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn checkbox_changes_one_byte() {
        let file = std::env::temp_dir().join(format!("md-reader-task-{}.md", std::process::id()));
        for bom in ["", "\u{FEFF}"] {
            let shown = "é\r\n- [ ] a\r\n- [x] b\r\n";
            std::fs::write(&file, format!("{bom}{shown}")).unwrap();
            let at = shown.find("[ ]").unwrap() + 1;
            assert!(set_task(&file, "something else", at, true).is_err());
            assert!(set_task(&file, shown, at + 1, true).is_err());
            assert!(set_task(&file, shown, at, false).is_err());
            set_task(&file, shown, at, true).unwrap();
            let now = shown.replacen("[ ]", "[x]", 1);
            assert_eq!(std::fs::read_to_string(&file).unwrap(), format!("{bom}{now}"));
            set_task(&file, &now, at, false).unwrap();
            assert_eq!(std::fs::read_to_string(&file).unwrap(), format!("{bom}{shown}"));
        }
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn special_files_are_refused() {
        assert!(read_document(Path::new("/dev/zero")).is_err());
        assert!(read_document(Path::new("/tmp")).is_err());
    }
}
