# Локальна збірка HikView на Windows x64 однією командою (Фаза 13.1.2).
#
# Перевіряє, що встановлено (winget, Git, Rust через rustup, Visual Studio Build Tools з
# компілятором C++, LLVM для bindgen), для відсутнього показує команду winget і після
# підтвердження запускає її; завантажує готову збірку FFmpeg 9.1 LGPL shared
# (FFmpeg-Builds на GitHub, реліз «latest») і звіряє її контрольну суму з файлом того ж
# релізу; збирає hikview і hikview-probe і кладе їх разом з DLL FFmpeg у dist\HikView.
#
# Використання (PowerShell 5.1 або 7, з кореня репозиторію або будь-звідки):
#   powershell -ExecutionPolicy Bypass -File scripts\build.ps1
#   powershell -ExecutionPolicy Bypass -File scripts\build.ps1 -Pull     # спершу git pull --ff-only
#   powershell -ExecutionPolicy Bypass -File scripts\build.ps1 -Check    # лише перевірка
#
# Нічого не встановлює без запиту «Встановити? [y/N]». Файл збережено в UTF-8 з BOM:
# без BOM PowerShell 5.1 читає кирилицю неправильно.

param(
    [switch]$Pull,
    [switch]$Check,
    [switch]$Help
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8

if ($Help) {
    Get-Content $PSCommandPath -Encoding UTF8 | Select-Object -Skip 1 -First 14 | ForEach-Object { $_ -replace '^# ?', '' }
    exit 0
}

$Root = Split-Path -Parent $PSScriptRoot
$Third = Join-Path $Root 'third_party'
$FfDir = Join-Path $Third 'ffmpeg'
$FfVersion = '9.1'
$FfAsset = "ffmpeg-n$FfVersion-latest-win64-lgpl-shared-$FfVersion.zip"
$FfRelease = 'https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases/download/latest'
$MinRust = [version]'1.95'

function Have($cmd) { [bool](Get-Command $cmd -ErrorAction SilentlyContinue) }

# Вивід зовнішньої програми без її stderr. У Windows PowerShell 5.1 рядок stderr
# зовнішньої програми при ErrorActionPreference = 'Stop' зупиняє скрипт навіть з 2>$null.
function Quiet([scriptblock]$Block) {
    $old = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try { & $Block 2>$null } finally { $ErrorActionPreference = $old }
}

function Ask($question) {
    $a = Read-Host "$question [y/N]"
    return $a -match '^(y|yes|т|так)$'
}

# Оновити PATH процесу з реєстру: щойно встановлене winget видно без нового вікна.
function Refresh-Path {
    $m = [Environment]::GetEnvironmentVariable('Path', 'Machine')
    $u = [Environment]::GetEnvironmentVariable('Path', 'User')
    $env:Path = "$m;$u;$env:USERPROFILE\.cargo\bin"
}

function Find-VsTools {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (-not (Test-Path $vswhere)) { return $null }
    $path = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    if ($path) { return $path } else { return $null }
}

# Visual Studio чи Build Tools, установлені будь-як (з компонентом C++ чи без): шлях і
# ідентифікатор продукту.
function Find-VsInstall {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (-not (Test-Path $vswhere)) { return $null }
    $path = & $vswhere -latest -products * -property installationPath
    $product = & $vswhere -latest -products * -property productId
    if ($path) { return @{ Path = "$path"; Product = "$product" } } else { return $null }
}

function Find-LibClang {
    $dirs = @()
    if ($env:LIBCLANG_PATH) { $dirs += $env:LIBCLANG_PATH }
    $dirs += (Join-Path $env:ProgramFiles 'LLVM\bin')
    foreach ($d in $dirs) {
        if (Test-Path (Join-Path $d 'libclang.dll')) { return $d }
    }
    return $null
}

# Компоненти: назва, опис, перевірка, ідентифікатор winget, додаткові аргументи winget.
$Components = @(
    @{ Name = 'git'; What = 'Git'; Test = { Have git }; Id = 'Git.Git'; Extra = @() },
    @{ Name = 'rust'; What = 'Rust (rustup, cargo)'; Test = { Have cargo }; Id = 'Rustlang.Rustup'; Extra = @() },
    @{ Name = 'msvc'; What = 'Visual Studio Build Tools (компілятор C++ MSVC, Windows SDK)'; Test = { [bool](Find-VsTools) };
       Id = 'Microsoft.VisualStudio.2022.BuildTools';
       Extra = @('--override', '--quiet --wait --add Microsoft.VisualStudio.Workload.VCTools --includeRecommended') },
    @{ Name = 'llvm'; What = 'LLVM (libclang для bindgen)'; Test = { [bool](Find-LibClang) }; Id = 'LLVM.LLVM'; Extra = @() }
)

function Survey {
    Write-Host '== Компоненти (Windows)'
    $missing = @()
    foreach ($c in $Components) {
        if (& $c.Test) {
            Write-Host ('  {0,-6} {1} — є' -f $c.Name, $c.What)
        } else {
            Write-Host ('  {0,-6} {1} — БРАКУЄ' -f $c.Name, $c.What)
            $missing += $c
        }
    }
    $wg = Have winget
    Write-Host ('  {0,-6} {1} — {2}' -f 'winget', 'менеджер пакетів Windows', $(if ($wg) { 'є' } else { 'немає' }))
    return ,$missing
}

Refresh-Path
$missing = Survey
if ($Check) {
    if ($missing.Count -gt 0) { exit 1 } else { exit 0 }
}

if ($missing.Count -gt 0) {
    if (-not (Have winget)) {
        Write-Host 'winget не знайдено (App Installer з Microsoft Store): встановіть відсутнє вручну.'
        exit 1
    }
    foreach ($c in $missing) {
        $vs = if ($c.Name -eq 'msvc') { Find-VsInstall } else { $null }
        if ($vs) {
            # Visual Studio чи Build Tools уже є, але без компонента C++: winget install такий
            # пакет не змінює («оновлень не знайдено»), компонент додає Visual Studio Installer.
            $workload = if ($vs.Product -eq 'Microsoft.VisualStudio.Product.BuildTools') {
                'Microsoft.VisualStudio.Workload.VCTools'
            } else {
                'Microsoft.VisualStudio.Workload.NativeDesktop'
            }
            $setup = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\setup.exe'
            $sargs = "modify --installPath `"$($vs.Path)`" --add $workload --includeRecommended --passive --norestart"
            Write-Host ''
            Write-Host "У $($vs.Path) немає компонента C++. Додати: `"$setup`" $sargs"
            if (-not (Ask 'Додати? (Windows попросить права адміністратора)')) {
                Write-Host 'Без цього збірка неможлива.'
                exit 1
            }
            $p = Start-Process -FilePath $setup -ArgumentList $sargs -Verb RunAs -Wait -PassThru
            # 3010 — встановлено, потрібне перезавантаження.
            if ($p.ExitCode -ne 0 -and $p.ExitCode -ne 3010) {
                Write-Host "Visual Studio Installer завершився з кодом $($p.ExitCode)"
                exit 1
            }
            if ($p.ExitCode -eq 3010) { Write-Host 'Компонент додано; Windows просить перезавантаження.' }
            continue
        }
        # Лише джерело winget: усі пакети тут звідти, а збій іншого джерела (наприклад,
        # msstore з помилкою сертифіката 0x8a15005e) інакше зупиняє встановлення.
        $wargs = @('install', '--id', $c.Id, '-e', '--source', 'winget',
            '--accept-package-agreements', '--accept-source-agreements') + $c.Extra
        # Команда для копіювання: аргументи з пробілами — в лапках.
        $shown = ($wargs | ForEach-Object { if ($_ -match ' ') { '"' + $_ + '"' } else { $_ } }) -join ' '
        Write-Host ''
        Write-Host "$($c.What): winget $shown"
        if (-not (Ask 'Встановити?')) {
            Write-Host 'Без цього збірка неможлива.'
            exit 1
        }
        & winget @wargs
        if ($LASTEXITCODE -ne 0) { Write-Host "winget завершився з кодом $LASTEXITCODE"; exit 1 }
    }
    Refresh-Path
    Write-Host ''
    $missing = Survey
    if ($missing.Count -gt 0) {
        Write-Host 'Досі бракує компонентів; можливо, потрібне нове вікно PowerShell або перезапуск.'
        exit 1
    }
}

Set-Location $Root

# Rust: інструментарій MSVC, версія не менша за потрібну egui.
if (Have rustup) {
    $host_triple = (Quiet { & rustup show } | Select-String 'Default host' | ForEach-Object { $_.ToString() })
    if ($host_triple -and $host_triple -notmatch 'msvc') {
        Write-Host "Rust налаштовано не на MSVC ($host_triple): rustup set default-host x86_64-pc-windows-msvc"
        if (Ask 'Перемкнути?') { & rustup set default-host x86_64-pc-windows-msvc } else { exit 1 }
    }
}
$rustcVer = [version](((& rustc --version) -split ' ')[1] -replace '-.*$', '')
if ($rustcVer -lt $MinRust) {
    Write-Host "Rust $rustcVer застарий, потрібен $MinRust або новіший."
    if ((Have rustup) -and (Ask 'Оновити (rustup update stable)?')) { & rustup update stable } else { exit 1 }
}

if ($Pull) {
    Write-Host ''
    Write-Host '== Оновлення коду'
    $dirty = & git status --porcelain --untracked-files=no
    if ($dirty) {
        Write-Host 'Є незакомічені зміни, оновлення пропущено, щоб їх не зачепити:'
        $dirty | ForEach-Object { Write-Host "  $_" }
        exit 1
    }
    & git pull --ff-only
    if ($LASTEXITCODE -ne 0) { Write-Host 'Не вдалося оновити без злиття: розберіться вручну.'; exit 1 }
}

# ---------- FFmpeg ----------
$haveFf = $null
$ffprobe = Join-Path $FfDir 'bin\ffprobe.exe'
if (Test-Path $ffprobe) {
    $line = (Quiet { & $ffprobe -hide_banner -version } | Select-Object -First 1)
    if ($line -match 'version n?([0-9.]+)') { $haveFf = $Matches[1] }
}
# Порівнюються лише major.minor: збірка гілки 9.1 після виходу 9.1.1 повідомляє n9.1.1.
$ffOk = $haveFf -and ($haveFf -eq $FfVersion -or $haveFf.StartsWith("$FfVersion."))
if (-not $ffOk) {
    Write-Host ''
    Write-Host "== FFmpeg $FfVersion LGPL shared: $(if ($haveFf) { "є $haveFf, потрібна $FfVersion" } else { 'ще немає' })"
    Write-Host "Джерело: $FfRelease/$FfAsset (близько 80 МБ)"
    if (-not (Ask 'Завантажити?')) { exit 1 }
    $src = Join-Path $Third 'src'
    New-Item -ItemType Directory -Force -Path $src | Out-Null
    $zip = Join-Path $src $FfAsset
    $sums = Join-Path $src 'ffmpeg-win64-checksums.sha256'
    $ProgressPreference = 'SilentlyContinue'
    # Windows PowerShell 5.1 без налаштувань реєстру може не пропонувати TLS 1.2, який потрібен GitHub.
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
    Invoke-WebRequest -UseBasicParsing -Uri "$FfRelease/checksums.sha256" -OutFile $sums
    Invoke-WebRequest -UseBasicParsing -Uri "$FfRelease/$FfAsset" -OutFile $zip
    # Рядок файлу контрольних сум з назвою архіву; сума — 64 шістнадцяткові символи.
    $entry = Get-Content $sums | Where-Object { $_ -match [regex]::Escape($FfAsset) } | Select-Object -First 1
    if (-not $entry -or $entry -notmatch '([0-9a-fA-F]{64})') {
        Write-Host "У checksums.sha256 немає суми для $FfAsset"; Remove-Item $zip; exit 1
    }
    $want = $Matches[1].ToLower()
    $got = (Get-FileHash -Algorithm SHA256 $zip).Hash.ToLower()
    if ($got -ne $want) {
        Write-Host "Контрольна сума не збігається: очікувалось $want, отримано $got"; Remove-Item $zip; exit 1
    }
    Write-Host "Контрольна сума збігається: $got"
    $tmp = Join-Path $Third 'build\ffmpeg-win64'
    if (Test-Path $tmp) { Remove-Item -Recurse -Force $tmp }
    Expand-Archive -Path $zip -DestinationPath $tmp
    $top = Get-ChildItem $tmp -Directory | Select-Object -First 1
    if (Test-Path $FfDir) { Remove-Item -Recurse -Force $FfDir }
    Move-Item $top.FullName $FfDir
    foreach ($need in @('bin\avcodec-*.dll', 'lib\avcodec.lib', 'include\libavcodec\avcodec.h')) {
        if (-not (Test-Path (Join-Path $FfDir $need))) {
            Write-Host "У збірці FFmpeg немає ${need}: формат архіву змінився, потрібне оновлення скрипта."
            exit 1
        }
    }
}

# ---------- збірка ----------
$env:FFMPEG_DIR = $FfDir
$env:Path = "$(Join-Path $FfDir 'bin');$env:Path"
$env:LIBCLANG_PATH = Find-LibClang
# aws-lc-sys без NASM у системі бере готові об'єктні файли з крейта.
if (-not (Have nasm)) { $env:AWS_LC_SYS_PREBUILT_NASM = '1' }

Write-Host ''
Write-Host '== Збірка (cargo build --release)'
$sw = [Diagnostics.Stopwatch]::StartNew()
& cargo build --release --locked -p hikview -p hikview-probe
if ($LASTEXITCODE -ne 0) { Write-Host 'Збірка не вдалася.'; exit 1 }
Write-Host ("Зібрано за {0:N0} с" -f $sw.Elapsed.TotalSeconds)

# ---------- dist\HikView ----------
$dist = Join-Path $Root 'dist\HikView'
if (Test-Path $dist) { Remove-Item -Recurse -Force $dist }
New-Item -ItemType Directory -Force -Path $dist | Out-Null
Copy-Item (Join-Path $Root 'target\release\hikview.exe'), (Join-Path $Root 'target\release\hikview-probe.exe') $dist
Copy-Item (Join-Path $FfDir 'bin\*.dll') $dist
$lic = Join-Path $FfDir 'LICENSE.txt'
if (Test-Path $lic) { Copy-Item $lic (Join-Path $dist 'FFmpeg-LICENSE.txt') }
Copy-Item (Join-Path $Root 'LICENSE') (Join-Path $dist 'LICENSE.txt')
Set-Content -Encoding UTF8 -Path (Join-Path $dist 'FFmpeg-SOURCE.txt') -Value @(
    "FFmpeg $FfVersion (LGPL 2.1 або новіша), бібліотеки DLL поруч без змін.",
    "Збірка: $FfRelease/$FfAsset",
    "Джерела FFmpeg: https://ffmpeg.org/releases/ffmpeg-$FfVersion.tar.xz",
    'Скрипти збірки: https://github.com/FFmpeg-Builds/FFmpeg-Builds'
)

$ver = (& (Join-Path $dist 'hikview.exe') --version)
$num = ((Select-String -Path (Join-Path $Root 'Cargo.toml') -Pattern '^version = "(.*)"' | Select-Object -First 1).Matches[0].Groups[1].Value)
$zipOut = Join-Path $Root "dist\HikView-$num-windows-x64.zip"
if (Test-Path $zipOut) { Remove-Item $zipOut }
Compress-Archive -Path $dist -DestinationPath $zipOut

Write-Host ''
Write-Host '== Готово'
Write-Host $ver
Write-Host "Папка: $dist"
Write-Host "Архів: $zipOut"
Write-Host "Запуск: $dist\hikview.exe"
