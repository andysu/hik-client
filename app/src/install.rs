//! Встановлення оновлення (Фаза 14.U.5): пакет для цієї ОС з релізу GitHub завантажується
//! з прогресом і можливістю скасувати, перевіряється сумою SHA-256 з `SHA256SUMS` релізу і
//! встановлюється:
//! - Windows — файли теки програми замінюються новими (зайнятий `.exe` і DLL спершу
//!   перейменовуються на `*.old`, їх прибирає наступний запуск), потім перезапуск;
//! - Linux — `install.sh` з пакета замінює `~/.local/lib/hikview`, потім перезапуск;
//! - macOS — образ диска відкривається, HikView перетягується в «Програми» вручну.
//!
//! Архіви розпаковує системний `tar` (на Windows 10 і новіших — `tar.exe`, він читає й zip).

use hikview_core::lang::tr;
use hikview_core::trf;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use sha2::{Digest as _, Sha256};

use crate::update::Release;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Таймаут кожної операції (заголовки відповіді, кожне читання), а не всього файла.
const IO_TIMEOUT: Duration = Duration::from_secs(30);
/// Найбільший `SHA256SUMS`, байтів.
const SUMS_MAX: u64 = 64 * 1024;
/// Як часто повідомляти про прогрес.
const PROGRESS_EVERY: Duration = Duration::from_millis(150);
/// Текст помилки, коли завантаження скасовано.
pub fn cancelled() -> &'static str {
    tr("завантаження скасовано", "download cancelled")
}

/// Прогрес завантаження і прапорець скасування (спільні з інтерфейсом).
#[derive(Debug, Default)]
pub struct Progress {
    pub done: AtomicU64,
    pub total: AtomicU64,
    pub cancel: AtomicBool,
}

/// Чим закінчилося.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Done {
    /// Нову версію встановлено: запустити цей файл замість поточного процесу.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    Restart(PathBuf),
    /// Образ диска відкрито (macOS).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Opened,
}

/// Завантажити, перевірити і встановити пакет релізу для цієї ОС. Блокує: викликати з
/// фонового потоку. `on_progress` — не частіше [`PROGRESS_EVERY`].
pub fn run(
    release: &Release,
    progress: &Arc<Progress>,
    on_progress: impl Fn(),
) -> Result<Done, String> {
    let package = release.package().ok_or(tr(
        "у релізі немає пакета для цієї системи — завантажте його зі сторінки релізу",
        "the release has no package for this system — download it from the release page",
    ))?;
    let sums = release.sums().ok_or(tr(
        "у релізі немає файла SHA256SUMS",
        "the release has no SHA256SUMS file",
    ))?;
    // Куди встановлювати — до завантаження, щоб не завантажувати марно.
    let target = Target::current()?;
    let http = reqwest::blocking::Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        // У blocking-клієнті reqwest таймаут діє на кожну операцію окремо: великий пакет
        // він не обмежує, а зависле з'єднання обриває (інакше «Скасувати» чекала б вічно).
        .timeout(IO_TIMEOUT)
        .user_agent(format!("HikView/{}", hikview_core::version::VERSION))
        .build()
        .map_err(|e| e.to_string())?;
    let sums_text = get_text(&http, &sums.url, SUMS_MAX)?;
    let want = crate::update::sum_of(&sums_text, &package.name).ok_or_else(|| {
        trf!(
            "у SHA256SUMS немає суми для {}",
            "SHA256SUMS has no sum for {}",
            package.name
        )
    })?;

    let dir = work_dir(&release.version.to_string())?;
    let result = (|| {
        let file = dir.join(&package.name);
        progress.total.store(package.size, Ordering::Relaxed);
        download_checked(&http, &package.url, &file, &want, progress, on_progress)?;
        tracing::info!(
            "оновлення {}: завантажено й перевірено {}",
            release.version,
            file.display()
        );
        target.install(&file, &dir)
    })();
    // Робоча тека більше не потрібна — крім відкритого образу диска (macOS).
    if result != Ok(Done::Opened) {
        let _ = std::fs::remove_dir_all(&dir);
    }
    match &result {
        Ok(done) => tracing::info!("оновлення {}: {done:?}", release.version),
        Err(e) => tracing::info!("оновлення {}: {e}", release.version),
    }
    result
}

/// Нова тека для завантаження: неповторна назва і доступ лише власнику. У спільній `/tmp`
/// (Linux) заздалегідь створена кимось іншим тека з передбачуваною назвою дала б змогу
/// підмінити пакет після перевірки суми.
fn work_dir(version: &str) -> Result<PathBuf, String> {
    let base = std::env::temp_dir();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    for i in 0..10 {
        let dir = base.join(format!(
            "hikview-update-{version}-{}-{nanos}-{i}",
            std::process::id()
        ));
        // `mut` потрібен лише для режиму доступу на Unix.
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        // Не рекурсивно: наявна тека — помилка, а не чужа тека для нас.
        match builder.create(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(trf!("тека {}: {e}", "folder {}: {e}", dir.display())),
        }
    }
    Err(trf!(
        "не вдалося створити тимчасову теку в {}",
        "could not create a temporary folder in {}",
        base.display()
    ))
}

/// GET невеликого текстового файла (не більше `max` байтів).
fn get_text(http: &reqwest::blocking::Client, url: &str, max: u64) -> Result<String, String> {
    let resp = http
        .get(url)
        .send()
        .map_err(|e| trf!("немає зв'язку з GitHub ({e})", "cannot reach GitHub ({e})"))?;
    if !resp.status().is_success() {
        return Err(trf!(
            "GitHub відповів кодом {} на {url}",
            "GitHub answered with code {} for {url}",
            resp.status().as_u16()
        ));
    }
    let mut text = String::new();
    resp.take(max + 1)
        .read_to_string(&mut text)
        .map_err(|e| format!("{url}: {e}"))?;
    if text.len() as u64 > max {
        return Err(trf!(
            "{url}: файл більший за {max} байтів",
            "{url}: the file is larger than {max} bytes"
        ));
    }
    Ok(text)
}

/// Завантажити `url` у `file` (через `file.part`); повертає SHA-256 малими літерами.
fn download(
    http: &reqwest::blocking::Client,
    url: &str,
    file: &Path,
    progress: &Progress,
    on_progress: impl Fn(),
) -> Result<String, String> {
    let resp = http
        .get(url)
        .send()
        .map_err(|e| trf!("немає зв'язку з GitHub ({e})", "cannot reach GitHub ({e})"))?;
    if !resp.status().is_success() {
        return Err(trf!(
            "GitHub відповів кодом {} на завантаження",
            "GitHub answered with code {} to the download",
            resp.status().as_u16()
        ));
    }
    if let Some(len) = resp.content_length() {
        progress.total.store(len, Ordering::Relaxed);
    }
    let part = file.with_extension("part");
    let out = std::fs::File::create(&part).map_err(|e| format!("{}: {e}", part.display()))?;
    let result = copy_hashing(resp, out, progress, on_progress);
    match result {
        Ok(hash) => {
            std::fs::rename(&part, file).map_err(|e| format!("{}: {e}", file.display()))?;
            Ok(hash)
        }
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            Err(e)
        }
    }
}

/// [`download`] і звірка з сумою з `SHA256SUMS`; файл із чужою сумою видаляється.
fn download_checked(
    http: &reqwest::blocking::Client,
    url: &str,
    file: &Path,
    want: &str,
    progress: &Progress,
    on_progress: impl Fn(),
) -> Result<(), String> {
    let got = download(http, url, file, progress, on_progress)?;
    if !got.eq_ignore_ascii_case(want) {
        let _ = std::fs::remove_file(file);
        let name = file
            .file_name()
            .map_or_else(Default::default, |n| n.to_string_lossy());
        return Err(trf!(
            "контрольна сума {name} не збігається з SHA256SUMS: файл пошкоджено під час \
             завантаження або підмінено; нічого не встановлено",
            "the checksum of {name} does not match SHA256SUMS: the file was damaged during \
             download or replaced; nothing was installed"
        ));
    }
    Ok(())
}

/// Скопіювати з `src` у `dst`, рахуючи SHA-256 і прогрес; перевіряє скасування.
fn copy_hashing(
    mut src: impl Read,
    mut dst: impl Write,
    progress: &Progress,
    on_progress: impl Fn(),
) -> Result<String, String> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut last = Instant::now();
    progress.done.store(0, Ordering::Relaxed);
    loop {
        if progress.cancel.load(Ordering::Relaxed) {
            return Err(cancelled().into());
        }
        let n = match src.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => {
                return Err(trf!(
                    "завантаження перервано ({e})",
                    "download interrupted ({e})"
                ));
            }
        };
        hasher.update(&buf[..n]);
        dst.write_all(&buf[..n])
            .map_err(|e| trf!("запис на диск: {e}", "writing to disk: {e}"))?;
        progress.done.fetch_add(n as u64, Ordering::Relaxed);
        if last.elapsed() >= PROGRESS_EVERY {
            last = Instant::now();
            on_progress();
        }
    }
    dst.flush()
        .map_err(|e| trf!("запис на диск: {e}", "writing to disk: {e}"))?;
    on_progress();
    Ok(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Куди встановлюється оновлення на цій ОС.
enum Target {
    /// macOS: відкрити образ диска.
    #[cfg(target_os = "macos")]
    Open,
    /// Linux: `install.sh` пакета; тека програми `~/.local/lib/hikview`.
    #[cfg(all(unix, not(target_os = "macos")))]
    Linux { app_dir: PathBuf },
    /// Windows: тека з `hikview.exe`.
    #[cfg(windows)]
    Windows { dir: PathBuf },
}

impl Target {
    #[cfg(target_os = "macos")]
    fn current() -> Result<Self, String> {
        Ok(Self::Open)
    }

    /// Лише програма, встановлена `install.sh` (`~/.local/lib/hikview/hikview`): інакше
    /// невідомо, що й куди замінювати.
    #[cfg(all(unix, not(target_os = "macos")))]
    fn current() -> Result<Self, String> {
        let home = std::env::var_os("HOME").ok_or(tr(
            "невідомий домашній каталог (HOME)",
            "unknown home folder (HOME)",
        ))?;
        let app_dir = PathBuf::from(home).join(".local/lib/hikview");
        let exe = std::env::current_exe()
            .and_then(|p| p.canonicalize())
            .map_err(|e| trf!("шлях до програми: {e}", "program path: {e}"))?;
        let canonical = app_dir.canonicalize().ok();
        if canonical.is_none() || exe.parent() != canonical.as_deref() {
            return Err(trf!(
                "HikView запущено з {}, а не з {} (встановлення пакетом через install.sh) — \
                 оновіть вручну: завантажте пакет зі сторінки релізу",
                "HikView is running from {}, not from {} (installed by the package’s install.sh) — \
                 update by hand: download the package from the release page",
                exe.display(),
                app_dir.display()
            ));
        }
        Ok(Self::Linux { app_dir })
    }

    #[cfg(windows)]
    fn current() -> Result<Self, String> {
        let exe = std::env::current_exe()
            .map_err(|e| trf!("шлях до програми: {e}", "program path: {e}"))?;
        let dir = exe
            .parent()
            .ok_or(tr("невідома тека програми", "unknown program folder"))?
            .to_path_buf();
        // Тека має бути доступна на запис (наприклад, не Program Files без прав адміністратора).
        let probe = dir.join(".hikview-write-test");
        std::fs::write(&probe, b"").map_err(|e| {
            trf!(
                "тека {} недоступна на запис ({e}) — оновіть вручну",
                "folder {} is not writable ({e}) — update by hand",
                dir.display()
            )
        })?;
        let _ = std::fs::remove_file(&probe);
        Ok(Self::Windows { dir })
    }

    fn install(&self, package: &Path, work: &Path) -> Result<Done, String> {
        match self {
            #[cfg(target_os = "macos")]
            Self::Open => {
                let _ = work;
                let status = std::process::Command::new("open")
                    .arg(package)
                    .status()
                    .map_err(|e| format!("open: {e}"))?;
                if !status.success() {
                    return Err(trf!(
                        "образ диска {} не відкрився",
                        "disk image {} did not open",
                        package.display()
                    ));
                }
                Ok(Done::Opened)
            }
            #[cfg(all(unix, not(target_os = "macos")))]
            Self::Linux { app_dir } => {
                let unpacked = unpack(package, work)?;
                let script = only_dir(&unpacked)?.join("install.sh");
                let out = std::process::Command::new(&script)
                    .output()
                    .map_err(|e| format!("{}: {e}", script.display()))?;
                if !out.status.success() {
                    return Err(trf!(
                        "install.sh не встановив оновлення: {}",
                        "install.sh did not install the update: {}",
                        String::from_utf8_lossy(&out.stderr).trim()
                    ));
                }
                Ok(Done::Restart(app_dir.join("hikview")))
            }
            #[cfg(windows)]
            Self::Windows { dir } => {
                let unpacked = unpack(package, work)?;
                let src = only_dir(&unpacked)?;
                if !src.join("hikview.exe").is_file() {
                    return Err(tr(
                        "у пакеті немає hikview.exe",
                        "the package has no hikview.exe",
                    )
                    .into());
                }
                replace_files(&src, dir)?;
                Ok(Done::Restart(dir.join("hikview.exe")))
            }
        }
    }
}

/// Розпакувати архів системним `tar` у `work/unpacked` (наново).
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn unpack(archive: &Path, work: &Path) -> Result<PathBuf, String> {
    let out = work.join("unpacked");
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    let tar = if cfg!(windows) {
        // Саме системний tar.exe, а не перший у PATH.
        std::env::var_os("SystemRoot")
            .map(|r| PathBuf::from(r).join("System32").join("tar.exe"))
            .unwrap_or_else(|| PathBuf::from("tar"))
    } else {
        PathBuf::from("tar")
    };
    let result = std::process::Command::new(&tar)
        .arg("-xf")
        .arg(archive)
        .arg("-C")
        .arg(&out)
        .output()
        .map_err(|e| format!("{}: {e}", tar.display()))?;
    if !result.status.success() {
        return Err(trf!(
            "архів не розпаковано: {}",
            "the archive was not unpacked: {}",
            String::from_utf8_lossy(&result.stderr).trim()
        ));
    }
    Ok(out)
}

/// Єдина тека верхнього рівня в розпакованому архіві (`HikView` чи `HikView-…`).
#[cfg_attr(target_os = "macos", allow(dead_code))]
fn only_dir(unpacked: &Path) -> Result<PathBuf, String> {
    let mut dirs = std::fs::read_dir(unpacked)
        .map_err(|e| format!("{}: {e}", unpacked.display()))?
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path());
    match (dirs.next(), dirs.next()) {
        (Some(d), None) => Ok(d),
        _ => Err(tr(
            "у пакеті очікувалась одна тека верхнього рівня",
            "the package should have one top-level folder",
        )
        .into()),
    }
}

/// Замінити файли теки `dst` файлами з `src` (лише файли верхнього рівня: пакет Windows
/// пласкої будови). Наявний файл спершу відсувається в `<ім'я>.old` (на Windows так можна
/// й із запущеним `.exe` і завантаженими DLL), потім копіюється новий. При помилці все
/// повертається як було.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn replace_files(src: &Path, dst: &Path) -> Result<(), String> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(src).map_err(|e| format!("{}: {e}", src.display()))? {
        let entry = entry.map_err(|e| format!("{}: {e}", src.display()))?;
        if entry.file_type().is_ok_and(|t| t.is_file()) {
            files.push(entry.file_name());
        }
    }
    // (новий файл, куди відсунуто старий) — для відкату.
    let mut done: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
    let result = (|| {
        for name in &files {
            let target = dst.join(name);
            let old = if target.exists() {
                let old = free_old_name(&target)?;
                std::fs::rename(&target, &old).map_err(|e| format!("{}: {e}", target.display()))?;
                Some(old)
            } else {
                None
            };
            done.push((target.clone(), old));
            std::fs::copy(src.join(name), &target)
                .map_err(|e| format!("{}: {e}", target.display()))?;
        }
        Ok(())
    })();
    if result.is_err() {
        for (target, old) in done.iter().rev() {
            let _ = std::fs::remove_file(target);
            if let Some(old) = old
                && let Err(e) = std::fs::rename(old, target)
            {
                tracing::warn!("{} не повернуто з {}: {e}", target.display(), old.display());
            }
        }
    }
    result
}

/// `<шлях>.old` (`n` = 0) або `<шлях>.<n>.old`.
fn old_name(path: &Path, n: u32) -> PathBuf {
    let mut s = path.as_os_str().to_owned();
    if n > 0 {
        s.push(format!(".{n}"));
    }
    s.push(".old");
    PathBuf::from(s)
}

/// Куди відсунути наявний файл: `<ім'я>.old`, а якщо той не видаляється (ним ще працює
/// попередня версія, Windows) — `<ім'я>.1.old` … `<ім'я>.9.old`.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
fn free_old_name(path: &Path) -> Result<PathBuf, String> {
    for n in 0..10 {
        let old = old_name(path, n);
        if !old.exists() || std::fs::remove_file(&old).is_ok() {
            return Ok(old);
        }
    }
    Err(trf!(
        "{}: забагато старих копій *.old — перезапустіть HikView і спробуйте ще раз",
        "{}: too many old *.old copies — restart HikView and try again",
        path.display()
    ))
}

/// Ім'я файла, старою копією якого є `name` (`hikview.exe.old`, `hikview.exe.2.old` →
/// `hikview.exe`).
fn old_base(name: &str) -> Option<&str> {
    let base = name.strip_suffix(".old")?;
    Some(match base.rsplit_once('.') {
        Some((b, n)) if n.len() == 1 && n.bytes().all(|c| (b'1'..=b'9').contains(&c)) => b,
        _ => base,
    })
}

/// Прибрати старі копії, що лишилися в теці програми після оновлення (Windows, під час
/// запуску): лише `<ім'я>.old` і `<ім'я>.<n>.old`, коли поруч є сам `<ім'я>`, — інші
/// файли з розширенням `.old` не чіпаються. Зайняті (ще працює попередня версія) лишаються.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub fn remove_old_files(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.filter_map(Result::ok) {
        let name = e.file_name();
        let Some(base) = name.to_str().and_then(old_base) else {
            continue;
        };
        if !e.file_type().is_ok_and(|t| t.is_file()) || !dir.join(base).is_file() {
            continue;
        }
        let path = e.path();
        match std::fs::remove_file(&path) {
            Ok(()) => tracing::info!("прибрано {}", path.display()),
            Err(e) => tracing::debug!("{}: {e}", path.display()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("hikview-install-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn copy_hashing_counts_and_hashes() {
        let data = vec![7u8; 200_000];
        let progress = Progress::default();
        let mut out = Vec::new();
        let calls = std::cell::Cell::new(0);
        let hash = copy_hashing(&data[..], &mut out, &progress, || {
            calls.set(calls.get() + 1)
        })
        .unwrap();
        assert_eq!(out, data);
        assert_eq!(progress.done.load(Ordering::Relaxed), 200_000);
        assert_eq!(hash, hex(&Sha256::digest(&data)));
        assert!(calls.get() >= 1, "прогрес — хоча б наприкінці");
        assert_eq!(
            hex(&Sha256::digest(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn copy_hashing_stops_on_cancel() {
        let progress = Progress::default();
        progress.cancel.store(true, Ordering::Relaxed);
        let err = copy_hashing(&[1u8; 10][..], Vec::new(), &progress, || {}).unwrap_err();
        assert_eq!(err, cancelled());
    }

    /// HTTP-сервер на 127.0.0.1 з однією відповіддю; повертає адресу.
    fn serve_once(status: &'static str, body: Vec<u8>) -> String {
        use std::io::{BufRead, BufReader};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            while reader.read_line(&mut line).is_ok_and(|n| n > 0) && line != "\r\n" {
                line.clear();
            }
            let head = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
        });
        format!("http://{addr}/pkg")
    }

    #[test]
    fn download_writes_file_with_hash_and_progress() {
        let d = dir("download");
        let body: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
        let url = serve_once("200 OK", body.clone());
        let http = reqwest::blocking::Client::new();
        let progress = Progress::default();
        let file = d.join("HikView-2.5.0-linux-x86_64.tar.gz");
        let hash = download(&http, &url, &file, &progress, || {}).unwrap();
        assert_eq!(hash, hex(&Sha256::digest(&body)));
        assert_eq!(std::fs::read(&file).unwrap(), body);
        assert_eq!(progress.total.load(Ordering::Relaxed), 300_000);
        assert_eq!(progress.done.load(Ordering::Relaxed), 300_000);
        assert!(!file.with_extension("part").exists());
        // Помилка сервера: файла немає.
        let url = serve_once("404 Not Found", b"no".to_vec());
        let missing = d.join("missing.zip");
        assert!(download(&http, &url, &missing, &progress, || {}).is_err());
        assert!(!missing.exists() && !missing.with_extension("part").exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn download_checked_refuses_wrong_sum() {
        let d = dir("checked");
        let body = b"package bytes".to_vec();
        let right = hex(&Sha256::digest(&body));
        let http = reqwest::blocking::Client::new();
        let progress = Progress::default();
        let file = d.join("HikView-2.5.0-windows-x64.zip");
        // Сума з SHA256SUMS може бути великими літерами.
        let url = serve_once("200 OK", body.clone());
        download_checked(&http, &url, &file, &right.to_uppercase(), &progress, || {}).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), body);
        std::fs::remove_file(&file).unwrap();
        // Інша сума: помилка, файла не лишається.
        let wrong = hex(&Sha256::digest(b"other"));
        let url = serve_once("200 OK", body);
        let err = download_checked(&http, &url, &file, &wrong, &progress, || {}).unwrap_err();
        assert!(err.contains("не збігається"), "{err}");
        assert!(err.contains("HikView-2.5.0-windows-x64.zip"), "{err}");
        assert!(!file.exists() && !file.with_extension("part").exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn replace_files_keeps_old_and_adds_new() {
        let d = dir("replace");
        let (src, dst) = (d.join("src"), d.join("dst"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(dst.join("sub")).unwrap();
        std::fs::write(src.join("hikview.exe"), "new").unwrap();
        std::fs::write(src.join("avcodec-62.dll"), "lib").unwrap();
        std::fs::write(dst.join("hikview.exe"), "old").unwrap();
        // Залишок попереднього оновлення; чужі файли `.old`.
        std::fs::write(dst.join("hikview.exe.old"), "older").unwrap();
        std::fs::write(dst.join("ui.toml"), "keep").unwrap();
        std::fs::write(dst.join("notes.old"), "user").unwrap();
        std::fs::write(dst.join("gone.dll.old"), "user").unwrap();
        replace_files(&src, &dst).unwrap();
        let read = |n: &str| std::fs::read_to_string(dst.join(n)).unwrap();
        assert_eq!(read("hikview.exe"), "new");
        assert_eq!(read("hikview.exe.old"), "old");
        assert_eq!(read("avcodec-62.dll"), "lib");
        assert_eq!(read("ui.toml"), "keep");
        std::fs::write(dst.join("hikview.exe.3.old"), "older").unwrap();
        remove_old_files(&dst);
        assert!(!dst.join("hikview.exe.old").exists());
        assert!(!dst.join("hikview.exe.3.old").exists());
        assert_eq!(read("notes.old"), "user", "без notes — не наш");
        assert_eq!(read("gone.dll.old"), "user");
        assert_eq!(read("hikview.exe"), "new");
        assert!(dst.join("sub").is_dir());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn replace_files_rolls_back_on_error() {
        use std::os::unix::fs::PermissionsExt;
        let d = dir("rollback");
        let (src, dst) = (d.join("src"), d.join("dst"));
        std::fs::create_dir_all(&src).unwrap();
        std::fs::create_dir_all(&dst).unwrap();
        std::fs::write(src.join("a"), "new a").unwrap();
        std::fs::write(src.join("b"), "new b").unwrap();
        // Другий файл не прочитати: копіювання впаде після заміни першого.
        std::fs::set_permissions(src.join("b"), std::fs::Permissions::from_mode(0o000)).unwrap();
        std::fs::write(dst.join("a"), "old a").unwrap();
        std::fs::write(dst.join("b"), "old b").unwrap();
        let readable = std::fs::read(src.join("b")).is_ok();
        if !readable {
            assert!(replace_files(&src, &dst).is_err());
            assert_eq!(std::fs::read_to_string(dst.join("a")).unwrap(), "old a");
            assert_eq!(std::fs::read_to_string(dst.join("b")).unwrap(), "old b");
            assert!(!dst.join("a.old").exists() && !dst.join("b.old").exists());
        }
        std::fs::set_permissions(src.join("b"), std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn old_names() {
        let p = Path::new("d/hikview.exe");
        assert_eq!(old_name(p, 0), Path::new("d/hikview.exe.old"));
        assert_eq!(old_name(p, 2), Path::new("d/hikview.exe.2.old"));
        assert_eq!(old_base("hikview.exe.old"), Some("hikview.exe"));
        assert_eq!(old_base("hikview.exe.9.old"), Some("hikview.exe"));
        assert_eq!(old_base("avcodec-62.dll.old"), Some("avcodec-62.dll"));
        assert_eq!(old_base("v.10.old"), Some("v.10"));
        assert_eq!(old_base("hikview.exe"), None);
    }

    #[cfg(unix)]
    #[test]
    fn work_dir_is_new_and_private() {
        use std::os::unix::fs::PermissionsExt;
        let a = work_dir("0.0.0-test").unwrap();
        let b = work_dir("0.0.0-test").unwrap();
        assert_ne!(a, b);
        let mode = std::fs::metadata(&a).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        std::fs::remove_dir_all(&a).unwrap();
        std::fs::remove_dir_all(&b).unwrap();
    }

    #[test]
    fn unpack_tar_gz_and_find_dir() {
        let d = dir("unpack");
        let pkg = d.join("pkg");
        std::fs::create_dir_all(pkg.join("HikView-2.5.0-linux-x86_64")).unwrap();
        std::fs::write(
            pkg.join("HikView-2.5.0-linux-x86_64/install.sh"),
            "#!/bin/sh\n",
        )
        .unwrap();
        let archive = d.join("p.tar.gz");
        let ok = std::process::Command::new("tar")
            .arg("-czf")
            .arg(&archive)
            .arg("-C")
            .arg(&pkg)
            .arg("HikView-2.5.0-linux-x86_64")
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let out = unpack(&archive, &d).unwrap();
        let top = only_dir(&out).unwrap();
        assert!(top.join("install.sh").is_file());
        assert!(only_dir(&d).is_err(), "кілька тек — помилка");
        assert!(unpack(&d.join("missing.tar.gz"), &d).is_err());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
