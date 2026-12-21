#!/usr/bin/env bash
# Реліз HikView на GitHub (Фаза 14.U.3).
#
# Публікується лише чистий коміт, на якому стоїть тег vX.Y.Z з версією з Cargo.toml і який
# разом із тегом уже є на origin. Пакет цієї ОС збирається з цього коміту після
# scripts/check.sh: macOS — universal .dmg (package-macos.sh --universal; zip поруч не
# публікується — програма оновлюється з .dmg), Linux —
# .tar.gz (package-linux.sh). Опис релізу — розділ «## X.Y.Z» з CHANGELOG.md; поруч із
# пакетами — SHA256SUMS. Перед публікацією через gh скрипт показує, що саме піде на
# GitHub, і чекає відповіді «y»; без термінала нічого не публікує.
#
# Використання:
#   ./scripts/release.sh                 # новий реліз vX.Y.Z з пакетом цієї ОС
#   ./scripts/release.sh --add           # пакет цієї ОС — у наявний реліз (наприклад, з Mac)
#   ./scripts/release.sh --add ФАЙЛ...   # готові пакети HikView-X.Y.Z-… у наявний реліз
#                                        # (наприклад, zip з scripts/build.ps1 на Windows)
#   ./scripts/release.sh --dry-run [...] # усе, крім публікації
#
# Сумісно з bash 3.2 (стандартний на macOS).
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
DIST="$ROOT/dist"

ADD=0
DRY=0
FILES=()
for arg in "$@"; do
  case "$arg" in
    --add) ADD=1 ;;
    --dry-run) DRY=1 ;;
    -h|--help) awk 'NR > 1 && /^#/ { sub(/^# ?/, ""); print; next } NR > 1 { exit }' "$0"; exit 0 ;;
    -*) echo "Невідома опція: $arg (є --add, --dry-run)" >&2; exit 1 ;;
    *) FILES+=("$arg") ;;
  esac
done

die() { echo "$*" >&2; exit 1; }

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

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then sha256sum "$@"; else shasum -a 256 "$@"; fi
}

if [ "${#FILES[@]}" -gt 0 ] && [ "$ADD" = 0 ]; then
  die "Готові файли довантажуються лише з --add"
fi
command -v git >/dev/null 2>&1 || die "Немає git"
command -v gh >/dev/null 2>&1 || die "Немає gh (GitHub CLI): https://cli.github.com"

cd "$ROOT"
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)"
echo "$VERSION" | grep -Eq '^[0-9]+\.[0-9]+\.[0-9]+$' || die "Версія в Cargo.toml не X.Y.Z: «${VERSION}»"
TAG="v$VERSION"

# Робоче дерево без змін і без нових файлів (dist/ і target/ ігноруються Git).
require_clean() {
  local dirty
  dirty="$(git status --porcelain)"
  if [ -n "$dirty" ]; then
    echo "Є незакомічені зміни або нові файли ($1):" >&2
    echo "$dirty" >&2
    exit 1
  fi
}

echo "== перевірка коміту для $TAG"
require_clean "реліз — лише з чистого коміту"
git fetch --quiet --tags origin
HEAD="$(git rev-parse HEAD)"
# Як у crates/core/build.rs (--version пакета): рівно 7 знаків, незалежно від core.abbrev.
SHORT="$(git rev-parse --short=7 HEAD)"
TAG_COMMIT="$(git rev-parse -q --verify "refs/tags/$TAG^{commit}" || true)"
[ -n "$TAG_COMMIT" ] ||
  die "Немає тегу $TAG (версія з Cargo.toml). Тег ставиться разом із версією: git tag -a $TAG -m \"HikView $VERSION\" && git push origin $TAG"
[ "$TAG_COMMIT" = "$HEAD" ] ||
  die "Тег $TAG стоїть на $(git rev-parse --short=7 "$TAG_COMMIT"), а поточний коміт — $SHORT. Реліз збирається з коміту тегу: git checkout $TAG"
# Тег на origin (для анотованого тегу ls-remote дає ще рядок «^{}» з комітом).
REMOTE_COMMIT="$(git ls-remote --tags origin "refs/tags/$TAG" "refs/tags/$TAG^{}" |
  awk -v t="refs/tags/$TAG" '{ c[$2] = $1 } END { print (c[t "^{}"] != "" ? c[t "^{}"] : c[t]) }')"
[ -n "$REMOTE_COMMIT" ] || die "Тегу $TAG немає на origin: git push origin $TAG"
[ "$REMOTE_COMMIT" = "$HEAD" ] || die "Тег $TAG на origin вказує на інший коміт ($REMOTE_COMMIT)"
[ -n "$(git branch -r --contains HEAD)" ] || die "Коміт $SHORT не запушено в жодну гілку origin"

# Опис релізу: розділ «## X.Y.Z (дата)» з CHANGELOG.md, без порожніх рядків по краях.
[ -f CHANGELOG.md ] || die "Немає CHANGELOG.md"
CHANGES="$(awk -v v="$VERSION" '
  /^## / { if (f) exit; f = ($2 == v); next }
  f { buf[n++] = $0 }
  END {
    s = 0; while (s < n && buf[s] ~ /^[[:space:]]*$/) s++
    e = n - 1; while (e >= s && buf[e] ~ /^[[:space:]]*$/) e--
    for (i = s; i <= e; i++) print buf[i]
  }' CHANGELOG.md)"
[ -n "$CHANGES" ] || die "У CHANGELOG.md немає розділу «## $VERSION (дата)» з описом змін"

# Чи є реліз на GitHub. gh повертає помилку і коли релізу немає, і коли немає мережі чи
# входу — їх розрізняє текст помилки.
EXISTS=0
if out="$(gh release view "$TAG" --json tagName 2>&1)"; then
  EXISTS=1
elif ! printf '%s' "$out" | grep -qi 'not found'; then
  die "gh не зміг перевірити реліз $TAG: $out"
fi
if [ "$ADD" = 1 ] && [ "$EXISTS" = 0 ]; then die "Релізу $TAG ще немає: спершу ./scripts/release.sh без --add"; fi
if [ "$ADD" = 0 ] && [ "$EXISTS" = 1 ]; then die "Реліз $TAG уже є: пакет іншої ОС — ./scripts/release.sh --add"; fi
IN_RELEASE=""
if [ "$EXISTS" = 1 ]; then
  IN_RELEASE="$(gh release view "$TAG" --json assets -q '.assets[].name')"
fi

ASSETS=()
PACKAGE=()
if [ "${#FILES[@]}" -gt 0 ]; then
  for f in "${FILES[@]}"; do
    [ -f "$f" ] || die "Немає файла $f"
    case "$(basename "$f")" in
      "HikView-$VERSION-"*.zip|"HikView-$VERSION-"*.dmg|"HikView-$VERSION-"*.tar.gz) ;;
      *) die "$(basename "$f"): очікується пакет HikView-$VERSION-….zip, .dmg або .tar.gz" ;;
    esac
    ASSETS+=("$(cd "$(dirname "$f")" && pwd)/$(basename "$f")")
  done
else
  case "$(uname -s)-$(uname -m)" in
    Darwin-*)
      PACKAGE=("$ROOT/scripts/package-macos.sh" --universal)
      ASSETS=("$DIST/HikView-$VERSION-universal.dmg")
      BIN="$DIST/HikView.app/Contents/MacOS/hikview"
      ;;
    Linux-x86_64)
      PACKAGE=("$ROOT/scripts/package-linux.sh")
      ASSETS=("$DIST/HikView-$VERSION-linux-x86_64.tar.gz")
      BIN="$DIST/HikView-$VERSION-linux-x86_64/hikview"
      ;;
    *) die "На цій ОС пакет не збирається: готовий пакет — ./scripts/release.sh --add ФАЙЛ" ;;
  esac
fi

# Імена відомі до збірки: файл, що вже є в релізі, не замінюється.
for a in "${ASSETS[@]}"; do
  name="$(basename "$a")"
  if printf '%s\n' "$IN_RELEASE" | grep -qxF "$name"; then
    die "$name уже є в релізі $TAG; щоб замінити, спершу видаліть його на GitHub"
  fi
done

if [ "${#PACKAGE[@]}" -gt 0 ]; then
  echo "== перевірки (scripts/check.sh)"
  "$ROOT/scripts/check.sh"
  "${PACKAGE[@]}"
  # Збірка не змінила файли під Git і не перемкнула коміт.
  require_clean "після збірки"
  [ "$(git rev-parse HEAD)" = "$HEAD" ] || die "Під час збірки змінився коміт"
  # Пакет зібрано з цього коміту: версія і коміт у --version.
  VER_LINE="$("$BIN" --version)"
  case "$VER_LINE" in
    "HikView $VERSION ($SHORT,"*) ;;
    *) die "Пакет показує «${VER_LINE}», очікувалось HikView $VERSION ($SHORT, …)" ;;
  esac
  echo "  $VER_LINE"
else
  echo "Увага: готові файли скрипт не збирав — з якого коміту вони, перевіряє той, хто їх зібрав"
  echo "(hikview --version у пакеті має показати $VERSION і коміт $SHORT)."
fi
for a in "${ASSETS[@]}"; do
  [ -f "$a" ] || die "Немає пакета $a"
done

# Файли релізу: опис і SHA256SUMS (для --add — суми файлів, що лишаються в релізі, плюс нові).
STAGE="$DIST/release/$TAG"
mkdir -p "$STAGE"
SUMS="$STAGE/SHA256SUMS"
NOTES="$STAGE/notes.md"
# Інші файли в цьому каталозі не чіпаються.
rm -f "$SUMS" "$NOTES" "$STAGE/sums.new" "$STAGE/names"
rm -rf "$STAGE/old"
: > "$STAGE/sums.new"
for a in "${ASSETS[@]}"; do
  (cd "$(dirname "$a")" && sha256 "$(basename "$a")") >> "$STAGE/sums.new"
done
if [ "$EXISTS" = 1 ] && printf '%s\n' "$IN_RELEASE" | grep -qx SHA256SUMS; then
  gh release download "$TAG" --pattern SHA256SUMS --dir "$STAGE/old" >/dev/null
  printf '%s\n' "$IN_RELEASE" > "$STAGE/names"
  # Старі рядки — лише для файлів, які ще є в релізі і не завантажуються зараз.
  awk 'FILENAME == ARGV[1] { rel[$0] = 1; next }
       FILENAME == ARGV[2] { new[$2] = 1; print; next }
       ($2 in rel) && !($2 in new) { print }' \
    "$STAGE/names" "$STAGE/sums.new" "$STAGE/old/SHA256SUMS" | sort -k2 > "$SUMS"
else
  sort -k2 "$STAGE/sums.new" > "$SUMS"
fi
rm -rf "$STAGE/sums.new" "$STAGE/names" "$STAGE/old"

{
  echo "$CHANGES"
  echo
  echo "Зібрано з коміту \`$SHORT\` (тег \`$TAG\`). Контрольні суми файлів — у \`SHA256SUMS\`."
} > "$NOTES"

echo
echo "== реліз $TAG ($SHORT)"
if [ "$ADD" = 1 ]; then echo "Довантажити в наявний реліз:"; else echo "Новий реліз «HikView ${VERSION}», файли:"; fi
for a in "${ASSETS[@]}"; do
  echo "  $(basename "$a") ($(du -h "$a" | cut -f1 | tr -d ' '))"
done
echo "  SHA256SUMS:"
sed 's/^/    /' "$SUMS"
if [ "$ADD" = 0 ]; then
  echo "Опис:"
  sed 's/^/  /' "$NOTES"
fi
echo "Файли релізу: $STAGE"

if [ "$DRY" = 1 ]; then
  echo "--dry-run: нічого не опубліковано"
  exit 0
fi
ask "Опублікувати на GitHub?" || { echo "Не опубліковано"; exit 1; }
if [ "$ADD" = 1 ]; then
  # Одним викликом; --clobber замінює лише SHA256SUMS (інші імена перевірено вище).
  gh release upload "$TAG" "${ASSETS[@]}" "$SUMS" --clobber
else
  gh release create "$TAG" --verify-tag --title "HikView $VERSION" --notes-file "$NOTES" \
    "${ASSETS[@]}" "$SUMS"
fi
gh release view "$TAG" --json url -q .url
