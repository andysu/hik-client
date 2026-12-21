#!/usr/bin/env bash
# Локальна збірка HikView на Linux і macOS однією командою (Фаза 13.1.1).
#
# Перевіряє, що встановлено (Rust, компілятор C, make, libclang, утиліти, на Linux — libva
# для апаратного декодування), для відсутнього показує команду встановлення й після
# підтвердження запускає її; збирає FFmpeg (scripts/build-ffmpeg.sh), якщо його ще немає
# або версія інша, і release-збірку hikview та hikview-probe.
#
# Використання:
#   ./scripts/build.sh             # перевірка, FFmpeg за потреби, збірка
#   ./scripts/build.sh --pull      # спершу оновити код з сервера (git pull --ff-only)
#   ./scripts/build.sh --package   # macOS: ще й dist/HikView.app, zip і dmg
#   ./scripts/build.sh --universal # macOS: пакет для Intel і Apple Silicon
#   ./scripts/build.sh --check     # лише показати, що встановлено, нічого не змінюючи
#
# Пакет macOS підписується сталим сертифікатом «HikView Dev»; якщо його немає, скрипт
# пропонує створити власний (один раз). Тоді Keychain не питає пароль входу після кожного
# перезбирання. HIKVIEW_SIGN_IDENTITY — інший сертифікат, «-» — підпис ad-hoc.
#
# Нічого не встановлює без запиту «Встановити? [y/N]»; sudo пароль питає сам.
# Сумісно з bash 3.2 (стандартний на macOS).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
FFMPEG="$ROOT/third_party/ffmpeg"
OS="$(uname -s)"
MIN_RUST="1.95"

PULL=0
PACKAGE=0
UNIVERSAL=0
CHECK=0
for a in "$@"; do
  case "$a" in
    --pull) PULL=1 ;;
    --package) PACKAGE=1 ;;
    --universal) PACKAGE=1; UNIVERSAL=1 ;;
    --check) CHECK=1 ;;
    -h|--help) sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "Невідомий аргумент: $a (див. --help)" >&2; exit 2 ;;
  esac
done

case "$OS" in
  Linux|Darwin) ;;
  *) echo "Цей скрипт — для Linux і macOS; на Windows: scripts\\build.ps1" >&2; exit 1 ;;
esac
if [ "$PACKAGE" = 1 ] && [ "$OS" != Darwin ]; then
  echo "--package працює лише на macOS" >&2
  exit 2
fi

have() { command -v "$1" >/dev/null 2>&1; }

# Запитати так/ні; без термінала (наприклад, у CI) — «ні».
ask() {
  local ans=""
  if [ ! -t 0 ]; then
    echo "$1 [y/N] (немає термінала — ні)"
    return 1
  fi
  printf '%s [y/N] ' "$1"
  read -r ans || true
  case "$ans" in y|Y|yes|так|Так|т) return 0 ;; *) return 1 ;; esac
}

SUDO=""
if [ "$(id -u)" != 0 ]; then SUDO="sudo"; fi

# ---------- менеджер пакетів (Linux) ----------
PM=""
if [ "$OS" = Linux ]; then
  if have dnf; then PM=dnf
  elif have apt-get; then PM=apt
  elif have pacman; then PM=pacman
  elif have zypper; then PM=zypper
  fi
fi

# Назва пакета для компонента в цьому менеджері пакетів.
pkg_for() {
  case "$PM:$1" in
    *:git) echo git ;;
    *:curl) echo curl ;;
    *:tar) echo tar ;;
    dnf:cc|zypper:cc) echo gcc ;;
    apt:cc|apt:make) echo build-essential ;;
    pacman:cc|pacman:make) echo base-devel ;;
    dnf:make|zypper:make) echo make ;;
    apt:xz) echo xz-utils ;;
    *:xz) echo xz ;;
    dnf:pkg-config) echo pkgconf-pkg-config ;;
    apt:pkg-config|zypper:pkg-config) echo pkg-config ;;
    pacman:pkg-config) echo pkgconf ;;
    dnf:libclang) echo clang-libs ;;
    apt:libclang) echo libclang-dev ;;
    pacman:libclang) echo clang ;;
    zypper:libclang) echo clang-devel ;;
    dnf:libva|zypper:libva) echo libva-devel ;;
    apt:libva) echo libva-dev ;;
    pacman:libva) echo libva ;;
  esac
}

install_cmd() {
  case "$PM" in
    dnf) echo "$SUDO dnf install -y $1" ;;
    apt) echo "$SUDO apt-get update && $SUDO apt-get install -y $1" ;;
    pacman) echo "$SUDO pacman -S --needed --noconfirm $1" ;;
    zypper) echo "$SUDO zypper install -y $1" ;;
  esac
}

# ---------- перевірки ----------
libclang_found() {
  if [ -n "${LIBCLANG_PATH:-}" ] && ls "$LIBCLANG_PATH"/libclang* >/dev/null 2>&1; then return 0; fi
  if [ "$OS" = Darwin ]; then
    [ -n "$(macos_libclang_dir)" ]
    return
  fi
  # Без `grep -q`: з pipefail ранній вихід grep дає ldconfig SIGPIPE і хибне «немає».
  if have ldconfig && ldconfig -p 2>/dev/null | grep -E 'libclang(-[0-9.]+)?\.so' >/dev/null; then
    return 0
  fi
  ls /usr/lib/llvm-*/lib/libclang*.so* /usr/lib*/libclang.so* /usr/lib/*-linux-gnu/libclang*.so* \
    >/dev/null 2>&1
}

macos_libclang_dir() {
  local base d
  base="$(xcode-select -p 2>/dev/null || true)"
  [ -n "$base" ] || return 0
  for d in "$base/usr/lib" "$base/Toolchains/XcodeDefault.xctoolchain/usr/lib"; do
    if [ -f "$d/libclang.dylib" ]; then echo "$d"; return 0; fi
  done
}

libva_found() { have pkg-config && pkg-config --exists libva libva-drm; }

# Перевірити компонент: name, опис, команда перевірки. Друкує рядок таблиці.
MISSING=""
MISSING_OPT=""
check() {
  local name="$1" what="$2" kind="$3"
  shift 3
  if "$@"; then
    printf '  %-11s %s — є\n' "$name" "$what"
  else
    if [ "$kind" = opt ]; then
      printf '  %-11s %s — немає\n' "$name" "$what"
      MISSING_OPT="$MISSING_OPT $name"
    else
      printf '  %-11s %s — БРАКУЄ\n' "$name" "$what"
      MISSING="$MISSING $name"
    fi
  fi
}

clt_found() { xcode-select -p >/dev/null 2>&1 && have cc && have make; }

survey() {
  MISSING=""
  MISSING_OPT=""
  echo "== Компоненти ($OS$( [ -n "$PM" ] && echo ", менеджер пакетів $PM"))"
  if [ "$OS" = Darwin ]; then
    check xcode-clt "Xcode Command Line Tools: компілятор, make, git, libclang" req clt_found
    check git "Git" req have git
    check curl "завантаження FFmpeg" req have curl
    check tar "розпакування FFmpeg" req have tar
    check libclang "bindgen для ffmpeg-next (у Command Line Tools)" req libclang_found
  else
    check git "Git" req have git
    check cc "компілятор C (FFmpeg, aws-lc)" req have cc
    check make "make (FFmpeg)" req have make
    check curl "завантаження FFmpeg" req have curl
    check tar "розпакування FFmpeg" req have tar
    check xz "розпакування .tar.xz" req have xz
    check pkg-config "пошук libva" req have pkg-config
    check libclang "bindgen для ffmpeg-next" req libclang_found
    check libva "апаратне декодування VA-API (необов'язково)" opt libva_found
  fi
  check rust "Rust (rustup, cargo)" req have cargo
}

# Встановити відсутнє з набору (через пробіл) після підтвердження.
offer_install() {
  local set="$1" label="$2" pkgs="" n p
  for n in $set; do
    [ "$n" = rust ] && continue
    p="$(pkg_for "$n")"
    [ -n "$p" ] || continue
    case " $pkgs " in *" $p "*) ;; *) pkgs="$pkgs $p" ;; esac
  done
  pkgs="${pkgs# }"
  [ -n "$pkgs" ] || return 0
  local cmd
  cmd="$(install_cmd "$pkgs")"
  echo
  echo "$label: $pkgs"
  echo "Команда: $cmd"
  if ask "Встановити?"; then
    eval "$cmd"
  else
    return 1
  fi
}

install_rust() {
  echo
  echo "Rust не знайдено. Встановлення — офіційним rustup (https://rustup.rs), у ~/.cargo, без sudo:"
  echo "  curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y"
  if ask "Встановити?"; then
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y
    # shellcheck disable=SC1091
    . "$HOME/.cargo/env"
  else
    return 1
  fi
}

# Чи версія $1 не менша за $2 (лише major.minor).
version_ge() {
  local a1 a2 b1 b2
  a1="${1%%.*}"; a2="${1#*.}"; a2="${a2%%.*}"
  b1="${2%%.*}"; b2="${2#*.}"; b2="${b2%%.*}"
  [ "$a1" -gt "$b1" ] || { [ "$a1" -eq "$b1" ] && [ "$a2" -ge "$b2" ]; }
}

# cargo з ~/.cargo, якщо PATH його ще не містить (свіжий rustup без нового входу).
if ! have cargo && [ -f "$HOME/.cargo/env" ]; then
  # shellcheck disable=SC1091
  . "$HOME/.cargo/env"
fi

survey
if [ "$CHECK" = 1 ]; then
  if [ -n "$MISSING" ]; then echo; echo "Бракує:$MISSING"; exit 1; fi
  exit 0
fi

# ---------- встановлення відсутнього ----------
if [ -n "$MISSING$MISSING_OPT" ]; then
  if [ "$OS" = Darwin ]; then
    case " $MISSING " in
      *" xcode-clt "*|*" libclang "*|*" git "*)
        echo
        echo "Потрібні Xcode Command Line Tools: xcode-select --install"
        if ask "Запустити встановлення?"; then
          xcode-select --install || true
          echo "Дочекайтеся кінця встановлення у вікні macOS і запустіть цей скрипт ще раз."
        fi
        exit 1
        ;;
    esac
  else
    if [ -z "$PM" ] && [ -n "${MISSING// rust/}" ]; then
      echo "Менеджер пакетів не розпізнано (dnf, apt, pacman, zypper): встановіть відсутнє вручну." >&2
      exit 1
    fi
    if [ -n "${MISSING// rust/}" ]; then
      offer_install "$MISSING" "Потрібні пакети" || { echo "Без них збірка неможлива." >&2; exit 1; }
    fi
    if [ -n "$MISSING_OPT" ] && [ -n "$PM" ]; then
      offer_install "$MISSING_OPT" "Необов'язкові пакети (без них відео декодується лише процесором)" || true
    fi
  fi
  case " $MISSING " in
    *" rust "*) install_rust || { echo "Без Rust збірка неможлива." >&2; exit 1; } ;;
  esac
  echo
  survey
  if [ -n "$MISSING" ]; then
    echo "Досі бракує:$MISSING" >&2
    exit 1
  fi
fi

cd "$ROOT"

# Версія Rust: rust-toolchain.toml вимагає stable, egui — щонайменше $MIN_RUST.
RUSTC_VER="$(rustc --version | awk '{print $2}')"
if ! version_ge "$RUSTC_VER" "$MIN_RUST"; then
  echo
  echo "Rust $RUSTC_VER застарий, потрібен $MIN_RUST або новіший."
  if have rustup && ask "Оновити (rustup update stable)?"; then
    rustup update stable
  else
    exit 1
  fi
fi

# ---------- оновлення коду ----------
if [ "$PULL" = 1 ]; then
  echo
  echo "== Оновлення коду"
  if [ -n "$(git status --porcelain --untracked-files=no)" ]; then
    echo "Є незакомічені зміни, оновлення пропущено, щоб їх не зачепити:" >&2
    git status --short --untracked-files=no >&2
    exit 1
  fi
  if ! git pull --ff-only; then
    echo "Не вдалося оновити без злиття (гілки розійшлися): розберіться вручну." >&2
    exit 1
  fi
fi

# ---------- FFmpeg ----------
WANT_FF="$(sed -n 's/^FFMPEG_VERSION="\(.*\)"/\1/p' "$ROOT/scripts/build-ffmpeg.sh")"
ff_probe() {
  # shellcheck disable=SC1091
  (. "$FFMPEG/env.sh" && ffprobe -hide_banner "$@") 2>/dev/null
}
NEED_FF=""
if [ ! -f "$FFMPEG/env.sh" ] || [ ! -x "$FFMPEG/bin/ffprobe" ]; then
  NEED_FF="локальної збірки FFmpeg ще немає"
else
  HAVE_FF="$(ff_probe -version | awk 'NR == 1 {print $3}' || true)"
  parts='^(PROTOCOLS|DEMUXERS|MUXERS|DECODERS|ENCODERS|PARSERS|BSFS)='
  [ "$OS" = Darwin ] && parts='^(PROTOCOLS|DEMUXERS|MUXERS|DECODERS|ENCODERS|PARSERS|BSFS|MACOS_MIN)='
  WANT_PARTS="$(grep -E "$parts" "$ROOT/scripts/build-ffmpeg.sh")"
  if [ "$HAVE_FF" != "$WANT_FF" ]; then
    NEED_FF="у third_party/ffmpeg версія ${HAVE_FF:-невідома}, потрібна $WANT_FF"
  elif [ "$(cat "$FFMPEG/components" 2>/dev/null)" != "$WANT_PARTS" ]; then
    NEED_FF="змінився склад збірки (нові демультиплексори чи кодери)"
  elif [ "$OS" = Linux ] && libva_found && ! ff_probe -buildconf | grep -e --enable-vaapi >/dev/null; then
    echo
    echo "FFmpeg зібрано без VA-API, а libva тепер є."
    if ask "Перезібрати FFmpeg з апаратним декодуванням (кілька хвилин)?"; then
      NEED_FF="перезбірка з VA-API"
    fi
  fi
fi
if [ -n "$NEED_FF" ]; then
  echo
  echo "== FFmpeg $WANT_FF: $NEED_FF"
  "$ROOT/scripts/build-ffmpeg.sh"
fi
# shellcheck disable=SC1091
. "$FFMPEG/env.sh"
if [ "$OS" = Darwin ] && [ -z "${LIBCLANG_PATH:-}" ]; then
  LIBCLANG_PATH="$(macos_libclang_dir)"
  export LIBCLANG_PATH
fi
# macOS: найстаріша підтримувана версія (як у FFmpeg і Info.plist); та сама змінна в
# package-macos.sh, щоб пакет не перезбирав усе заново.
[ "$OS" = Darwin ] && export MACOSX_DEPLOYMENT_TARGET=11.0

# ---------- збірка ----------
echo
echo "== Збірка (cargo build --release)"
START=$(date +%s)
cargo build --release --locked -p hikview -p hikview-probe
echo "Зібрано за $(( $(date +%s) - START )) с"

if [ "$PACKAGE" = 1 ]; then
  echo
  if [ "$UNIVERSAL" = 1 ]; then
    "$ROOT/scripts/package-macos.sh" --universal
  else
    "$ROOT/scripts/package-macos.sh"
  fi
fi

echo
echo "== Готово"
"$ROOT/target/release/hikview" --version
echo "Файли: $ROOT/target/release/hikview, $ROOT/target/release/hikview-probe"
echo "Запуск (бібліотеки FFmpeg — з third_party/ffmpeg):"
echo "  source third_party/ffmpeg/env.sh && target/release/hikview"
if [ "$PACKAGE" = 1 ]; then
  echo "Пакет: open dist/HikView.app"
fi
