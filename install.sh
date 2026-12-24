#!/bin/bash
# Install a built binary for this user. Usage: ./install.sh path/to/encore
set -euo pipefail
cd "$(dirname "$0")"
# Byte 18 of a program says which processor it is for. Others are let through.
case "$(uname -m):$(od -An -tx1 -j18 -N1 "$1" | tr -d ' ')" in
  x86_64:b7 | aarch64:3e)
    echo "$1 is for another kind of processor than this computer's ($(uname -m)). Nothing was installed." >&2
    exit 1 ;;
esac
install -Dm755 "$1" ~/.local/bin/encore
install -Dm644 icons/icon.png ~/.local/share/icons/hicolor/512x512/apps/encore.png
install -Dm644 icons/icon.svg ~/.local/share/icons/hicolor/scalable/apps/encore.svg
# An icon index made by another app hides icons added after it.
if [ -e ~/.local/share/icons/hicolor/icon-theme.cache ]; then
  for tool in gtk4-update-icon-cache gtk-update-icon-cache; do
    command -v $tool >/dev/null && $tool -qft ~/.local/share/icons/hicolor && break
  done
fi
install -Dm644 dist/encore.desktop ~/.local/share/applications/encore.desktop
sed -i "s#^Exec=.*#Exec=$HOME/.local/bin/encore#" ~/.local/share/applications/encore.desktop
update-desktop-database ~/.local/share/applications 2>/dev/null || true
echo "Installed. Restart Encore if it is open."
