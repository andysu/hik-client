#!/usr/bin/env bash
# Мінімальна збірка FFmpeg (shared, LGPL) для HikView на macOS і Linux.
#
# Збирає лише те, що потрібно клієнту: RTSP, декодери H.264/H.265 і аудіо реєстраторів,
# MP4 і MPEG-PS для збереження відео з архіву, JPEG для стоп-кадрів, апаратне декодування (VideoToolbox на macOS, VAAPI на Linux, якщо є libva).
# Без GPL-компонентів і без сторонніх бібліотек.
#
# Використання:
#   ./scripts/build-ffmpeg.sh            # збірка в third_party/ffmpeg
#   source third_party/ffmpeg/env.sh     # змінні для cargo і запуску
#   FFMPEG_ARCH=arm64 ./scripts/build-ffmpeg.sh   # macOS: для іншого процесора
#                                        # (x86_64 чи arm64) у third_party/ffmpeg-<арх>,
#                                        # для пакета universal (Фаза 13.B)
#
# Потрібно: macOS — Xcode Command Line Tools; Linux — gcc, make. curl, tar, xz.
# Якщо nasm немає в системі, скрипт збирає його сам (потрібен для x86-асемблера FFmpeg).
#
# Сумісно з bash 3.2 (стандартний на macOS).
set -euo pipefail

FFMPEG_VERSION="9.1"
FFMPEG_SHA256="1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433"  # підпис перевірено ключем FCF9 86EA 15E6 E293 A564 4F10 B432 2F04 D676 58D8
NASM_VERSION="3.02"
NASM_SHA256="87336eba53b4acfe917424ab5d500d2b0054d9f5148d35c2273ccf2cfb712f0d"

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
THIRD="$ROOT/third_party"
SRC="$THIRD/src"
BUILD="$THIRD/build"
TOOLS="$THIRD/tools"

OS="$(uname -s)"
HOST_ARCH="$(uname -m)"
TARGET_ARCH="${FFMPEG_ARCH:-$HOST_ARCH}"
if [ "$TARGET_ARCH" != "$HOST_ARCH" ] && [ "$OS" != Darwin ]; then
  echo "FFMPEG_ARCH (інший процесор) підтримується лише на macOS" >&2
  exit 1
fi
case "$TARGET_ARCH" in x86_64|arm64) ;; *) [ "$OS" = Darwin ] && { echo "FFMPEG_ARCH: x86_64 або arm64" >&2; exit 1; } ;; esac
if [ "$TARGET_ARCH" = "$HOST_ARCH" ]; then
  PREFIX="${FFMPEG_PREFIX:-$THIRD/ffmpeg}"
  SRCDIR_SUFFIX=""
else
  PREFIX="${FFMPEG_PREFIX:-$THIRD/ffmpeg-$TARGET_ARCH}"
  SRCDIR_SUFFIX="-$TARGET_ARCH"
fi
case "$OS" in
  Darwin) JOBS="$(sysctl -n hw.ncpu)" ;;
  Linux)  JOBS="$(nproc)" ;;
  *) echo "Непідтримувана ОС: $OS" >&2; exit 1 ;;
esac

sha256_of() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1" | cut -d' ' -f1
  else shasum -a 256 "$1" | cut -d' ' -f1; fi
}

# fetch URL FILE SHA256
fetch() {
  local url="$1" file="$2" want="$3"
  mkdir -p "$SRC"
  if [ ! -f "$SRC/$file" ]; then
    echo "Завантаження $url"
    curl -fL --retry 3 -o "$SRC/$file.part" "$url"
    mv "$SRC/$file.part" "$SRC/$file"
  fi
  local got
  got="$(sha256_of "$SRC/$file")"
  if [ "$got" != "$want" ]; then
    echo "Контрольна сума $file не збігається: очікувалось $want, отримано $got" >&2
    rm -f "$SRC/$file"
    exit 1
  fi
}

ensure_nasm() {
  # nasm — для x86-асемблера цільового процесора; сам nasm збирається для цього Mac.
  if [ "$TARGET_ARCH" != "x86_64" ]; then return; fi
  if command -v nasm >/dev/null 2>&1; then return; fi
  if [ ! -x "$TOOLS/bin/nasm" ]; then
    fetch "https://www.nasm.us/pub/nasm/releasebuilds/$NASM_VERSION/nasm-$NASM_VERSION.tar.xz" \
      "nasm-$NASM_VERSION.tar.xz" "$NASM_SHA256"
    rm -rf "$BUILD/nasm-$NASM_VERSION"
    mkdir -p "$BUILD"
    tar -xJf "$SRC/nasm-$NASM_VERSION.tar.xz" -C "$BUILD"
    (cd "$BUILD/nasm-$NASM_VERSION" && ./configure --prefix="$TOOLS" >/dev/null && make -j"$JOBS" >/dev/null && make install >/dev/null)
  fi
  export PATH="$TOOLS/bin:$PATH"
}

ensure_nasm
fetch "https://ffmpeg.org/releases/ffmpeg-$FFMPEG_VERSION.tar.xz" "ffmpeg-$FFMPEG_VERSION.tar.xz" "$FFMPEG_SHA256"

SRCDIR="$BUILD/ffmpeg-$FFMPEG_VERSION$SRCDIR_SUFFIX"
rm -rf "$SRCDIR"
mkdir -p "$BUILD"
if [ -n "$SRCDIR_SUFFIX" ]; then
  tmp="$(mktemp -d "$BUILD/unpack.XXXXXX")"
  tar -xJf "$SRC/ffmpeg-$FFMPEG_VERSION.tar.xz" -C "$tmp"
  mv "$tmp/ffmpeg-$FFMPEG_VERSION" "$SRCDIR"
  rmdir "$tmp"
else
  tar -xJf "$SRC/ffmpeg-$FFMPEG_VERSION.tar.xz" -C "$BUILD"
fi

# Компоненти, потрібні клієнту. Рядки цього блоку записуються в $PREFIX/components:
# scripts/build.sh порівнює їх і перезбирає FFmpeg, коли склад змінився.
PROTOCOLS="file,tcp,udp,rtp"
DEMUXERS="rtsp,rtp,sdp,mov,h264,hevc,mpegps"
MUXERS="mp4,mov"
DECODERS="h264,hevc,aac,mp2,pcm_alaw,pcm_mulaw,adpcm_g726,adpcm_g722"
ENCODERS="mjpeg"
PARSERS="h264,hevc,aac,mpegaudio"
BSFS="h264_mp4toannexb,hevc_mp4toannexb,aac_adtstoasc,extract_extradata"
# macOS: найстаріша версія, на якій працюють бібліотеки (як LSMinimumSystemVersion пакета).
MACOS_MIN="11.0"

HW_FLAGS=""
CROSS_FLAGS=""
case "$OS" in
  Darwin)
    HW_FLAGS="--enable-videotoolbox --enable-hwaccel=h264_videotoolbox,hevc_videotoolbox"
    MAC_FLAGS="-arch $TARGET_ARCH -mmacosx-version-min=$MACOS_MIN"
    if [ "$TARGET_ARCH" != "$HOST_ARCH" ]; then
      ff_arch="$TARGET_ARCH"; [ "$ff_arch" = arm64 ] && ff_arch=aarch64
      CROSS_FLAGS="--enable-cross-compile --target-os=darwin --arch=$ff_arch"
    fi
    ;;
  Linux)
    if command -v pkg-config >/dev/null 2>&1 && pkg-config --exists libva libva-drm; then
      HW_FLAGS="--enable-vaapi --enable-hwaccel=h264_vaapi,hevc_vaapi"
    else
      echo "libva не знайдено: VAAPI буде вимкнено (встановіть libva-devel для апаратного декодування)"
    fi
    ;;
esac

cd "$SRCDIR"
EXTRA=()
if [ "$OS" = Darwin ]; then
  EXTRA=(--cc="clang -arch $TARGET_ARCH" --extra-cflags="$MAC_FLAGS" --extra-ldflags="$MAC_FLAGS")
fi
# shellcheck disable=SC2086
./configure ${EXTRA[@]+"${EXTRA[@]}"} $CROSS_FLAGS \
  --prefix="$PREFIX" \
  --enable-shared --disable-static --enable-pic \
  --disable-programs --enable-ffprobe \
  --disable-doc \
  --disable-autodetect --enable-pthreads --enable-zlib \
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
  $HW_FLAGS

make -j"$JOBS"
rm -rf "$PREFIX"
make install

# Склад збірки для scripts/build.sh (ті самі рядки, що в блоці компонентів вище).
# На macOS — ще й MACOS_MIN: стара збірка без нього перезбирається.
parts='^(PROTOCOLS|DEMUXERS|MUXERS|DECODERS|ENCODERS|PARSERS|BSFS)='
[ "$OS" = Darwin ] && parts='^(PROTOCOLS|DEMUXERS|MUXERS|DECODERS|ENCODERS|PARSERS|BSFS|MACOS_MIN)='
grep -E "$parts" "$ROOT/scripts/build-ffmpeg.sh" > "$PREFIX/components"

case "$OS" in
  Darwin) LIBVAR="DYLD_FALLBACK_LIBRARY_PATH" ;;
  *)      LIBVAR="LD_LIBRARY_PATH" ;;
esac
cat > "$PREFIX/env.sh" <<EOF
# Змінні для збірки (ffmpeg-sys-next) і запуску з цією копією FFmpeg.
export FFMPEG_DIR="$PREFIX"
export PKG_CONFIG_PATH="$PREFIX/lib/pkgconfig\${PKG_CONFIG_PATH:+:\$PKG_CONFIG_PATH}"
export $LIBVAR="$PREFIX/lib\${$LIBVAR:+:\$$LIBVAR}"
export PATH="$PREFIX/bin:\$PATH"
EOF

echo
echo "Готово: FFmpeg $FFMPEG_VERSION ($TARGET_ARCH) у $PREFIX"
"$PREFIX/bin/ffprobe" -hide_banner -version | head -1 || true
echo "Далі: source $PREFIX/env.sh"
