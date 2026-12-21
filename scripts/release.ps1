# Реліз HikView для Windows на GitHub (Фаза 14.U.7): те саме, що scripts/release.sh, на Windows.
#
# Публікується лише чистий коміт, на якому стоїть тег vX.Y.Z з версією з Cargo.toml і який
# разом із тегом уже є на origin. Скрипт збирає програму (scripts\build.ps1), запускає ті самі
# перевірки, що scripts/check.sh (rustfmt, clippy, тести), звіряє hikview.exe --version з
# комітом і додає HikView-X.Y.Z-windows-x64.zip у реліз. Немає релізу — створює його з
# описом із розділу «## X.Y.Z» файла CHANGELOG.md. SHA256SUMS у релізі доповнюється сумою
# zip. Перед публікацією через gh показує, що піде на GitHub, і чекає відповіді «y».
#
# Використання (PowerShell 5.1 або 7, з теки репозиторію):
#   powershell -ExecutionPolicy Bypass -File scripts\release.ps1
#   powershell -ExecutionPolicy Bypass -File scripts\release.ps1 -DryRun   # усе, крім публікації
#
# Репозиторій — той, у якому запущено скрипт (поточна тека), а не тека самого скрипта: для
# тегу, старішого за цей скрипт, його можна скопіювати, перейти на тег і запустити копію.
# Файл збережено в UTF-8 з BOM: без BOM PowerShell 5.1 читає кирилицю неправильно.

param(
    [switch]$DryRun,
    [switch]$Help
)

$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [System.Text.Encoding]::UTF8

if ($Help) {
    Get-Content $PSCommandPath -Encoding UTF8 | Select-Object -Skip 1 -First 15 | ForEach-Object { $_ -replace '^# ?', '' }
    exit 0
}

function Fail($msg) { Write-Host $msg; exit 1 }

function Have($cmd) { [bool](Get-Command $cmd -ErrorAction SilentlyContinue) }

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

# Вивід зовнішньої програми (stdout) без її stderr. У Windows PowerShell 5.1 рядок stderr
# зовнішньої програми при ErrorActionPreference = 'Stop' зупиняє скрипт навіть з 2>$null.
function Quiet([scriptblock]$Block) {
    $old = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try { & $Block 2>$null } finally { $ErrorActionPreference = $old }
}

# Те саме, але stdout і stderr разом, одним рядком (щоб розібрати текст помилки gh).
function Both([scriptblock]$Block) {
    $old = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try { ((& $Block 2>&1) | ForEach-Object { "$_" }) -join "`n" } finally { $ErrorActionPreference = $old }
}

# Записати текст у UTF-8 без BOM з переводами рядків LF (як у release.sh).
function Write-Lf($path, [string[]]$lines) {
    [IO.File]::WriteAllText($path, (($lines -join "`n") + "`n"), (New-Object System.Text.UTF8Encoding($false)))
}

# ---------- репозиторій і інструменти ----------
if (-not (Have git)) { Fail 'Немає git' }
$top = Quiet { & git rev-parse --show-toplevel }
if ($LASTEXITCODE -ne 0 -or -not $top) { Fail 'Запускайте з теки репозиторію HikView' }
$Root = (Resolve-Path $top).Path
Set-Location $Root
if (-not (Test-Path (Join-Path $Root 'scripts\build.ps1'))) { Fail "У $Root немає scripts\build.ps1" }

if (-not (Have gh)) {
    Write-Host 'Немає gh (GitHub CLI): winget install --id GitHub.cli -e --source winget --accept-package-agreements --accept-source-agreements'
    if (-not (Have winget)) { Fail 'winget не знайдено: встановіть gh з https://cli.github.com' }
    if (-not (Ask 'Встановити?')) { Fail 'Без gh реліз не опублікувати.' }
    & winget install --id GitHub.cli -e --source winget --accept-package-agreements --accept-source-agreements
    if ($LASTEXITCODE -ne 0) { Fail "winget завершився з кодом $LASTEXITCODE" }
    Refresh-Path
    if (-not (Have gh)) { Fail 'gh встановлено, але його не видно: відкрийте нове вікно PowerShell і запустіть скрипт ще раз.' }
}
Quiet { & gh auth status } | Out-Null
if ($LASTEXITCODE -ne 0) { Fail 'gh не увійшов у GitHub: gh auth login' }

$Version = ((Select-String -Path (Join-Path $Root 'Cargo.toml') -Pattern '^version = "(.*)"' | Select-Object -First 1).Matches[0].Groups[1].Value)
if ($Version -notmatch '^[0-9]+\.[0-9]+\.[0-9]+$') { Fail "Версія в Cargo.toml не X.Y.Z: «$Version»" }
$Tag = "v$Version"
$ZipName = "HikView-$Version-windows-x64.zip"
$Zip = Join-Path $Root "dist\$ZipName"

# Робоче дерево без змін і без нових файлів (dist\ і target\ ігноруються Git).
function Require-Clean($why) {
    $dirty = Quiet { & git status --porcelain }
    if ($LASTEXITCODE -ne 0) { Fail 'git status не вдався' }
    if ($dirty) {
        Write-Host "Є незакомічені зміни або нові файли ($why):"
        $dirty | ForEach-Object { Write-Host "  $_" }
        exit 1
    }
}

# ---------- коміт і тег ----------
Write-Host "== перевірка коміту для $Tag"
Require-Clean 'реліз — лише з чистого коміту'
Quiet { & git fetch --quiet --tags origin } | Out-Null
if ($LASTEXITCODE -ne 0) { Fail 'git fetch --tags origin не вдався' }
$Head = Quiet { & git rev-parse HEAD }
# Як у crates/core/build.rs (--version пакета): рівно 7 знаків, незалежно від core.abbrev.
$Short = Quiet { & git rev-parse --short=7 HEAD }
$TagCommit = Quiet { & git rev-parse -q --verify "refs/tags/$Tag^{commit}" }
if (-not $TagCommit) {
    Fail "Немає тегу $Tag (версія з Cargo.toml). Тег ставиться разом із версією: git tag -a $Tag -m `"HikView $Version`"; git push origin $Tag"
}
if ($TagCommit -ne $Head) {
    $tagShort = Quiet { & git rev-parse --short=7 $TagCommit }
    Fail "Тег $Tag стоїть на $tagShort, а поточний коміт — $Short. Реліз збирається з коміту тегу: git checkout $Tag"
}
# Тег на origin (для анотованого тегу ls-remote дає ще рядок «^{}» з комітом).
$remote = @{}
Quiet { & git ls-remote --tags origin "refs/tags/$Tag" "refs/tags/$Tag^{}" } | ForEach-Object {
    $f = $_ -split '\s+'
    if ($f.Count -ge 2) { $remote[$f[1]] = $f[0] }
}
$RemoteCommit = if ($remote["refs/tags/$Tag^{}"]) { $remote["refs/tags/$Tag^{}"] } else { $remote["refs/tags/$Tag"] }
if (-not $RemoteCommit) { Fail "Тегу $Tag немає на origin: git push origin $Tag" }
if ($RemoteCommit -ne $Head) { Fail "Тег $Tag на origin вказує на інший коміт ($RemoteCommit)" }
if (-not (Quiet { & git branch -r --contains HEAD })) { Fail "Коміт $Short не запушено в жодну гілку origin" }

# Опис релізу: розділ «## X.Y.Z (дата)» з CHANGELOG.md, без порожніх рядків по краях.
$changelog = Join-Path $Root 'CHANGELOG.md'
if (-not (Test-Path $changelog)) { Fail 'Немає CHANGELOG.md' }
$section = $false
$buf = New-Object System.Collections.Generic.List[string]
foreach ($l in (Get-Content $changelog -Encoding UTF8)) {
    if ($l -match '^## ') {
        if ($section) { break }
        $section = (($l -split '\s+')[1] -eq $Version)
        continue
    }
    if ($section) { $buf.Add($l) }
}
while ($buf.Count -gt 0 -and $buf[0].Trim() -eq '') { $buf.RemoveAt(0) }
while ($buf.Count -gt 0 -and $buf[$buf.Count - 1].Trim() -eq '') { $buf.RemoveAt($buf.Count - 1) }
if ($buf.Count -eq 0) { Fail "У CHANGELOG.md немає розділу «## $Version (дата)» з описом змін" }

# Чи є реліз на GitHub. gh повертає помилку і коли релізу немає, і коли немає мережі чи
# входу — їх розрізняє текст помилки.
$out = Both { & gh release view $Tag --json tagName }
$Exists = $false
if ($LASTEXITCODE -eq 0) {
    $Exists = $true
} elseif ($out -notmatch 'not found') {
    Fail "gh не зміг перевірити реліз ${Tag}: $out"
}
$InRelease = @()
if ($Exists) {
    $InRelease = @(Quiet { & gh release view $Tag --json assets -q '.assets[].name' })
    if ($LASTEXITCODE -ne 0) { Fail "gh не зміг прочитати файли релізу $Tag" }
}
# Ім'я відоме до збірки: файл, що вже є в релізі, не замінюється.
if ($InRelease -contains $ZipName) {
    Fail "$ZipName уже є в релізі $Tag; щоб замінити, спершу видаліть його на GitHub"
}

# ---------- збірка і перевірки ----------
Write-Host ''
Write-Host '== збірка (scripts\build.ps1)'
# build.ps1 закінчується exit 1 при помилці; змінні середовища для FFmpeg і libclang, які він
# ставить, лишаються в цьому процесі й потрібні cargo нижче.
$global:LASTEXITCODE = 0
& (Join-Path $Root 'scripts\build.ps1')
if ($LASTEXITCODE -ne 0) { Fail 'Збірка не вдалася' }
Set-Location $Root

Write-Host ''
Write-Host '== перевірки (як scripts/check.sh)'
& cargo fmt --all -- --check
if ($LASTEXITCODE -ne 0) { Fail 'cargo fmt --check: код не відформатовано' }
& cargo clippy --workspace --all-targets --locked -- -D warnings
if ($LASTEXITCODE -ne 0) { Fail 'cargo clippy знайшов проблеми' }
& cargo test --workspace --all-targets --locked
if ($LASTEXITCODE -ne 0) { Fail 'Тести не пройшли' }

# Збірка не змінила файли під Git і не перемкнула коміт.
Require-Clean 'після збірки'
if ((Quiet { & git rev-parse HEAD }) -ne $Head) { Fail 'Під час збірки змінився коміт' }
# Пакет зібрано з цього коміту: версія і коміт у --version.
$exe = Join-Path $Root 'dist\HikView\hikview.exe'
$verLine = (& $exe --version | Select-Object -First 1)
if (-not "$verLine".StartsWith("HikView $Version ($Short,")) {
    Fail "Пакет показує «$verLine», очікувалось HikView $Version ($Short, …)"
}
Write-Host "  $verLine"
if (-not (Test-Path $Zip)) { Fail "Немає пакета $Zip" }

# ---------- SHA256SUMS і опис ----------
$Stage = Join-Path $Root "dist\release\$Tag"
New-Item -ItemType Directory -Force -Path $Stage | Out-Null
$Sums = Join-Path $Stage 'SHA256SUMS'
$Notes = Join-Path $Stage 'notes.md'
$Old = Join-Path $Stage 'old'
# Інші файли в цьому каталозі не чіпаються.
foreach ($p in @($Sums, $Notes)) { if (Test-Path $p) { Remove-Item -Force $p } }
if (Test-Path $Old) { Remove-Item -Recurse -Force $Old }

$hash = (Get-FileHash -Algorithm SHA256 $Zip).Hash.ToLower()
$entries = @{}
$entries[$ZipName] = $hash
if ($Exists -and ($InRelease -contains 'SHA256SUMS')) {
    Quiet { & gh release download $Tag --pattern SHA256SUMS --dir $Old } | Out-Null
    if ($LASTEXITCODE -ne 0) { Fail "gh не зміг завантажити SHA256SUMS з релізу $Tag" }
    # Старі рядки — лише для файлів, які ще є в релізі і не завантажуються зараз.
    foreach ($l in (Get-Content (Join-Path $Old 'SHA256SUMS'))) {
        if ($l -match '^([0-9a-fA-F]{64})\s+\*?(.+?)\s*$') {
            $name = $Matches[2]
            if (($InRelease -contains $name) -and -not $entries.ContainsKey($name)) { $entries[$name] = $Matches[1].ToLower() }
        }
    }
    Remove-Item -Recurse -Force $Old
}
# Як sort -k2 у release.sh: за іменем файла.
$names = [string[]]@($entries.Keys)
[Array]::Sort($names, [StringComparer]::Ordinal)
Write-Lf $Sums ($names | ForEach-Object { "$($entries[$_])  $_" })

$notesLines = @($buf) + @('', ('Зібрано з коміту `' + $Short + '` (тег `' + $Tag + '`). Контрольні суми файлів — у `SHA256SUMS`.'))
Write-Lf $Notes $notesLines

Write-Host ''
Write-Host "== реліз $Tag ($Short)"
if ($Exists) { Write-Host 'Довантажити в наявний реліз:' } else { Write-Host "Новий реліз «HikView $Version», файли:" }
Write-Host ("  {0} ({1:N1} МБ)" -f $ZipName, ((Get-Item $Zip).Length / 1MB))
Write-Host '  SHA256SUMS:'
Get-Content $Sums | ForEach-Object { Write-Host "    $_" }
if (-not $Exists) {
    Write-Host 'Опис:'
    Get-Content $Notes -Encoding UTF8 | ForEach-Object { Write-Host "  $_" }
}
Write-Host "Файли релізу: $Stage"

if ($DryRun) {
    Write-Host '-DryRun: нічого не опубліковано'
    exit 0
}
if (-not (Ask 'Опублікувати на GitHub?')) { Fail 'Не опубліковано' }
if ($Exists) {
    # Одним викликом; --clobber замінює лише SHA256SUMS (ім'я zip перевірено вище).
    & gh release upload $Tag $Zip $Sums --clobber
} else {
    & gh release create $Tag --verify-tag --title "HikView $Version" --notes-file $Notes $Zip $Sums
}
if ($LASTEXITCODE -ne 0) { Fail "gh завершився з кодом $LASTEXITCODE" }
& gh release view $Tag --json url -q .url
