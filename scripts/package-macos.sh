#!/usr/bin/env bash
# Пакет HikView.app для macOS: під процесор цього Mac або universal (Intel і Apple Silicon).
#
# Збирає `hikview` у release, кладе в пакет разом з бібліотеками FFmpeg з
# third_party/ffmpeg (посилання на них переписуються на шлях усередині пакета) і
# підписує пакет. Результат: dist/HikView.app, dist/HikView-<версія>-<арх>.zip і
# dist/HikView-<версія>-<арх>.dmg (з контрольними сумами .sha256).
#
# Використання (на Mac, після ./scripts/build-ffmpeg.sh; або ./scripts/build.sh --package):
#   ./scripts/package-macos.sh              # процесор цього Mac
#   ./scripts/package-macos.sh --universal  # Intel і Apple Silicon в одному пакеті:
#     FFmpeg для іншого процесора збирається в third_party/ffmpeg-<арх> (один раз,
#     кілька хвилин), Rust — через `rustup target add` (скрипт спитає).
#
# Підпис сталим сертифікатом «HikView Dev» з Keychain. Якщо його ще немає, скрипт
# пропонує створити власний (самопідписаний) сертифікат для підпису коду й імпортує його
# у Keychain входу — це робиться один раз. Зі сталим підписом Keychain пам'ятає дозвіл
# «Always Allow» між збірками; з ad-hoc підписом (змінюється з кожною збіркою) він після
# кожного перезбирання знову питає пароль входу, щоб дати доступ до збережених паролів.
#   HIKVIEW_SIGN_IDENTITY="Інша назва" — інший сертифікат (назва або відбиток SHA-1);
#   HIKVIEW_SIGN_IDENTITY=-            — ad-hoc, без сертифіката.
#
# Пакет запускає hikview без аргументів: відкривається екран пристроїв (Фаза 8).
# Паролі — у Keychain, журнал — ~/Library/Logs/HikView/hikview.log (з ротацією).
#
# Сумісно з bash 3.2 (стандартний на macOS).
set -euo pipefail

UNIVERSAL=0
for arg in "$@"; do
  case "$arg" in
    --universal) UNIVERSAL=1 ;;
    *) echo "Невідома опція: $arg (є --universal)" >&2; exit 1 ;;
  esac
done

if [ "$(uname -s)" != "Darwin" ]; then
  echo "Пакет HikView.app збирається лише на macOS" >&2
  exit 1
fi

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
FFMPEG="$ROOT/third_party/ffmpeg"
DIST="$ROOT/dist"
APP="$DIST/HikView.app"
ARCH="$(uname -m)"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)"
SIGN_ID="${HIKVIEW_SIGN_IDENTITY:-HikView Dev}"
[ "$SIGN_ID" = "-" ] && SIGN_ID=""

# Запитати так/ні; без термінала — «ні».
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

# Чи є сертифікат для підпису коду з такою назвою або відбитком. Без -v: власний
# сертифікат, якому система не довіряє (CSSMERR_TP_NOT_TRUSTED), для підпису придатний,
# але -v його не показує.
identity_found() {
  local ids
  ids="$(security find-identity -p codesigning 2>/dev/null || true)"
  printf '%s\n' "$ids" | grep -qF -e "\"$1\"" -e " $1 "
}

# Створити самопідписаний сертифікат для підпису коду і імпортувати його в Keychain за
# замовчуванням (Keychain входу). Ключ і тимчасовий пароль p12 живуть лише в тимчасовому
# каталозі, який видаляється. Доступ до ключа без запиту — лише для codesign (-T).
# Тіло — у підоболонці: тимчасовий каталог видаляється на виході з неї.
create_identity() (
  name="$1"
  legacy=""
  tmp="$(mktemp -d)"
  trap 'rm -rf "$tmp"' EXIT
  # LibreSSL з macOS: його p12 Keychain імпортує без додаткових опцій; OpenSSL 3 (наприклад,
  # з Homebrew) потребує -legacy, інакше імпорт відмовляє.
  openssl=/usr/bin/openssl
  [ -x "$openssl" ] || openssl=openssl
  "$openssl" version | grep -q LibreSSL || legacy="-legacy"
  cat > "$tmp/cert.cnf" <<CNF
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
CN = $name
[ext]
basicConstraints = critical,CA:false
keyUsage = critical,digitalSignature
extendedKeyUsage = critical,codeSigning
CNF
  (umask 077
   "$openssl" req -x509 -newkey rsa:2048 -nodes -days 3650 -config "$tmp/cert.cnf" \
     -keyout "$tmp/key.pem" -out "$tmp/cert.pem" 2>/dev/null)
  pass="$(LC_ALL=C tr -dc 'A-Za-z0-9' </dev/urandom | head -c 24 || true)"
  # shellcheck disable=SC2086
  "$openssl" pkcs12 -export $legacy -name "$name" -inkey "$tmp/key.pem" -in "$tmp/cert.pem" \
    -out "$tmp/id.p12" -passout "pass:$pass"
  security import "$tmp/id.p12" -P "$pass" -T /usr/bin/codesign >/dev/null
  identity_found "$name"
)

# Сертифікат — до збірки, щоб не чекати її марно.
if [ -n "$SIGN_ID" ] && ! identity_found "$SIGN_ID"; then
  echo "Сертифіката для підпису коду «${SIGN_ID}» у Keychain немає."
  echo "Без нього пакет підписується ad-hoc, і Keychain питатиме пароль входу після кожного"
  echo "перезбирання. Власний сертифікат (самопідписаний, на 10 років, лише для цього Mac)"
  echo "створюється один раз і імпортується у Keychain входу."
  if ask "Створити сертифікат «${SIGN_ID}»?" && create_identity "$SIGN_ID"; then
    echo "Сертифікат «${SIGN_ID}» створено."
  else
    echo "Сертифікат не створено: підпис ad-hoc."
    SIGN_ID=""
  fi
fi

# Процесори пакета: цей Mac або обидва (universal: Intel і Apple Silicon).
if [ "$UNIVERSAL" = 1 ]; then ARCHS="x86_64 arm64"; ARCHNAME="universal"; else ARCHS="$ARCH"; ARCHNAME="$ARCH"; fi

# Каталог FFmpeg для процесора: для цього Mac — third_party/ffmpeg, для іншого —
# third_party/ffmpeg-<арх> (scripts/build-ffmpeg.sh з FFMPEG_ARCH).
ffmpeg_dir() {
  if [ "$1" = "$ARCH" ]; then echo "$FFMPEG"; else echo "$ROOT/third_party/ffmpeg-$1"; fi
}
rust_target() {
  case "$1" in x86_64) echo x86_64-apple-darwin ;; arm64) echo aarch64-apple-darwin ;; esac
}

# Чому збірка FFmpeg застаріла (порожньо — актуальна): версія з заголовка (ffprobe
# іншого процесора тут може не запуститися) і склад — як у scripts/build.sh.
ffmpeg_stale() {
  local dir="$1" want have parts
  want="$(sed -n 's/^FFMPEG_VERSION="\(.*\)"/\1/p' "$ROOT/scripts/build-ffmpeg.sh")"
  have="$(sed -n 's/^#define FFMPEG_VERSION "n\{0,1\}\(.*\)"/\1/p' "$dir/include/libavutil/ffversion.h" 2>/dev/null)"
  parts='^(PROTOCOLS|DEMUXERS|MUXERS|DECODERS|ENCODERS|PARSERS|BSFS|MACOS_MIN)='
  if [ ! -f "$dir/env.sh" ]; then
    echo "ще немає"
  elif [ "$have" != "$want" ]; then
    echo "версія ${have:-невідома}, потрібна $want"
  elif [ "$(cat "$dir/components" 2>/dev/null)" != "$(grep -E "$parts" "$ROOT/scripts/build-ffmpeg.sh")" ]; then
    echo "змінився склад збірки"
  fi
}

for a in $ARCHS; do
  dir="$(ffmpeg_dir "$a")"
  why="$(ffmpeg_stale "$dir")"
  if [ -n "$why" ]; then
    if [ "$a" = "$ARCH" ]; then
      echo "FFmpeg у third_party/ffmpeg: $why — спершу ./scripts/build.sh або ./scripts/build-ffmpeg.sh" >&2
      exit 1
    fi
    echo "== FFmpeg для $a: $why (кілька хвилин)"
    FFMPEG_ARCH="$a" "$ROOT/scripts/build-ffmpeg.sh"
  fi
  [ "$a" = "$ARCH" ] && [ "$UNIVERSAL" = 0 ] && continue
  t="$(rust_target "$a")"
  if command -v rustup >/dev/null 2>&1 && ! rustup target list --installed | grep -qx "$t"; then
    echo "Для збірки під $a потрібна стандартна бібліотека Rust для $t (rustup)."
    if ask "Встановити (rustup target add $t)?"; then
      rustup target add "$t"
    else
      echo "Без неї пакет під $a не зібрати." >&2
      exit 1
    fi
  fi
done

# Бібліотеки, на які посилається файл, крім системних (/usr/lib, /System).
foreign_libs() {
  otool -L "$1" | tail -n +2 | awk '{print $1}' | grep -v -e '^/usr/lib/' -e '^/System/' -e '^@' || true
}

# install_name_tool без попередження «invalidate the code signature» (arm64: підпис
# ставиться наново наприкінці); інші повідомлення лишаються.
quiet_names() {
  install_name_tool "$@" 2> >(grep -v 'invalidate the code signature' >&2)
}

# Тонкий (один процесор) набір: OUT/hikview і OUT/Frameworks з бібліотеками FFmpeg
# (транзитивно), посилання переписано на @executable_path/../Frameworks/<ім'я>.
bundle_thin() {
  local bin="$1" ffdir="$2" out="$3" queue file dep name left f
  rm -rf "$out"
  mkdir -p "$out/Frameworks"
  cp "$bin" "$out/hikview"
  queue="$out/hikview"
  while [ -n "$queue" ]; do
    file="${queue%%$'\n'*}"
    if [ "$queue" = "$file" ]; then queue=""; else queue="${queue#*$'\n'}"; fi
    for dep in $(foreign_libs "$file"); do
      name="$(basename "$dep")"
      case "$dep" in
        "$ffdir"/*) ;;
        *) echo "Несистемна бібліотека поза $ffdir: $dep (у $file)" >&2; exit 1 ;;
      esac
      if [ ! -f "$out/Frameworks/$name" ]; then
        # Справжній файл замість символьного посилання.
        cp -L "$dep" "$out/Frameworks/$name"
        chmod u+w "$out/Frameworks/$name"
        quiet_names -id "@executable_path/../Frameworks/$name" "$out/Frameworks/$name"
        queue="${queue:+$queue$'\n'}$out/Frameworks/$name"
      fi
      quiet_names -change "$dep" "@executable_path/../Frameworks/$name" "$file"
    done
  done
  # Перевірка: жодних посилань на third_party і на абсолютні несистемні шляхи.
  for f in "$out/hikview" "$out/Frameworks"/*.dylib; do
    left="$(foreign_libs "$f")"
    if [ -n "$left" ]; then
      echo "Лишилися зовнішні посилання у $f:" >&2
      echo "$left" >&2
      exit 1
    fi
  done
}

STAGE="$DIST/.stage"
rm -rf "$STAGE"
for a in $ARCHS; do
  dir="$(ffmpeg_dir "$a")"
  t="$(rust_target "$a")"
  echo "== збірка hikview $VERSION ($a)"
  # Лише змінні збірки з env.sh: шляхи запуску (DYLD_*) пакету не потрібні. Один
  # процесор — без --target, у target/release (як build.sh, без повторної збірки).
  if [ "$UNIVERSAL" = 1 ]; then
    (cd "$ROOT" &&
      FFMPEG_DIR="$dir" PKG_CONFIG_PATH="$dir/lib/pkgconfig" PKG_CONFIG_ALLOW_CROSS=1 \
      MACOSX_DEPLOYMENT_TARGET=11.0 cargo build --release --locked -p hikview --target "$t")
    bin="$ROOT/target/$t/release/hikview"
  else
    (cd "$ROOT" &&
      FFMPEG_DIR="$dir" PKG_CONFIG_PATH="$dir/lib/pkgconfig" \
      MACOSX_DEPLOYMENT_TARGET=11.0 cargo build --release --locked -p hikview)
    bin="$ROOT/target/release/hikview"
  fi
  bundle_thin "$bin" "$dir" "$STAGE/$a"
done

echo "== пакет $APP"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Frameworks" "$APP/Contents/Resources"
FW="$APP/Contents/Frameworks"
if [ "$UNIVERSAL" = 1 ]; then
  # Склеїти однойменні файли обох процесорів (версія FFmpeg однакова — імена теж).
  lipo -create "$STAGE/x86_64/hikview" "$STAGE/arm64/hikview" -output "$APP/Contents/MacOS/hikview"
  for lib in "$STAGE/x86_64/Frameworks"/*.dylib; do
    name="$(basename "$lib")"
    if [ ! -f "$STAGE/arm64/Frameworks/$name" ]; then
      echo "Бібліотеки $name немає в збірці arm64: версії FFmpeg різні?" >&2
      exit 1
    fi
    lipo -create "$lib" "$STAGE/arm64/Frameworks/$name" -output "$FW/$name"
  done
  for lib in "$STAGE/arm64/Frameworks"/*.dylib; do
    if [ ! -f "$FW/$(basename "$lib")" ]; then
      echo "Бібліотеки $(basename "$lib") немає в збірці x86_64: версії FFmpeg різні?" >&2
      exit 1
    fi
  done
else
  cp "$STAGE/$ARCH/hikview" "$APP/Contents/MacOS/hikview"
  cp "$STAGE/$ARCH/Frameworks"/*.dylib "$FW/"
fi
rm -rf "$STAGE"
echo "  процесори: $(lipo -archs "$APP/Contents/MacOS/hikview")"

# Іконка пакета — темна (на світлому Dock теж читається); під час роботи застосунок
# ставить у Dock іконку за темою (Фаза 8.7).
cp "$ROOT/packaging/icon/icns/hikvision-dark.icns" "$APP/Contents/Resources/HikView.icns"

# Ліцензія FFmpeg (LGPL): бібліотеки постачаються окремими файлами.
for lic in "$ROOT"/third_party/build/ffmpeg-*/COPYING.LGPLv2.1 "$ROOT"/third_party/build/ffmpeg-*/LICENSE.md; do
  if [ -f "$lic" ]; then cp "$lic" "$APP/Contents/Resources/FFmpeg-$(basename "$lic")"; fi
done
# Версія і джерела FFmpeg (вимога LGPL), ліцензія HikView (MIT) — Фаза 13.A.
FF_VERSION=$(sed -n 's/^FFMPEG_VERSION="\(.*\)"/\1/p' "$ROOT/scripts/build-ffmpeg.sh")
{
  echo "FFmpeg $FF_VERSION (LGPL 2.1 або новіша): бібліотеки в Contents/Frameworks, зібрані без змін коду"
  echo "скриптом scripts/build-ffmpeg.sh (без GPL-частин і без nonfree)."
  echo "Джерела FFmpeg: https://ffmpeg.org/releases/ffmpeg-$FF_VERSION.tar.xz"
  if [ -f "$ROOT/third_party/ffmpeg/components" ]; then
    echo "Складові збірки:"
    cat "$ROOT/third_party/ffmpeg/components"
  fi
} > "$APP/Contents/Resources/FFmpeg-SOURCE.txt"
cp "$ROOT/LICENSE" "$APP/Contents/Resources/LICENSE"

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>HikView</string>
  <key>CFBundleDisplayName</key><string>HikView</string>
  <key>CFBundleIdentifier</key><string>local.hikview.client</string>
  <key>CFBundleExecutable</key><string>hikview</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>CFBundleIconFile</key><string>HikView</string>
</dict>
</plist>
PLIST


# Застосунок має лишитися двійковим файлом Mach-O, а не скриптом.
if ! file "$APP/Contents/MacOS/hikview" | grep -q 'Mach-O'; then
  echo "Contents/MacOS/hikview не є двійковим файлом Mach-O" >&2
  exit 1
fi

if [ -n "$SIGN_ID" ]; then
  echo "== підпис сертифікатом «${SIGN_ID}»"
  # Без мітки часу: її сервер — лише для сертифікатів Apple, і вона потребує мережі.
  # Перший підпис macOS може спитати дозвіл codesign на ключ — «Always Allow».
  SIGN=(--force --timestamp=none --sign "$SIGN_ID")
else
  echo "== підпис ad-hoc (Keychain питатиме пароль після кожного перезбирання; див. docs/macos-dev.md)"
  SIGN=(--force --sign -)
fi
for f in "$FW"/*.dylib; do
  codesign "${SIGN[@]}" "$f"
done
codesign "${SIGN[@]}" "$APP/Contents/MacOS/hikview"
codesign "${SIGN[@]}" "$APP"
codesign --verify --deep --strict "$APP"
# Чим підписано: Identifier, Authority (сертифікат) або Signature=adhoc.
codesign -dvv "$APP" 2>&1 | grep -E '^(Identifier|Authority|Signature)=' | sed 's/^/  /' || true

echo "== перевірка запуску"
"$APP/Contents/MacOS/hikview" --help >/dev/null

ZIP="$DIST/HikView-$VERSION-$ARCHNAME.zip"
rm -f "$ZIP"
ditto -c -k --keepParent "$APP" "$ZIP"

# Образ диска: пакет і посилання на «Програми» — перетягнути для встановлення.
DMG="$DIST/HikView-$VERSION-$ARCHNAME.dmg"
DMGDIR="$DIST/.dmg"
rm -rf "$DMGDIR" "$DMG"
mkdir -p "$DMGDIR"
ditto "$APP" "$DMGDIR/HikView.app"
ln -s /Applications "$DMGDIR/Applications"
hdiutil create -quiet -volname "HikView $VERSION" -srcfolder "$DMGDIR" -fs HFS+ -format UDZO -ov "$DMG"
rm -rf "$DMGDIR"
if [ -n "$SIGN_ID" ]; then codesign --force --timestamp=none --sign "$SIGN_ID" "$DMG"; fi

(cd "$DIST" && shasum -a 256 "$(basename "$ZIP")" | tee "$(basename "$ZIP").sha256" &&
  shasum -a 256 "$(basename "$DMG")" | tee "$(basename "$DMG").sha256")

echo "Готово: $APP"
echo "Архів: $ZIP"
echo "Образ диска: $DMG"
echo "Бібліотеки в пакеті:"
ls -1 "$FW"
