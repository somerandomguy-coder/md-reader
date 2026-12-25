#!/bin/sh
# Build and install for the current user. "./install.sh uninstall" removes it.
set -eu
cd "$(dirname "$0")"
id=local.mdreader.MdReader
bin="$HOME/.local/bin"
apps="${XDG_DATA_HOME:-$HOME/.local/share}/applications"
icons="${XDG_DATA_HOME:-$HOME/.local/share}/icons/hicolor/scalable/apps"

if [ "${1:-}" = uninstall ]; then
    rm -f "$bin/md-reader" "$apps/$id.desktop" "$icons/$id.svg"
    update-desktop-database "$apps" 2>/dev/null || true
    echo "Removed. Reading history is still in ~/.local/state/md-reader."
    exit 0
fi

cargo build --release --locked
install -Dm755 target/release/md-reader "$bin/md-reader"
install -Dm644 "data/$id.svg" "$icons/$id.svg"
mkdir -p "$apps"
# An absolute path: the desktop session may not have ~/.local/bin in PATH.
sed "s|^Exec=md-reader|Exec=\"$bin/md-reader\"|" "data/$id.desktop" > "$apps/$id.desktop"
update-desktop-database "$apps" 2>/dev/null || true
xdg-mime default "$id.desktop" text/markdown
echo "Installed, and set as the default app for Markdown files."
