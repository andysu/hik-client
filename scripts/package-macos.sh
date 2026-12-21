#!/usr/bin/env bash
# Пакет HikView.app для macOS (Intel або Apple Silicon — за архітектурою цього Mac).
#
# Збирає `hikview` у release, кладе в пакет разом з бібліотеками FFmpeg з
# third_party/ffmpeg (посилання на них переписуються на шлях усередині пакета) і
# підписує пакет. Результат: dist/HikView.app і dist/HikView-<версія>-<арх>.zip.
#
# Використання (на Mac, після ./scripts/build-ffmpeg.sh; або ./scripts/build.sh --package):
#   ./scripts/package-macos.sh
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

if [ ! -f "$FFMPEG/env.sh" ]; then
  echo "Немає локальної збірки FFmpeg: спершу ./scripts/build-ffmpeg.sh" >&2
  exit 1
fi
# shellcheck disable=SC1091
source "$FFMPEG/env.sh"

echo "== збірка hikview $VERSION ($ARCH)"
(cd "$ROOT" && cargo build --release --locked -p hikview)

echo "== пакет $APP"
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Frameworks" "$APP/Contents/Resources"
cp "$ROOT/target/release/hikview" "$APP/Contents/MacOS/hikview"

# Бібліотеки, на які посилається файл, крім системних (/usr/lib, /System).
foreign_libs() {
  otool -L "$1" | tail -n +2 | awk '{print $1}' | grep -v -e '^/usr/lib/' -e '^/System/' -e '^@' || true
}

# Скопіювати в Frameworks усі несистемні бібліотеки (транзитивно) і переписати посилання
# на @executable_path/../Frameworks/<ім'я>.
FW="$APP/Contents/Frameworks"
queue="$APP/Contents/MacOS/hikview"
while [ -n "$queue" ]; do
  file="${queue%%$'\n'*}"
  if [ "$queue" = "$file" ]; then queue=""; else queue="${queue#*$'\n'}"; fi
  for dep in $(foreign_libs "$file"); do
    name="$(basename "$dep")"
    case "$dep" in
      "$FFMPEG"/*) ;;
      *) echo "Несистемна бібліотека поза third_party/ffmpeg: $dep (у $file)" >&2; exit 1 ;;
    esac
    if [ ! -f "$FW/$name" ]; then
      # Справжній файл замість символьного посилання.
      cp -L "$dep" "$FW/$name"
      chmod u+w "$FW/$name"
      install_name_tool -id "@executable_path/../Frameworks/$name" "$FW/$name"
      queue="${queue:+$queue$'\n'}$FW/$name"
    fi
    install_name_tool -change "$dep" "@executable_path/../Frameworks/$name" "$file"
  done
done

# Перевірка: жодних посилань на third_party і на абсолютні несистемні шляхи.
for f in "$APP/Contents/MacOS/hikview" "$FW"/*.dylib; do
  left="$(foreign_libs "$f")"
  if [ -n "$left" ]; then
    echo "Лишилися зовнішні посилання у $f:" >&2
    echo "$left" >&2
    exit 1
  fi
done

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

ZIP="$DIST/HikView-$VERSION-$ARCH.zip"
rm -f "$ZIP"
ditto -c -k --keepParent "$APP" "$ZIP"
shasum -a 256 "$ZIP" | tee "$ZIP.sha256"

echo "Готово: $APP"
echo "Архів: $ZIP"
echo "Бібліотеки в пакеті:"
ls -1 "$FW"
