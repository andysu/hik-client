#!/usr/bin/env bash
# Мінімальний FFmpeg (shared, LGPL) для HikView на Windows x64: крос-збірка MinGW-w64
# на macOS або Linux (Фаза 13.H).
#
# Склад той самий, що в scripts/build-ffmpeg.sh (рядки PROTOCOLS…BSFS беруться звідти),
# апаратне декодування — D3D11VA і DXVA2. Потоки — власні потоки Windows у FFmpeg
# (w32threads); libgcc і libwinpthread (gcc MinGW з моделлю потоків posix тягне її й так)
# вшито статично (-static): DLL залежать лише від системних бібліотек Windows і UCRT.
# Бібліотеки імпорту .lib для збірки Rust через MSVC робить сам FFmpeg (dlltool).
#
# Результат: dist/ffmpeg-<версія>-hikview-win64-<N>.zip (bin/*.dll, lib/*.lib, include/,
# LICENSE.txt, hikview-ffmpeg.txt) і його сума SHA-256. Архів викладають у реліз
# репозиторію ffmpeg-<версія>-hikview-<N> (позначений як prerelease, щоб releases/latest
# лишався релізом програми), а scripts/build.ps1 завантажує його і звіряє суму.
#
# Використання:
#   ./scripts/build-ffmpeg-windows.sh
# Потрібно: x86_64-w64-mingw32-gcc і dlltool (macOS: brew install mingw-w64;
# Fedora: dnf install mingw64-gcc; Debian/Ubuntu: apt install mingw-w64), make, curl, tar,
# xz, zip. nasm — системний або той, що збирає scripts/build-ffmpeg.sh.
#
# Сумісно з bash 3.2 (стандартний на macOS).
set -euo pipefail

# Номер збірки: збільшувати, коли змінюється склад або налаштування при тій самій версії
# FFmpeg; тоді змінюються назва архіву, тег релізу і сума в build.ps1.
BUILD_NO=1

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
THIRD="$ROOT/third_party"
SRC="$THIRD/src"
BUILD="$THIRD/build"
CROSS=x86_64-w64-mingw32

# Версія, сума джерел і склад — з build-ffmpeg.sh, щоб Windows не розходилася з macOS і Linux.
eval "$(grep -E '^(FFMPEG_VERSION|FFMPEG_SHA256|PROTOCOLS|DEMUXERS|MUXERS|DECODERS|ENCODERS|PARSERS|BSFS)=' "$ROOT/scripts/build-ffmpeg.sh")"

NAME="ffmpeg-${FFMPEG_VERSION}-hikview-win64-${BUILD_NO}"
TAG="ffmpeg-${FFMPEG_VERSION}-hikview-${BUILD_NO}"
PREFIX="$BUILD/$NAME"
OUT="$ROOT/dist/$NAME.zip"

case "$(uname -s)" in
  Darwin) JOBS="$(sysctl -n hw.ncpu)" ;;
  *)      JOBS="$(nproc)" ;;
esac

for tool in "$CROSS-gcc" "$CROSS-dlltool" "$CROSS-objdump" make curl tar xz zip; do
  command -v "$tool" >/dev/null 2>&1 || {
    echo "Немає $tool. macOS: brew install mingw-w64; Fedora: dnf install mingw64-gcc; Debian/Ubuntu: apt install mingw-w64" >&2
    exit 1
  }
done
if ! command -v nasm >/dev/null 2>&1; then
  if [ -x "$THIRD/tools/bin/nasm" ]; then
    export PATH="$THIRD/tools/bin:$PATH"
  else
    echo "Немає nasm: встановіть його або спершу запустіть ./scripts/build-ffmpeg.sh (він збирає nasm у third_party/tools)" >&2
    exit 1
  fi
fi

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1
  else shasum -a 256 "$1" | cut -d' ' -f1; fi
}

tarball="$SRC/ffmpeg-$FFMPEG_VERSION.tar.xz"
mkdir -p "$SRC"
if [ ! -f "$tarball" ]; then
  echo "Завантаження https://ffmpeg.org/releases/ffmpeg-$FFMPEG_VERSION.tar.xz"
  curl -fL --retry 3 -o "$tarball.part" "https://ffmpeg.org/releases/ffmpeg-$FFMPEG_VERSION.tar.xz"
  mv "$tarball.part" "$tarball"
fi
got="$(sha256_of "$tarball")"
if [ "$got" != "$FFMPEG_SHA256" ]; then
  echo "Контрольна сума ffmpeg-$FFMPEG_VERSION.tar.xz не збігається: очікувалось $FFMPEG_SHA256, отримано $got" >&2
  rm -f "$tarball"
  exit 1
fi

SRCDIR="$BUILD/ffmpeg-$FFMPEG_VERSION-win64"
rm -rf "$SRCDIR" "$PREFIX"
mkdir -p "$BUILD"
tmp="$(mktemp -d "$BUILD/unpack.XXXXXX")"
tar -xJf "$tarball" -C "$tmp"
mv "$tmp/ffmpeg-$FFMPEG_VERSION" "$SRCDIR"
rmdir "$tmp"

cd "$SRCDIR"
# Шляхи збирача в бібліотеки не потрапляють: рядок налаштувань (avcodec_configuration)
# містить прапорці нижче, тож префікс — нейтральний /$NAME, а встановлення — через DESTDIR.
./configure \
  --enable-cross-compile --arch=x86_64 --target-os=mingw32 --cross-prefix="$CROSS-" \
  --prefix="/$NAME" \
  --enable-shared --disable-static \
  --disable-programs --disable-doc --disable-debug \
  --disable-autodetect --enable-w32threads \
  --extra-ldflags="-static" \
  --disable-everything \
  --disable-avdevice --disable-avfilter \
  --enable-swresample \
  --enable-swscale \
  --enable-network \
  --enable-protocol="$PROTOCOLS" \
  --enable-demuxer="$DEMUXERS" \
  --enable-muxer="$MUXERS" \
  --enable-decoder="$DECODERS" \
  --enable-encoder="$ENCODERS" \
  --enable-parser="$PARSERS" \
  --enable-bsf="$BSFS" \
  --enable-d3d11va --enable-dxva2 \
  --enable-hwaccel=h264_d3d11va,h264_d3d11va2,hevc_d3d11va,hevc_d3d11va2,h264_dxva2,hevc_dxva2

make -j"$JOBS"
make install DESTDIR="$BUILD"

# .lib для MSVC FFmpeg робить сам (dlltool з .def, шляхи в іменах об'єктів — відносні) і
# кладе в bin/; build.ps1 і ffmpeg-sys-next чекають їх у lib/.
mkdir -p "$PREFIX/lib"
for dll in "$PREFIX"/bin/*.dll; do
  base="$(basename "$dll" .dll)"      # avcodec-63
  lib="${base%-*}"                    # avcodec
  [ -f "$PREFIX/bin/$lib.lib" ] || { echo "FFmpeg не зробив $lib.lib" >&2; exit 1; }
  mv "$PREFIX/bin/$lib.lib" "$PREFIX/lib/$lib.lib"
done
# Лише те, що потрібно build.ps1: DLL, .lib, заголовки.
rm -f "$PREFIX"/lib/*.dll.a "$PREFIX"/lib/*.def "$PREFIX"/bin/*.def
rm -rf "$PREFIX/lib/pkgconfig" "$PREFIX/share"

# Перевірка: DLL імпортують лише системні бібліотеки Windows і одна одну.
bad=""
for dll in "$PREFIX"/bin/*.dll; do
  for imp in $("$CROSS-objdump" -p "$dll" | awk '/DLL Name:/ {print $3}'); do
    case "$(echo "$imp" | tr '[:upper:]' '[:lower:]')" in
      av*.dll|sw*.dll) ;;
      kernel32.dll|user32.dll|advapi32.dll|ole32.dll|bcrypt.dll|ws2_32.dll|secur32.dll|shell32.dll|msvcrt.dll|api-ms-win-*.dll) ;;
      *) bad="$bad $(basename "$dll"):$imp" ;;
    esac
  done
done
# Шлях збирача — як є і в іменах об'єктів .lib (dlltool замінює / і - на _).
home_mangled="$(printf '%s' "$HOME" | tr '/-' '__')"
if grep -a -q -e "$HOME" -e "$home_mangled" "$PREFIX"/bin/*.dll "$PREFIX"/lib/*.lib; then
  echo "У бібліотеках лишився шлях $HOME" >&2
  exit 1
fi
if [ -n "$bad" ]; then
  echo "DLL залежать від несистемних бібліотек:$bad" >&2
  exit 1
fi

cp "$SRCDIR/COPYING.LGPLv2.1" "$PREFIX/LICENSE.txt"
{
  echo "$TAG"
  echo "FFmpeg $FFMPEG_VERSION (LGPL 2.1 або новіша), без змін коду; зібрано scripts/build-ffmpeg-windows.sh"
  echo "Джерела: https://ffmpeg.org/releases/ffmpeg-$FFMPEG_VERSION.tar.xz (SHA-256 $FFMPEG_SHA256)"
  grep -E '^(PROTOCOLS|DEMUXERS|MUXERS|DECODERS|ENCODERS|PARSERS|BSFS)=' "$ROOT/scripts/build-ffmpeg.sh"
  echo "HWACCEL=d3d11va,dxva2"
} > "$PREFIX/hikview-ffmpeg.txt"

mkdir -p "$ROOT/dist"
rm -f "$OUT"
(cd "$BUILD" && zip -qr -X "$OUT" "$NAME")
sum="$(sha256_of "$OUT")"

echo
echo "Бібліотеки:"
(cd "$PREFIX/bin" && ls -l *.dll | awk '{printf "  %-22s %6.1f МБ\n", $9, $5/1048576}')
echo "Архів: $OUT"
echo "SHA-256: $sum"
echo "Далі: реліз $TAG (prerelease) з цим архівом, у scripts/build.ps1 — \$FfTag = '$TAG' і \$FfSha256 = '$sum'"
