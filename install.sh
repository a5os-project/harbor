#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
app=io.github.andershfranzen.Harbor
data=${XDG_DATA_HOME:-"$HOME/.local/share"}
bin="$HOME/.local/bin"
if command -v agent-job >/dev/null; then
    agent-job cargo build --locked --release
else
    cargo build --locked --release
fi
install -Dm755 "${CARGO_TARGET_DIR:-target}/release/harbor" "$bin/harbor"
install -Dm755 "${CARGO_TARGET_DIR:-target}/release/harbor-extension-host" "$HOME/.local/lib/harbor/harbor-extension-host"
install -Dm644 "data/$app.svg" "$data/icons/hicolor/scalable/apps/$app.svg"
mkdir -p "$data/applications"
# GNOME's launcher may not inherit the interactive PATH.
sed "s|^Exec=harbor|Exec=\"$bin/harbor\"|" "data/$app.desktop" > "$data/applications/$app.desktop"
if command -v update-desktop-database >/dev/null; then
    update-desktop-database "$data/applications"
fi
install -Dm644 "data/$app.search-provider.ini" "$data/gnome-shell/search-providers/$app.search-provider.ini"
mkdir -p "$data/dbus-1/services"
printf '[D-BUS Service]\nName=%s\nExec="%s/harbor" --gapplication-service\n' "$app" "$bin" > "$data/dbus-1/services/$app.service"
