# HikView

[Українська](README.md) · English

A cross-platform (Windows / Linux / macOS) native client for viewing video from Hikvision recorders, written in Rust. Priorities: low resource use, speed, low latency.

The project aims to make recorders, cameras and the Hik-Connect cloud easier to reach from Windows, Linux and macOS. It is non-commercial and released under the MIT license ([`LICENSE`](LICENSE)).

> **Unofficial client.** The project has no relation to Hangzhou Hikvision Digital Technology Co., Ltd.: it is not developed, supported or endorsed by it. Hikvision and Hik-Connect are trademarks of their owners; the names are used only to identify compatible equipment.

> Status: working version; first release 2.5.1, current 2.5.3 (macOS, Windows). This page covers installation and use. Architecture, protocols and the build are described in the Ukrainian [README](README.md).

> **The interface is in Ukrainian only.** Below, menu items and buttons are given as they appear in the program, with a translation in parentheses.

---

## Installation and first run

Packages are on the [releases](https://github.com/andysu/hik-client/releases/latest) page:

| OS | File | Requirements |
|---|---|---|
| macOS (Intel and Apple Silicon) | `HikView-<version>-universal.dmg` (releases before 2.5.3 also have a `.zip`) | macOS 11 or later |
| Windows x64 | `HikView-<version>-windows-x64.zip` | Windows 10 or later |
| Linux x86_64 | `HikView-<version>-linux-x86_64.tar.gz` | not in the releases yet, see [Known limitations](#known-limitations) |

SHA-256 sums of all files are in `SHA256SUMS` in the same release. To check, in the folder with the downloaded files:
```bash
shasum -a 256 -c --ignore-missing SHA256SUMS      # macOS
sha256sum -c --ignore-missing SHA256SUMS          # Linux
```
On Windows, `Get-FileHash HikView-<version>-windows-x64.zip` in PowerShell shows the sum; compare it with the line in `SHA256SUMS`.

### Supported operating systems

| OS | Minimum version | Where HikView has been run and checked |
|---|---|---|
| macOS | 11 Big Sur, Intel and Apple Silicon | macOS 15.7 on Intel (Core i5-7500, Radeon Pro 570); not yet on macOS 11–14, 26 or Apple Silicon |
| Windows | 10 x64 (64-bit) | Windows x64 on two machines (one in Parallels Desktop on a Mac); the Windows version numbers are not recorded yet |
| Linux | x86_64; glibc no older than on the machine that built the package | Fedora 45 (NVIDIA, Vulkan, VA-API) |

On an older OS the program does not start, and the message comes from the system, not from HikView: macOS 10.15 and older say the program needs a newer macOS; Windows 7, 8 and 8.1 show a system error about a missing function or DLL (Rust and the libraries the program is built on have supported only Windows 10 and later since 2024; supporting older versions would be a large separate piece of work); Linux with an old glibc reports `GLIBC_2.xx not found`. On a version above the minimum that has not been checked (for example macOS 11–14) the program works as usual, and the log has a warning about it at startup. The exact OS version is in the `ОС:` line at the start of each run in the log (at the default log level) and in «Меню → Діагностика» (Menu → Diagnostics).

### macOS

Open the `.dmg` and drag HikView to Applications. The program is signed with the project's own certificate, not an Apple developer certificate, and is not notarized, so macOS blocks the first launch saying it cannot verify the program. To allow it (per Apple's documentation; not checked on the build Mac, since it builds the program itself):
- macOS 15 and later: after the first attempt to open it, go to System Settings → Privacy & Security, click "Open Anyway" at the bottom, then confirm with your password;
- macOS 14 and earlier: in Finder, Control-click HikView → Open → Open;
- or in Terminal: `xattr -dr com.apple.quarantine /Applications/HikView.app`.

After that the program opens normally. Passwords are stored in the Keychain; on first access macOS may ask for permission — choose "Always Allow".

### Windows

Unzip the archive somewhere you can write to, for example `%LOCALAPPDATA%` (the zip already contains a `HikView` folder), and run `HikView\hikview.exe`. The program works from `C:\Program Files`, but cannot update itself there, because an update replaces files in its folder. The package is not signed with a publisher certificate, so SmartScreen may show "Windows protected your PC" on first launch: More info → Run anyway. There is no warning if you tick "Unblock" in the zip's properties before unzipping. These steps follow Microsoft's documentation and have not been checked on a user's machine.

Download, checksum check and unpacking from PowerShell:
```powershell
[Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
$ProgressPreference = 'SilentlyContinue'
$rel  = Invoke-RestMethod https://api.github.com/repos/andysu/hik-client/releases/latest
$zip  = $rel.assets | Where-Object name -like '*windows-x64.zip' | Select-Object -First 1
$sums = $rel.assets | Where-Object name -eq 'SHA256SUMS'
$dir  = Join-Path $env:TEMP 'hikview-download'
New-Item -ItemType Directory -Force $dir | Out-Null
$file = Join-Path $dir $zip.name
Invoke-WebRequest -UseBasicParsing $zip.browser_download_url -OutFile $file
$want = ((Invoke-WebRequest -UseBasicParsing $sums.browser_download_url).Content -split "`n" | Where-Object { $_ -match [regex]::Escape($zip.name) }) -replace '\s.*$',''
$got  = (Get-FileHash -Algorithm SHA256 $file).Hash.ToLower()
if ($got -ne $want) { Write-Host "Checksum mismatch: $got / $want"; return }
Unblock-File $file
Expand-Archive -Force $file $env:LOCALAPPDATA
& "$env:LOCALAPPDATA\HikView\hikview.exe" --version
```

Passwords are stored in Windows Credential Manager. If you get a white or black screen instead of video (seen with old AMD drivers), the menu has a «Графіка» (Graphics) item: try OpenGL and restart.

### Linux

```bash
tar xf HikView-<version>-linux-x86_64.tar.gz && HikView-<version>-linux-x86_64/install.sh
```
Installs for the current user, without root: the program goes to `~/.local/lib/hikview`, the command to `~/.local/bin/hikview`, and a shortcut to the applications menu. If the system libva or zlib is missing, `install.sh` stops and shows the install command for Fedora and Debian/Ubuntu. To remove: `install.sh --uninstall` from the unpacked package (the device list and passwords stay); `install.sh` is not copied into the program folder, so keep the package. Passwords are stored through the Secret Service (GNOME Keyring, KWallet); without it a password lasts only until the program closes.

### First run

The program opens on the «Пристрої» (Devices) screen. Buttons are icons; each one's name is in the tooltip.
- **A recorder on the local network or at an external address:** «Додати пристрій: адреса, логін і пароль» (Add device: address, login and password) — name, address (IP or host name, without `http://`), login, password; RTSP port (default 554) and HTTP port (80, or 443 with HTTPS) if they were changed on the recorder. «Перевірити підключення» (Test connection) shows the model, firmware and number of channels; then «Зберегти» (Save).
- **Devices from a Hik-Connect account:** «Додати пристрої з Hik-Connect» (Add devices from Hik-Connect) — sign in with the account login and password, tick the devices, «Додати вибрані пристрої» (Add selected devices). Devices with video encryption need the verification code (on the device label or in its settings). A device without a reachable address is shown through the Hik-Connect relay.
- **Viewing:** double-click a device name or «Відкрити» (Open) — a grid of its cameras on sub streams. Double-click a tile or `Enter` — that camera fills the window on the main stream; `A` — archive; `F` — full screen; right-click — the tile's action menu with keyboard shortcuts.

The device list is in `devices.toml` (macOS: `~/Library/Application Support/HikView/`, Windows: `%APPDATA%\HikView\`, Linux: `~/.config/hikview/`); it contains no passwords. Logs: `~/Library/Logs/HikView` (macOS), `%LOCALAPPDATA%\HikView\logs` (Windows), `~/.local/state/hikview` (Linux). For a bug report use «Меню → Діагностика» (Menu → Diagnostics): it copies the version, OS, GPU, FFmpeg components and file paths to the clipboard, without passwords, addresses or device names; attach the log as well.

### Updates

«Меню → Перевірити оновлення» (Menu → Check for updates), and once a day at startup unless «Перевіряти автоматично» (Check automatically) is unticked. If a newer version exists, the «Оновлення» (Update) window opens with the change notes and a «Завантажити й встановити» (Download and install) button («Завантажити», Download, on macOS): the program downloads the package and checks its sum against `SHA256SUMS`; on Windows and Linux it installs it and offers a restart; on macOS it opens the disk image, and HikView has to be dragged to Applications, replacing the old one. To update by hand, download the new package and install it as above; the device list and passwords are kept.

## Recorder settings

The item names below are from the Hikvision recorder web interface; they differ slightly between firmware versions.

- **Sub stream — H.264.** The grid shows sub streams, so they decide the load: in the video settings for the Sub Stream choose H.264, a moderate resolution (for example 640×360 or 704×576) and frame rate. The main stream is used only when a camera is expanded.
- **Turn off H.265+ and H.264+** for streams watched in HikView: these are Hikvision's proprietary extensions, and FFmpeg decoding of them has not been checked yet. Plain H.265 is supported.
- **Session limit.** A recorder serves a limited number of simultaneous streams (DS-7108NI-Q1: 16 main streams, checked). Each grid tile takes one session, an expanded camera another one, and other clients (the Hik-Connect app, iVMS) their own. When no sessions are free, the recorder refuses (RTSP 500 on `SETUP`). If this happens while expanding a camera, HikView releases that camera's sub stream and tries the main stream again; if refused again, it stays on the sub stream with the message «Основний потік недоступний: реєстратор відмовив: немає вільних сесій» (Main stream unavailable: the recorder refused: no free sessions). A refused grid tile retries after a pause.
- **Events.** For motion and other alarms to appear in «Події» (Events; bell icon, key `E`; only for a recorder connected directly, not through the Hik-Connect relay), the event's linkage on the recorder (for example Motion Detection → Linkage Method) must have "Notify Surveillance Center" enabled. Without it the recorder only records the event and does not send it to clients.
- **Ports.** RTSP 554, HTTP 80 (HTTPS 443). For access over the internet both must be reachable from outside (port forwarding or VPN); otherwise add the device from Hik-Connect and use the relay.
- **Password.** After several wrong passwords the recorder blocks logins for a while. HikView does not retry a wrong password; it asks for a new one.

## Known limitations

- Packages are not signed with Apple or Microsoft developer certificates; the first launch has to be allowed by hand (see above).
- There is no Linux package in the releases yet; it can be built from source (`./scripts/build.sh` or `./scripts/package-linux.sh`, section 10 of the Ukrainian README).
- The universal package has not been run on Apple Silicon yet; on Windows, D3D11VA hardware decoding has not been checked.
- Behaviour with H.265+ and H.264+ and during a recorder reboot has not been checked.
- No PTZ or audio yet.
- In-app updates are covered by tests but have not been tried live yet; with release 2.5.3 this can be done from an installed 2.5.1.
- Archive through the Hik-Connect relay plays at x1 only, one recording at a time with a move to the next. The Hik-Connect protocol is unofficial and may change.
- On Wayland the panel takes the window icon from the shortcut (`install.sh` installs it), and the program cannot see when the window is minimized, so streams do not stop when it is.

## Building from source

`./scripts/build.sh` on macOS and Linux, `powershell -ExecutionPolicy Bypass -File scripts\build.ps1` on Windows. The scripts check for Git, Rust and the other needed tools and offer to install what is missing. Details, options and packaging are in section 10 of the Ukrainian [README](README.md#10-збірка).
