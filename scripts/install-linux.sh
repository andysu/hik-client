#!/usr/bin/env bash
# Встановлення HikView для поточного користувача (без root), Фаза 14.U.1.
#   ./install.sh              встановити або оновити (у ~/.local)
#   ./install.sh --uninstall  видалити програму (налаштування, список пристроїв і
#                             паролі в сховищі ОС лишаються)
# Каталоги: програма — ~/.local/lib/hikview, команда — ~/.local/bin/hikview, ярлик —
# ~/.local/share/applications/hikview.desktop, іконки — ~/.local/share/icons/hicolor.
set -euo pipefail

HERE="$(cd "$(dirname "$0")" && pwd)"
DATA="${XDG_DATA_HOME:-$HOME/.local/share}"
APPDIR="$HOME/.local/lib/hikview"
BIN="$HOME/.local/bin"
DESKTOP="$DATA/applications/hikview.desktop"
ICONS="$DATA/icons/hicolor"
SIZES="16 32 48 64 128 512"

refresh() {
  command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database -q "$DATA/applications" || true
  command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t "$ICONS" 2>/dev/null || true
}

if [ "${1:-}" = "--uninstall" ]; then
  rm -rf "$APPDIR"
  rm -f "$BIN/hikview" "$DESKTOP"
  for s in $SIZES; do rm -f "$ICONS/${s}x${s}/apps/hikview.png"; done
  refresh
  echo "HikView видалено. Налаштування лишилися в ~/.config/hikview (видалити вручну, якщо не потрібні)."
  exit 0
fi
if [ -n "${1:-}" ]; then
  echo "Невідомий аргумент: $1 (є --uninstall)" >&2
  exit 2
fi

# Системні бібліотеки, потрібні програмі й FFmpeg (libva для VA-API, zlib): чого
# бракує, видно з ldd.
missing="$(ldd "$HERE/hikview" "$HERE"/lib/*.so.* 2>/dev/null | awk '/not found/ {print $1}' | sort -u | tr '\n' ' ')"
if [ -n "$missing" ]; then
  echo "Бракує системних бібліотек: $missing" >&2
  echo "Fedora: sudo dnf install libva zlib; Debian/Ubuntu: sudo apt install libva2 libva-drm2 zlib1g" >&2
  exit 1
fi

version="$(cat "$HERE/VERSION" 2>/dev/null || echo '?')"
# Нова версія — у тимчасовий каталог поруч, потім заміна: при збої стара лишається.
tmp="$APPDIR.new"
rm -rf "$tmp"
mkdir -p "$tmp" "$BIN" "$(dirname "$DESKTOP")"
cp -R "$HERE/hikview" "$HERE/hikview-probe" "$HERE/lib" "$HERE/VERSION" "$tmp/"
cp "$HERE"/LICENSE "$HERE"/FFmpeg-* "$tmp/" 2>/dev/null || true
"$tmp/hikview" --version >/dev/null
rm -rf "$APPDIR.old"
[ -d "$APPDIR" ] && mv "$APPDIR" "$APPDIR.old"
mv "$tmp" "$APPDIR"
rm -rf "$APPDIR.old"
ln -sf "$APPDIR/hikview" "$BIN/hikview"

sed "s|^Exec=.*|Exec=$APPDIR/hikview|" "$HERE/hikview.desktop" > "$DESKTOP"
for s in $SIZES; do
  mkdir -p "$ICONS/${s}x${s}/apps"
  cp "$HERE/icons/hikview-$s.png" "$ICONS/${s}x${s}/apps/hikview.png"
done
refresh

echo "HikView $version встановлено: $APPDIR"
echo "Запуск: з меню програм або командою hikview"
case ":$PATH:" in *":$BIN:"*) ;; *) echo "Примітка: $BIN немає в PATH — команда hikview з термінала не знайдеться, ярлик у меню працює." ;; esac
