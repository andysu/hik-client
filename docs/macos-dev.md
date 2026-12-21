# Збірка і перевірка на Intel Mac

Код пишеться на Linux, збирається і перевіряється на Intel Mac. Тут описано підготовку Mac, команди перевірки і що надсилати у звіті.

## 1. Підготовка (один раз)

Xcode Command Line Tools (компілятор, `make`, libclang для `bindgen`):
```bash
xcode-select --install
```

Rust через rustup (офіційний інсталятор з https://rustup.rs):
```bash
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
```
Потрібну версію і компоненти (`rustfmt`, `clippy`) rustup поставить сам за файлом `rust-toolchain.toml`.

Репозиторій:
```bash
git clone https://github.com/andysu/hik-client.git
```
```bash
cd hik-client && git switch rust && git config core.hooksPath .githooks
```

FFmpeg 9.1 (мінімальна збірка в `third_party/ffmpeg`, займає кілька хвилин; Homebrew не потрібен):
```bash
./scripts/build-ffmpeg.sh
```

## 2. Відомості про Mac

Ці дані потрібні для `docs/` і рішень щодо апаратного декодування:
```bash
sw_vers; sysctl -n machdep.cpu.brand_string; system_profiler SPDisplaysDataType | grep -E 'Chipset|Metal'
```

Апаратні декодери, які бачить FFmpeg (очікується `videotoolbox`):
```bash
source third_party/ffmpeg/env.sh && ffprobe -hide_banner -hwaccels
```

## 3. Перевірки

У кожному новому терміналі спершу:
```bash
source third_party/ffmpeg/env.sh
```

Форматування, clippy, тести:
```bash
./scripts/check.sh
```

Вікно і GPU (очікується backend `Metal`, синє вікно закривається через 5 с або клавішею Esc):
```bash
cargo run -p hikview-render --example window -- --seconds 5
```

Відкриття і декодування відеофайлу (будь-який запис H.264 або H.265, наприклад експортований з реєстратора):
```bash
cargo run --release -p hikview-stream --example ffmpeg_info -- /шлях/до/файлу.mp4 --frames 300
```

Те саме з реєстратора по RTSP.

> **Не пишіть пароль в URL чи інші аргументи `cargo run`:** cargo друкує рядок `Running ...` з усіма аргументами, і пароль опиниться у виводі. У URL вказуйте лише користувача, а пароль передавайте змінною `HIK_PASS`. Приклад сам підставить його і закодує символи `@`, `:`, `/` тощо.

Введіть пароль (на екрані не відображається, в історію shell не потрапляє) і передайте його програмам цього терміналу:
```bash
read -rs HIK_PASS && export HIK_PASS
```
Субпотік каналу 1:
```bash
cargo run --release -p hikview-stream --example ffmpeg_info -- "rtsp://USER@IP:554/Streaming/Channels/102" --frames 300
```
Основний потік каналу 1 (програмне декодування, 1 і 4 потоки декодера):
```bash
cargo run --release -p hikview-stream --example ffmpeg_info -- "rtsp://USER@IP:554/Streaming/Channels/101" --frames 300
```
```bash
cargo run --release -p hikview-stream --example ffmpeg_info -- "rtsp://USER@IP:554/Streaming/Channels/101" --frames 300 --threads 4
```
`USER` і `IP` замініть на свої. Пароль у виводі прикладу маскується (`***`). Після перевірок приберіть його з терміналу:
```bash
unset HIK_PASS
```

### Утиліта замірів `hikview-probe` (Фаза 1)

Пароль — так само через `HIK_PASS` (див. вище). Субпотік і основний потік каналу 1, по 30 с:
```bash
cargo run --release -p hikview-probe -- --host IP --user USER --channel 1 --stream sub --seconds 30
```
```bash
cargo run --release -p hikview-probe -- --host IP --user USER --channel 1 --stream main --seconds 30
```
Те саме з апаратним декодуванням VideoToolbox (у підсумку — кількість апаратних кадрів і час копіювання кадру в пам'ять):
```bash
cargo run --release -p hikview-probe -- --host IP --user USER --channel 1 --stream main --seconds 30 --hwaccel videotoolbox
```
Кожну секунду утиліта друкує проміжну статистику, наприкінці — підсумок: час підключення і до першого кадру, к/с, GOP, бітрейт, помилки, час декодування.

### Замір ресурсів (Фаза 1.4)

Зібрати probe один раз і запускати бінарник напряму (без рядка `Running` від cargo):
```bash
cargo build --release -p hikview-probe
```
Субпотоки: 1, 4, 8, 16 одночасних потоків з каналів 1–5 по колу, програмне декодування, по 30 с:
```bash
for n in 1 4 8 16; do echo "== sub x$n"; target/release/hikview-probe --host IP --user USER --channels 1-5 --stream sub --streams $n --seconds 30 --interval 0 --ffmpeg-log error 2>&1 | grep -E 'разом|кадрів:|процес|пам|помилка|увага'; done
```
Те саме з VideoToolbox:
```bash
for n in 1 4 8 16; do echo "== sub x$n hw"; target/release/hikview-probe --host IP --user USER --channels 1-5 --stream sub --streams $n --seconds 30 --interval 0 --ffmpeg-log error --hwaccel videotoolbox 2>&1 | grep -E 'разом|кадрів:|процес|пам|апарат|помилка|увага'; done
```
Основний потік каналу 1, програмне і VideoToolbox (дві окремі команди: zsh, стандартна оболонка macOS, не розбиває змінну з опціями на слова):
```bash
target/release/hikview-probe --host IP --user USER --channel 1 --stream main --seconds 30 --interval 0 --ffmpeg-log error 2>&1 | grep -E 'кадрів:|процес|пам|помилка|увага'
```
```bash
target/release/hikview-probe --host IP --user USER --channel 1 --stream main --seconds 30 --interval 0 --ffmpeg-log error --hwaccel videotoolbox 2>&1 | grep -E 'кадрів:|процес|пам|апарат|помилка|увага'
```
Поки йдуть заміри з VideoToolbox, у другому вікні терміналу перевірте, чи не декодує окремий системний процес (його CPU probe не бачить):
```bash
top -l 3 -s 5 -stats pid,command,cpu | grep -iE 'VTDecoder|hikview'
```

### Перевірки Hikvision (Фаза 1.5)

Пароль — через `HIK_PASS`, probe зібрано (`cargo build --release -p hikview-probe`).

**Ліміт підключень.** 40 основних потоків з каналів 1–5 одночасно, 15 с; повний вивід — у файл, у звіт — зведення помилок:
```bash
target/release/hikview-probe --host IP --user USER --channels 1-5 --stream main --streams 40 --seconds 15 --interval 0 --ffmpeg-log error > ~/limit.log 2>&1; grep -E 'разом|помилка|failed|returned' ~/limit.log | sed -E 's/^ *\[[^]]*\] //' | sort | uniq -c
```

**Годинний тест: 16 субпотоків.** Mac не повинен засинати (`caffeinate -i`); проміжна статистика раз на хвилину, у ній RSS — за нею видно, чи росте пам'ять:
```bash
caffeinate -i target/release/hikview-probe --host IP --user USER --channels 1-5 --stream sub --streams 16 --seconds 3600 --interval 60 --ffmpeg-log error 2>&1 | tee ~/soak.log
```
У звіт:
```bash
grep -E '^\[|разом|процес|пам|помилка' ~/soak.log
```

**Обрив мережі.** Запустити субпотік на 2 хвилини, через ~30 с вимкнути на Mac мережу (кабель або Wi-Fi) на 10–15 с і ввімкнути знову:
```bash
target/release/hikview-probe --host IP --user USER --channel 1 --stream sub --seconds 120 --ffmpeg-log error
```
Очікувано: через 5 с без даних — «немає даних довше 5000 мс», код 3 (перепідключення — Фаза 2). У звіт — останні 10 рядків виводу.

**Перезавантаження реєстратора** (необов'язково: на час перезавантаження реєстратор не пише архів). Та сама команда, під час роботи перезавантажити реєстратор із вебінтерфейсу. У звіт — останні 10 рядків.

**H.265+** (необов'язково: потребує зміни налаштувань кодування камери в реєстраторі). Записати поточний стан H.265+ для каналу 1, виміряти субпотік і основний потік по 60 с, увімкнути (або вимкнути) H.265+, повторити заміри і повернути налаштування:
```bash
target/release/hikview-probe --host IP --user USER --channel 1 --stream main --seconds 60 --interval 0 --ffmpeg-log error 2>&1 | grep -E 'відео|кадрів:|відеопакетів|помилок|процес'
```

### Вікно однієї камери `hikview` (Фаза 3)

Збірка: `cargo build --release -p hikview`. Пароль — через `HIK_PASS`. Кожен запуск — 25 с; поки вікно відкрите, клацніть на нього, щоб воно було зверху (закрите вікно macOS оновлює рідше, і кадри відкидаються), порівняйте кольори з вебінтерфейсом реєстратора і перевірте `F`, `F11`, подвійний клік, `Esc`.
```bash
for s in sub main; do for hw in "" "--hwaccel videotoolbox"; do echo "== $s ${hw:-програмне}"; /usr/bin/time -l target/release/hikview --host IP --user USER --channel 1 --stream $s $hw --seconds 25 2>&1 | grep -E 'GPU|відкрито|помилка|декодовано|перерисовка|очікування|real|maximum resident'; done; done
```
Очікувано: GPU з backend `Metal`; «показано» близьке до «декодовано»; режим декодування `апаратне (videotoolbox)` у другому і четвертому запусках. CPU процесу: `user` і `sys` з виводу `time` поділити на 25 с; поки йде запуск з VideoToolbox, перевірте `VTDecoderXPCService` у `top`, як у Фазі 1.4.

**Перепідключення (Фаза 2.3).** Вікно на 90 с; приблизно на 20-й секунді вимкнути мережу (кабель або Wi-Fi) на 15 с і ввімкнути знову:
```bash
target/release/hikview --host IP --user USER --channel 1 --stream sub --seconds 90 2>&1 | grep --line-buffered -E 'відкрито|помилка|декодовано'
```
Очікувано: «помилка джерела: немає даних довше 5000 мс; спроба 1, наступна через …», потім знову «відкрито: …», і відео у вікні відновлюється саме; у підсумку «повторних спроб підключення» не менше 1. У звіт — вивід і чи відновилося відео.

### Сітка камер `hikview` (Фаза 4)

Сітка на всі камери реєстратора, 60 с; канали, яких на реєстраторі немає, покажуть «помилка: канал або потік не знайдено» без повторних спроб:
```bash
/usr/bin/time -l target/release/hikview --host IP --user USER --channels 1-16 --stream sub --seconds 60 2>&1 | grep -E 'GPU|помилка|декодовано|перерисовка|real|maximum resident'
```
Поки вікно відкрите, перевірте:
- підписи «Канал N» читаються, рамка вибраної плитки видно;
- вибір плитки — клік, стрілки, цифри; розгортання — подвійний клік або `Enter`, назад — `Esc`; `F`/`F11` і `Control-Command-F` — повний екран (`Command-F` повний екран вмикати не повинен);
- **згортання:** згорнути вікно в Dock на 10 с і розгорнути. Через 5 с після згортання потоки зупиняються, після розгортання плитки показують «Очікування запуску» і запускаються по черзі.

У звіт — вивід і що працює, а що ні.

### Основний потік у розгорнутій плитці (Фаза 5)

Канал 1 одразу розгорнутий, основний потік через VideoToolbox, 30 с; під час запуску перемикайте камери стрілками і цифрами, `Esc` — до сітки, `Enter` — знову розгорнути, `I` — технічна інформація:
```bash
/usr/bin/time -l target/release/hikview --host IP --user USER --channels 1-5 --stream sub --maximized 1 --seconds 30 2>&1 | grep -E 'GPU|основний|Основний|помилка|декодовано кадрів|real|maximum resident'
```
Те саме з програмним декодуванням основного потоку — додайте `--main-hwaccel none`. Очікується: «основний потік — перший кадр через X с» на кожне розгортання, у рядках «(основний потік)» — «декодування апаратне (videotoolbox)». Перевірте на око: під час переходу немає чорного екрана, після переходу зображення чіткіше; `I` показує «основний потік: 2560x1440 hevc». У звіт — вивід і час переходу на око.

### ISAPI: пристрій і канали (Фаза 6.1)

Збірка тягне `reqwest` з `rustls` і криптобібліотекою `aws-lc-rs` (збирається з C-коду, потрібні Xcode Command Line Tools):
```bash
cargo build --release -p hikview && cargo build --release -p hikview-isapi --example isapi_info
```
```bash
target/release/examples/isapi_info --host IP --user USER
```
Очікується: «автентифікація: Digest MD5», модель і прошивка, таблиця каналів з назвами. Потім сітка без `--channels` — плитки мають показати всі камери з назвами з реєстратора, у виводі рядки «ISAPI: …»:
```bash
target/release/hikview --host IP --user USER --stream sub --seconds 20 2>&1 | grep -E 'ISAPI|помилка|увага|декодовано кадрів'
```
У звіт — вивід обох команд і помилки збірки, якщо будуть.

### ISAPI: пошук і завантаження записів (Фаза 6.2)

```bash
target/release/examples/isapi_info --host IP --user USER --search 1 --date $(date +%F) | grep -E '^пошук|увага|playbackURI' ; date +%T
target/release/examples/isapi_info --host IP --user USER --search 1 --date $(date +%F) --download 1 --out /tmp/hik-test.bin --max-mb 5
```
Очікується: «пошук: канал 1 … відрізків N, сторінок M», без «увага»; завантаження «зупинено за лімітом --max-mb». Файл після перевірки видаліть (`rm /tmp/hik-test.bin`): у ньому запис з камери.

### Архів: воркер відтворення (Фаза 7.1)

```bash
cargo build --release -p hikview-stream --example archive_play
target/release/examples/archive_play --host IP --user USER --channel 1 --from "$(date -v-3H +%Y-%m-%dT%H:%M:%S)" --seconds 34 | grep -E 'команда|подія|позиція'
target/release/examples/archive_play --host IP --user USER --channel 1 --from "$(date -v+1H +%Y-%m-%dT%H:%M:%S)" --seconds 10 --plain | grep -E 'подія'
```
Очікується в першій команді: позиція росте на 1 с за секунду; на 6–11 с пауза (позиція стоїть, «пауза»); на 16 с перемотка на +10 хв — «перший кадр через N мс»; з 22 до 28 с x0.5 (позиція росте на 0,5 с за секунду); після 28 с знову 1 с за секунду без стрибка. У другій (старт у майбутньому): `Failed(NoRecord)` за 1–2 с.

### Архів у вікні `hikview` (Фаза 7.2)

```bash
cargo build --release -p hikview
target/release/hikview --host IP --user USER --stream sub --archive 1 --seconds 300 2>&1 | grep -E 'архів|помилка|увага'
```
Перевірити: панель унизу з датою і смугою відрізків; клік по смузі і `←`/`→` перемотують («перший кадр через N мс»); пробіл — пауза; `[`/`]` — швидкість; `PageUp`/`Home` — доба; `Z` — масштаб; `Esc` — живе відео, `A` у розгорнутій плитці — знову архів; згорнути вікно на 5+ с і розгорнути — відтворення продовжується з тієї ж позиції.

### Екран пристроїв (Фаза 8.3)

```bash
cargo build --release -p hikview
target/release/hikview 2>&1 | grep -E 'ISAPI|відкрито|пароль|не відповідає|помилка'
```
Без аргументів відкривається список пристроїв (`~/Library/Application Support/HikView/devices.toml`). Для перевірки окремим файлом: `--devices-file ~/hik-test/devices.toml` (окремий каталог у домашньому, не спільний `/tmp`). Перевірити: «Додати пристрій» → «Перевірити підключення» → «Зберегти»; «Відкрити» — сітка пристрою, «Пристрої» на панелі — назад; «Змінити» з порожнім паролем зберігає старий пароль; «Видалити» питає підтвердження. Перший запис чи читання пароля macOS може супроводити запитом Keychain — дозволити («Завжди дозволяти»). Після перезбирання пакета або бінарника Keychain може спитати знову (ad-hoc підпис; щоб не питав — підпис сталим сертифікатом, див. «Пакет HikView.app»); запишіть у звіті, чи спитав.

### Пакет HikView.app (тестовий)

```bash
./scripts/package-macos.sh
open dist/HikView.app
```
Скрипт потребує локальної збірки FFmpeg (`./scripts/build-ffmpeg.sh`). Результат: `dist/HikView.app`, `dist/HikView-<версія>-<арх>.zip` і образ диска `dist/HikView-<версія>-<арх>.dmg` (пакет і посилання на «Програми» — перетягнути для встановлення), обидва з файлами `.sha256`. Бібліотеки FFmpeg збираються з `-mmacosx-version-min=11.0`, Rust — з `MACOSX_DEPLOYMENT_TARGET=11.0`: пакет працює з macOS 11 (стара збірка FFmpeg без цієї позначки перезбирається `build.sh` один раз).

Universal (Intel і Apple Silicon в одному пакеті, Фаза 13.B): `./scripts/build.sh --universal` або `./scripts/package-macos.sh --universal`. FFmpeg для іншого процесора збирається в `third_party/ffmpeg-<арх>` (один раз, кілька хвилин; `FFMPEG_ARCH=arm64 ./scripts/build-ffmpeg.sh`), стандартна бібліотека Rust для нього ставиться через `rustup target add` (скрипт спитає). Кожен процесор збирається й пакується окремо, потім `lipo` склеює `hikview` і кожну бібліотеку; назва архіву — `HikView-<версія>-universal`. Перевірити: `lipo -archs dist/HikView.app/Contents/MacOS/hikview` → `x86_64 arm64`; те саме для `Contents/Frameworks/libavcodec.*.dylib`. Частину arm64 на Intel Mac запустити не можна — перевірити її можна лише на Mac з Apple Silicon. Пакет запускає `hikview` без аргументів: відкривається екран пристроїв (або пристрій, відкритий під час минулого виходу). Список — у `~/Library/Application Support/HikView/devices.toml`, паролі — у Keychain. Журнал — у `~/Library/Logs/HikView/hikview.log` (дописується; понад 5 МБ — ротація, до 5 файлів; Фаза 12.1). Файл `launcher.conf` від попереднього запускача більше не потрібен, його можна видалити. Для одного процесора пакет бере `target/release/hikview` (той самий, що зібрав `build.sh`); для universal кожен процесор збирається в `target/<ціль>/release`.

Без нотаризації (рішення 2026-12-21: без платного облікового запису Apple Developer). На тому самому Mac пакет відкривається звичайно. Перший запуск на іншому Mac:

1. Відкрити `.dmg` і перетягнути HikView у «Програми» (або розпакувати `.zip`).
2. Подвійний клік — macOS скаже, що не може перевірити розробника, і не відкриє. Це очікувано: пакет підписано власним сертифікатом, а не сертифікатом Apple.
3. «Системні параметри» → «Приватність і безпека» → внизу «HikView заблоковано…» → «Усе одно відкрити», підтвердити паролем. На macOS 14 і старіших замість цього можна клацнути пакет у Finder з Control → «Відкрити» → «Відкрити».
4. Або в Терміналі зняти позначку «завантажено з мережі»: `xattr -dr com.apple.quarantine /Applications/HikView.app`.

Далі пакет відкривається звичайно. Паролі на новому Mac зберігає сам застосунок, тож Keychain зазвичай не питає; якщо питає (наприклад, записи перенесено з іншого Mac) — пароль входу і «Always Allow».

#### Підпис сталим сертифікатом (щоб Keychain не питав пароль після кожної збірки)

Ad-hoc підпис змінюється з кожною збіркою, тому Keychain вважає нову збірку іншою програмою й питає пароль входу в macOS, щоб дати доступ до збережених паролів; «Always Allow» діє лише до наступного перезбирання. Тому пакет підписується сталим сертифікатом «HikView Dev», і все робить одна команда:
```bash
./scripts/build.sh --package
```
Якщо сертифіката ще немає, скрипт питає «Створити сертифікат «HikView Dev»? [y/N]» і після «y» створює власний самопідписаний сертифікат для підпису коду (на 10 років, лише для цього Mac) та імпортує його в Keychain входу; доступ до ключа без запиту має лише `codesign`. Це робиться один раз. Без термінала або після «ні» — підпис ad-hoc, як раніше. Наприкінці підпису скрипт показує `Authority=HikView Dev` (для ad-hoc — `Signature=adhoc`).

Інший сертифікат — `HIKVIEW_SIGN_IDENTITY="Назва"` (або відбиток SHA-1 з `security find-identity -p codesigning`), підпис ad-hoc без сертифіката — `HIKVIEW_SIGN_IDENTITY=-`. Позначка `CSSMERR_TP_NOT_TRUSTED` у `security find-identity` для власного сертифіката нормальна: для підпису він придатний.

Перший раз macOS може ще спитати дозвіл — це очікувано:
- під час підпису: `codesign` хоче скористатися ключем — пароль входу і «Always Allow»;
- під час першого запуску підписаного пакета: доступ до кожного збереженого запису (пароль реєстратора, код перевірки, сесія Hik-Connect) — пароль входу і «Always Allow».

Після цього перезбирання не має викликати запитів Keychain. Запуск `target/release/hikview` напряму (не з пакета) — окрема програма з ad-hoc підписом, для неї Keychain питає окремо. Видалити сертифікат: Keychain Access → login → My Certificates → «HikView Dev».

Перевірити: пакет збирається без помилок, у кінці виводу є список бібліотек `libav*`; `otool -L dist/HikView.app/Contents/MacOS/hikview` не містить шляхів `third_party`; у `Contents/MacOS` лише `hikview`; подвійний клік відкриває екран пристроїв без діалогів; додати пристрій, відкрити, закрити і знову відкрити пакет — пристрій відкривається сам, Keychain не питає пароль повторно (або питає — записати у звіті); після підпису сертифікатом «HikView Dev»: перезібрати пакет і відкрити знову — Keychain не питає; журнал з'являється в `~/Library/Logs/HikView/hikview.log`.

## 4. Що надіслати у звіті

- Вивід команди з розділу 2.
- Останні рядки `./scripts/build-ffmpeg.sh` і вивід `ffprobe -hwaccels`.
- Результат `./scripts/check.sh` (пройшов чи текст помилки).
- Повний вивід обох прикладів.

Перед надсиланням переконайтеся, що у виводі немає пароля (зокрема в рядках `Running ...` від cargo), а IP-адреси, якщо потрібно, замініть.

## 5. Можливі проблеми

| Симптом | Що зробити |
|---|---|
| `Unable to find libclang` під час збірки `ffmpeg-sys-next` | `export LIBCLANG_PATH="$(xcode-select -p)/usr/lib"` (для Command Line Tools це `/Library/Developer/CommandLineTools/usr/lib`) |
| `Could not find ffmpeg with pkg-config` або помилки лінкування FFmpeg | Не виконано `source third_party/ffmpeg/env.sh` у цьому терміналі |
| `Library not loaded: .../libavcodec...dylib` під час запуску | Теку `third_party/ffmpeg` переміщено або перезібрано в інше місце: перезапустіть `./scripts/build-ffmpeg.sh` |
| `Контрольна сума ... не збігається` | Архів завантажився пошкодженим: скрипт його видалив, запустіть ще раз |
| `Connection refused` / `timed out` для RTSP | Перевірте IP, порт 554 і доступ з Mac до реєстратора |
| `Invalid data found when processing input` / «реєстратор розірвав з'єднання під час підключення» | Реєстратор розриває з'єднання, коли пароль невірний або не заданий: у рядку `джерело:` має бути `admin:***@`. Задайте `read -rs HIK_PASS && export HIK_PASS` у цьому терміналі. Після кількох невдалих спроб реєстратор може на якийсь час заблокувати адресу |
| `401 Unauthorized` для RTSP | Логін або пароль; користувачу реєстратора потрібен дозвіл на live-перегляд. Перевірте, що виконано `export HIK_PASS` у цьому терміналі |
