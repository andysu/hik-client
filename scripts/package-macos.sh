#!/usr/bin/env bash
# Пакет HikView.app для macOS (Intel або Apple Silicon — за архітектурою цього Mac).
#
# Збирає `hikview` у release, кладе в пакет разом з бібліотеками FFmpeg з
# third_party/ffmpeg (посилання на них переписуються на шлях усередині пакета),
# додає запускач із діалогами macOS (адреса реєстратора, логін, пароль) і підписує
# пакет локальним підписом (ad-hoc). Результат: dist/HikView.app і dist/HikView-<версія>-<арх>.zip.
#
# Використання (на Mac, після ./scripts/build-ffmpeg.sh):
#   ./scripts/package-macos.sh
#
# Пароль у пакет і на диск не записується: запускач питає його щоразу і передає
# застосунку через змінну середовища HIK_PASS. Адреса і логін запам'ятовуються в
# ~/Library/Application Support/HikView/launcher.conf.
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

# Ліцензія FFmpeg (LGPL): бібліотеки постачаються окремими файлами.
for lic in "$ROOT"/third_party/build/ffmpeg-*/COPYING.LGPLv2.1 "$ROOT"/third_party/build/ffmpeg-*/LICENSE.md; do
  if [ -f "$lic" ]; then cp "$lic" "$APP/Contents/Resources/FFmpeg-$(basename "$lic")"; fi
done

cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key><string>HikView</string>
  <key>CFBundleDisplayName</key><string>HikView</string>
  <key>CFBundleIdentifier</key><string>local.hikview.client</string>
  <key>CFBundleExecutable</key><string>HikViewLauncher</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
</dict>
</plist>
PLIST

# Запускач: діалоги macOS для адреси, логіна і пароля, далі hikview.
# Ім'я відрізняється від `hikview` не лише регістром: файлова система macOS зазвичай
# нечутлива до регістру, і `HikView` перезаписав би сам застосунок.
cat > "$APP/Contents/MacOS/HikViewLauncher" <<'LAUNCHER'
#!/bin/bash
# Запускач HikView: питає адресу реєстратора, логін і пароль і запускає hikview.
set -u
DIR="$(cd "$(dirname "$0")" && pwd)"
CONF_DIR="$HOME/Library/Application Support/HikView"
CONF="$CONF_DIR/launcher.conf"
LOG_DIR="$HOME/Library/Logs/HikView"
LOG="$LOG_DIR/hikview.log"

# Діалог із полем вводу; $1 — питання, $2 — типове значення, $3 = 1 — приховане поле.
# Значення передаються аргументами, тож лапки в них не ламають AppleScript.
ask() {
  /usr/bin/osascript - "$1" "$2" "$3" <<'OSA'
on run argv
  set q to item 1 of argv
  set d to item 2 of argv
  if item 3 of argv is "1" then
    set r to display dialog q default answer d with hidden answer with title "HikView" buttons {"Скасувати", "Далі"} default button "Далі" cancel button "Скасувати"
  else
    set r to display dialog q default answer d with title "HikView" buttons {"Скасувати", "Далі"} default button "Далі" cancel button "Скасувати"
  end if
  return text returned of r
end run
OSA
}

alert() {
  /usr/bin/osascript - "$1" >/dev/null <<'OSA'
on run argv
  display dialog (item 1 of argv) with title "HikView" buttons {"OK"} default button "OK" with icon stop
end run
OSA
}

HOST=""
USER_NAME="admin"
if [ -f "$CONF" ]; then
  HOST="$(sed -n 's/^host=//p' "$CONF" | head -1)"
  USER_NAME="$(sed -n 's/^user=//p' "$CONF" | head -1)"
fi

HOST="$(ask "Адреса реєстратора (IP або ім'я, без http://):" "$HOST" 0)" || exit 0
case "$HOST" in
  ""|*[!A-Za-z0-9.:-]*) alert "Адреса може містити лише латинські літери, цифри, крапки, двокрапки і дефіси."; exit 1 ;;
esac
USER_NAME="$(ask "Логін на реєстраторі:" "$USER_NAME" 0)" || exit 0
case "$USER_NAME" in
  ""|*[[:cntrl:]]*) alert "Логін не може бути порожнім."; exit 1 ;;
esac
PASS="$(ask "Пароль користувача $USER_NAME:" "" 1)" || exit 0

mkdir -p "$CONF_DIR" "$LOG_DIR"
printf 'host=%s\nuser=%s\n' "$HOST" "$USER_NAME" > "$CONF"

export HIK_PASS="$PASS"
unset PASS
"$DIR/hikview" --host "$HOST" --user "$USER_NAME" > "$LOG" 2>&1
code=$?
if [ "$code" -ne 0 ]; then
  alert "HikView завершився з помилкою (код $code).

$(tail -n 6 "$LOG")

Повний журнал: $LOG"
fi
exit "$code"
LAUNCHER
chmod +x "$APP/Contents/MacOS/HikViewLauncher"

# Застосунок має лишитися двійковим файлом Mach-O, а не скриптом.
if ! file "$APP/Contents/MacOS/hikview" | grep -q 'Mach-O'; then
  echo "Contents/MacOS/hikview не є двійковим файлом Mach-O" >&2
  exit 1
fi

echo "== підпис (ad-hoc)"
for f in "$FW"/*.dylib; do
  codesign --force --sign - "$f"
done
codesign --force --sign - "$APP/Contents/MacOS/hikview"
codesign --force --sign - "$APP"
codesign --verify --deep --strict "$APP"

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
