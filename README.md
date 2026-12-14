# hik-client

Кросплатформний клієнт для відеореєстраторів та IP-камер Hikvision (DVR, NVR, IP-камери) для **Linux, macOS, Windows та Web** без залежності від хмари Hikvision або застарілих браузерних плагінів.

## Цільові пристрої

- Гібридні та аналогові DVR Hikvision (зокрема `DS-7216HUHI-K2`, `DS-7116HQHI`)
- Мережеві NVR та IP-камери Hikvision із підтримкою **RTSP** та **ISAPI**

## Ключові можливості (MVP)

- Керування списком пристроїв (додавання DVR/NVR, перевірка з'єднання, автоотримання каналів через ISAPI).
- **Live View:** мультиекранна сітка (1 / 4 / 9 / 16 камер), перемикання Main / Sub stream, повноекранний режим, звук.
- **Архів (Playback):** пошук записів за датою, інтерактивний таймлайн, відтворення та експорт фрагментів у MP4.
- **Керування та події:** базовий PTZ, стрічка подій руху/тривог.

## Технологічний стек

- **Backend та медіа-шлюз:** Go, інтегрований `go2rtc` (RTSP → WebRTC / MSE), ISAPI-клієнт (HTTP/HTTPS Digest/Basic Auth), SQLite.
- **Frontend (Web UI):** Svelte + TypeScript (Vite).
- **Desktop (Linux / macOS / Windows):** Wails або Tauri (на етапі пакування).

## Структура проекту та призначення файлів

- `cmd/server/main.go` — точка входу Go-сервера, ініціалізація SQLite, запуск HTTP API та graceful shutdown.
- `internal/config/config.go` — завантаження конфігурації зі змінних середовища (`HIK_LISTEN_ADDR`, `HIK_DB_PATH`).
- `internal/model/device.go` — доменні моделі `Device`, `DeviceInput`, `Channel` та валідація параметрів.
- `internal/store/sqlite.go` — SQLite-сховище (`modernc.org/sqlite`), міграції таблиць `devices` і `channels`, CRUD-операції.
- `internal/isapi/digest.go` — HTTP Digest Auth (MD5 / SHA-256) та Basic Auth для ISAPI-запитів.
- `internal/isapi/client.go` — ISAPI-клієнт (`deviceInfo`, аналогові/IP канали, пошук архіву, завантаження кліпів, PTZ).
- `internal/media/rtsp_url.go` — формування Hikvision RTSP URL для Live (`main`/`sub`) і Playback та підстановка облікових даних.
- `internal/media/manager.go` — медіа-менеджер на базі пакетів `go2rtc` (`pkg/rtsp`, `pkg/webrtc`, `pkg/mp4`): спільні RTSP-сесії, WebRTC SDP exchange, WebSocket MSE/fMP4 та HTTP MP4 експорт.
- `internal/api/server.go` — REST/WebSocket API (`/api/health`, `/api/devices/*`, `/api/streams/webrtc`, `/api/streams/mse`, `/api/streams/mp4`).
- `go.mod` / `go.sum` — залежності Go-модуля.
- `README.md` — документація проекту, опис стеку, структури та інструкцій.
- `TODO.md` — єдиний план розробки та статус виконання фаз.
- `.gitignore` — правила виключення артефактів збірки, локальних БД, логів і локального довідника `websdk3.2/`.

## Встановлення та запуск

Вимоги: **Go 1.22+** (CGo не потрібен).

Змінні середовища:
- `HIK_LISTEN_ADDR` — адреса HTTP-сервера (за замовчуванням `:8080`).
- `HIK_DB_PATH` — шлях до файлу SQLite БД (за замовчуванням `hik-client.db`).

Локальний запуск бекенду:
```bash
go run ./cmd/server
```

## Тестування та верифікація

Запуск усіх unit-тестів Go-бекенду:
```bash
go test -v ./...
```

Перевірка збірки:
```bash
go build ./...
```
