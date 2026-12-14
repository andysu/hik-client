# hik-client

Кросплатформний клієнт для відеореєстраторів та IP-камер Hikvision (DVR, NVR, IP-камери) для **Linux, macOS, Windows та Web** без залежності від хмари Hikvision або застарілих браузерних плагінів.

## Цільові пристрої

- Гібридні та аналогові DVR Hikvision (зокрема `DS-7216HUHI-K2`, `DS-7116HQHI`)
- Мережеві NVR та IP-камери Hikvision із підтримкою **RTSP** та **ISAPI**

## Ключові можливості (MVP)

- Керування списком пристроїв (додавання DVR/NVR, перевірка з'єднання, автоотримання каналів через ISAPI, імпорт пристроїв з Hik-Connect за DDNS/зовнішнім IP).
- **Live View:** мультиекранна сітка (1 / 4 / 9 / 16 камер), перемикання Main / Sub stream, повноекранний режим, звук.
- **Архів (Playback):** пошук записів за датою, інтерактивний таймлайн, відтворення та експорт фрагментів у MP4.
- **Керування та події:** базовий PTZ, стрічка подій руху/тривог.

## Технологічний стек

- **Backend та медіа-шлюз:** Go, інтегрований `go2rtc` (RTSP → WebRTC / MSE), ISAPI-клієнт (HTTP/HTTPS Digest/Basic Auth), SQLite.
- **Frontend (Web UI):** Svelte + TypeScript (Vite).
- **Desktop (Linux / macOS / Windows):** Wails або Tauri (на етапі пакування).

## Структура проекту та призначення файлів

- `cmd/server/main.go` — точка входу Go-сервера, ініціалізація SQLite, запуск HTTP API та graceful shutdown.
- `internal/config/config.go` — завантаження конфігурації зі змінних середовища (`HIK_LISTEN_ADDR`, `HIK_DB_PATH`, `HIK_STATIC_DIR`).
- `internal/model/device.go` — доменні моделі `Device`, `DeviceInput`, `Channel` та валідація параметрів.
- `internal/store/sqlite.go` — SQLite-сховище (`modernc.org/sqlite`), міграції таблиць `devices` і `channels`, CRUD-операції.
- `internal/isapi/digest.go` — HTTP Digest Auth (MD5 / SHA-256) та Basic Auth для ISAPI-запитів.
- `internal/isapi/client.go` — ISAPI-клієнт (`deviceInfo`, аналогові/IP канали, пошук архіву, завантаження кліпів, PTZ).
- `internal/isapi/events.go` — потоковий клієнт `/ISAPI/Event/notification/alertStream` для подій руху та тривог.
- `internal/media/rtsp_url.go` — формування Hikvision RTSP URL для Live (`main`/`sub`) і Playback та підстановка облікових даних.
- `internal/media/manager.go` — медіа-менеджер на базі пакетів `go2rtc` (`pkg/rtsp`, `pkg/webrtc`, `pkg/mp4`): спільні RTSP-сесії, WebRTC SDP exchange, WebSocket MSE/fMP4 та HTTP MP4 експорт.
- `internal/media/transcode.go` — автоматичний fallback-транскодинг `H.265 → H.264` через `ffmpeg` (лише коли браузер не підтримує HEVC у MSE).
- `internal/hikconnect/client.go` — клієнт Hik-Connect Cloud API (авторизація, регіональний редирект, список пристроїв, резолв DDNS/IP/портів).
- `internal/api/server.go` — REST/WebSocket/SSE API (`/api/health`, `/api/devices/*`, `/api/cloud/*`, `/api/alerts/stream`, `/api/streams/webrtc`, `/api/streams/mse`, `/api/streams/mp4`) та роздача статики (`MountStatic`, `MountFS`).
- `internal/webui/` — опціональне вбудовування `frontend/dist` (`//go:build embed_ui`) через `frontend/embed.go`.
- `scripts/build-desktop.sh` — крос-компіляція автономних бінарників із вбудованим Web UI для Linux, macOS (Intel / Apple Silicon) та Windows.
- `frontend/` — Web UI на базі Svelte 5 + TypeScript + Vite:
  - `frontend/vite.config.ts` — налаштування Vite та проксі `/api` (включно з WebSocket) на Go-бекенд.
  - `frontend/src/lib/types.ts`, `frontend/src/lib/api.ts` — типізовані моделі та HTTP/WebSocket API-клієнт.
  - `frontend/src/lib/components/DevicesView.svelte` — керування пристроями, підключення акаунтів Hik-Connect, ISAPI-перевірка та таблиця каналів.
  - `frontend/src/lib/components/VideoTile.svelte` — WebRTC / MSE відеоплеєр із перемиканням Main/Sub, звуком і fullscreen.
  - `frontend/src/lib/components/LiveView.svelte` — мультиекранна сітка (1 / 4 / 9 / 16) та панель каналів.
  - `frontend/src/lib/components/PlaybackView.svelte` — пошук архіву, 24-годинний таймлайн, відтворення (MSE / WebRTC) та експорт MP4/ISAPI.
  - `frontend/src/lib/components/AlertsView.svelte` — стрічка подій/тривог у реальному часі через SSE (`/api/alerts/stream`).
  - `frontend/src/App.svelte` — головна навігація між Live View, Архівом, Подіями та Пристроями.
- `go.mod` / `go.sum` — залежності Go-модуля.
- `README.md` — документація проекту, опис стеку, структури та інструкцій.
- `TODO.md` — єдиний план розробки та статус виконання фаз.
- `.gitignore` — правила виключення артефактів збірки, локальних БД, логів і локального довідника `websdk3.2/`.

## Встановлення та запуск

Вимоги: **Go 1.22+** (CGo не потрібен), **Node.js 20+** та **npm** (для Web UI). Опціонально: **ffmpeg** у `PATH` для автоматичного транскодингу H.265 → H.264 у браузерах без підтримки HEVC.

Змінні середовища:
- `HIK_LISTEN_ADDR` — адреса HTTP-сервера (за замовчуванням `:8080`).
- `HIK_DB_PATH` — шлях до файлу SQLite БД (за замовчуванням `hik-client.db`).
- `HIK_STATIC_DIR` — шлях до зібраного фронтенду (за замовчуванням `frontend/dist`, якщо існує).

Збірка Web UI та запуск єдиного сервера:
```bash
cd frontend && npm install && npm run build && cd ..
go run ./cmd/server
```

Режим розробки (бекенд + Vite hot-reload в окремих терміналах):
```bash
go run ./cmd/server
cd frontend && npm run dev
```

Збірка автономних бінарників (Linux, macOS Intel/ARM64, Windows) із вбудованим Web UI у `dist/`:
```bash
./scripts/build-desktop.sh
```

Запуск зібраного бінарника з автоматичним відкриттям браузера:
```bash
./dist/hik-client-linux-amd64 -open
```

## Тестування та верифікація

Запуск усіх unit-тестів Go-бекенду:
```bash
go test -v ./...
```

Перевірка типів і збірки фронтенду:
```bash
cd frontend && npm run check && npm run build
```

Перевірка збірки Go:
```bash
go build ./...
```
