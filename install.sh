#!/bin/bash
# Install a built binary for this user. Usage: ./install.sh path/to/encore
set -euo pipefail
cd "$(dirname "$0")"
install -Dm755 "$1" ~/.local/bin/encore
install -Dm644 icons/icon.png ~/.local/share/icons/hicolor/512x512/apps/encore.png
install -Dm644 dist/encore.desktop ~/.local/share/applications/encore.desktop
sed -i "s#^Exec=.*#Exec=$HOME/.local/bin/encore#" ~/.local/share/applications/encore.desktop
update-desktop-database ~/.local/share/applications 2>/dev/null || true
echo "Installed. Restart Encore if it is open."
