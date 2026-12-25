# md-reader

A small, native Markdown reader for GNOME: Rust, GTK 4, no web engine.

    ./install.sh             # build, install to ~/.local, become the default for .md
    ./install.sh uninstall
    cargo test

Without a file it reopens the last one where you stopped reading. State is in
`~/.local/state/md-reader/state.ini`.

| Key | |
|---|---|
| Ctrl+O, Ctrl+W | open, close |
| Ctrl+F, F3, Shift+F3 | find, next, previous |
| Ctrl+Plus, Ctrl+Minus, Ctrl+0 | zoom |
| Alt+Left | back, after following a link to another document |
| Space, Shift+Space | page down, up |

Click a checkbox to tick it; this overwrites that one character in the file and
is the only thing the reader ever writes to a document. Click a path that exists
(`~/x`, `/x`, `./x`, or `src/x` in inline code) to open a terminal in its folder.

## What a document cannot do

- Run anything. HTML is shown as text; there is no script engine.
- Use the network. Remote images appear as links and are never fetched.
- Open programs by itself. `http`, `https` and `mailto` links open after showing
  the real address, and a click on a path opens a terminal without running
  anything in it. Relative links to Markdown files open in the reader.
- Hide things with control characters or text-direction overrides; they show as �.
- Load images from outside its own folder and your home folder, or huge ones.

The rules are in `src/policy.rs`, the rendering in `src/render.rs`.

## License

MIT, see [LICENSE](LICENSE).
