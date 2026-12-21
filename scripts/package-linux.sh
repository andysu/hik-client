#!/usr/bin/env bash
# Пакет HikView для Linux x86_64 (Фаза 14.U.1): dist/HikView-<версія>-linux-x86_64.tar.gz
# з install.sh. Бібліотеки FFmpeg (локальна збірка LGPL, з H.265) — поруч із програмою
# в lib/, програма знаходить їх через RUNPATH `$ORIGIN/lib`; системні потрібні лише
# libva (VA-API) і zlib.
#
# Використання (після ./scripts/build-ffmpeg.sh або ./scripts/build.sh):
#   ./scripts/package-linux.sh
# Встановлення з архіву: tar xf HikView-…tar.gz && HikView-…/install.sh
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
FFMPEG="$ROOT/third_party/ffmpeg"
DIST="$ROOT/dist"

if [ "$(uname -s)" != Linux ] || [ "$(uname -m)" != x86_64 ]; then
  echo "Пакет Linux збирається на Linux x86_64" >&2
  exit 1
fi
if [ ! -f "$FFMPEG/env.sh" ]; then
  echo "Немає локальної збірки FFmpeg: спершу ./scripts/build-ffmpeg.sh" >&2
  exit 1
fi

VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)"
NAME="HikView-$VERSION-linux-x86_64"
OUT="$DIST/$NAME"
# Окремий каталог збірки: без шляху до третьої сторони в RUNPATH (HIKVIEW_PORTABLE),
# і щоденна збірка в target/ не перезбирається через це.
TARGET="$ROOT/target/linux-package"

# Шляхи цього комп'ютера (домашній каталог з іменем користувача) у повідомленнях
# про помилки замінюються нейтральними: пакет публікується.
CARGO_HOME_DIR="${CARGO_HOME:-$HOME/.cargo}"
RUSTUP_DIR="${RUSTUP_HOME:-$HOME/.rustup}"
REMAP="--remap-path-prefix=$CARGO_HOME_DIR=/cargo --remap-path-prefix=$RUSTUP_DIR=/rustup --remap-path-prefix=$ROOT=/hikview"

echo "== збірка hikview $VERSION (пакет)"
(cd "$ROOT" &&
  FFMPEG_DIR="$FFMPEG" PKG_CONFIG_PATH="$FFMPEG/lib/pkgconfig" HIKVIEW_PORTABLE=1 \
  RUSTFLAGS="$REMAP" CARGO_TARGET_DIR="$TARGET" \
  cargo build --release --locked -p hikview -p hikview-probe)

echo "== пакет $NAME"
rm -rf "$OUT"
mkdir -p "$OUT/lib" "$OUT/icons"
cp "$TARGET/release/hikview" "$TARGET/release/hikview-probe" "$OUT/"
# Бібліотеки під іменем, на яке посилаються програми (libavcodec.so.63 тощо), — справжні
# файли замість символьних посилань.
for lib in "$FFMPEG"/lib/lib*.so.[0-9]*; do
  case "$(basename "$lib")" in *.so.*.*) continue ;; esac
  cp -L "$lib" "$OUT/lib/$(basename "$lib")"
done
for f in "$OUT/hikview" "$OUT/lib"/*.so.*; do
  rp="$(readelf -d "$f" | sed -n 's/.*(RUNPATH).*\[\(.*\)\]/\1/p')"
  case "$rp" in *"$ROOT"*) echo "У RUNPATH $f лишився шлях збірки: $rp" >&2; exit 1 ;; esac
done
# Бібліотеки FFmpeg містять рядок налаштувань збірки з --prefix у домашньому каталозі.
python3 "$ROOT/scripts/scrub-paths.py" "$HOME" "$OUT"/lib/*.so.*
# У файлах пакета немає домашнього каталогу збирача.
if grep -l -F "$HOME" "$OUT/hikview" "$OUT/hikview-probe" "$OUT"/lib/*.so.* >/dev/null 2>&1; then
  echo "У пакеті лишився шлях $HOME:" >&2
  grep -l -F "$HOME" "$OUT/hikview" "$OUT/hikview-probe" "$OUT"/lib/*.so.* >&2
  exit 1
fi
# Кожна потрібна бібліотека FFmpeg є в lib/.
for need in $(readelf -d "$OUT/hikview" | sed -n 's/.*(NEEDED).*\[\(lib\(av\|sw\)[^]]*\)\]/\1/p'); do
  [ -f "$OUT/lib/$need" ] || { echo "Немає $need у пакеті" >&2; exit 1; }
done

for size in 16 32 48 64 128 512; do
  cp "$ROOT/packaging/icon/png/dark/${size}x${size}.png" "$OUT/icons/hikview-$size.png"
done
cp "$ROOT/packaging/linux/hikview.desktop" "$OUT/hikview.desktop"
cp "$ROOT/scripts/install-linux.sh" "$OUT/install.sh"
chmod +x "$OUT/install.sh"
cp "$ROOT/LICENSE" "$OUT/LICENSE"
for lic in "$ROOT"/third_party/build/ffmpeg-*/COPYING.LGPLv2.1 "$ROOT"/third_party/build/ffmpeg-*/LICENSE.md; do
  if [ -f "$lic" ]; then cp "$lic" "$OUT/FFmpeg-$(basename "$lic")"; fi
done
FF_VERSION=$(sed -n 's/^FFMPEG_VERSION="\(.*\)"/\1/p' "$ROOT/scripts/build-ffmpeg.sh")
{
  echo "FFmpeg $FF_VERSION (LGPL 2.1 або новіша): бібліотеки в lib/, зібрані без змін коду"
  echo "скриптом scripts/build-ffmpeg.sh (без GPL-частин і без nonfree)."
  echo "Джерела FFmpeg: https://ffmpeg.org/releases/ffmpeg-$FF_VERSION.tar.xz"
  echo "Складові збірки:"
  cat "$FFMPEG/components"
} > "$OUT/FFmpeg-SOURCE.txt"
echo "$VERSION" > "$OUT/VERSION"

# Перевірка: програма запускається з бібліотеками пакета, без env.sh.
(cd "$OUT" && env -u LD_LIBRARY_PATH ./hikview --version)

TAR="$DIST/$NAME.tar.gz"
rm -f "$TAR"
tar -C "$DIST" --owner=0 --group=0 -czf "$TAR" "$NAME"
(cd "$DIST" && sha256sum "$NAME.tar.gz" | tee "$NAME.tar.gz.sha256")
echo "Готово: $TAR"
