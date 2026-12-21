//! Перевірка оновлень (Фаза 14.U.4): останній реліз HikView на GitHub. Завантаження й
//! встановлення пакета — [`crate::install`] (14.U.5).
//!
//! Запит — `GET https://api.github.com/repos/<REPO>/releases/latest` без даних користувача
//! (у заголовку `User-Agent` лише назва й версія програми). Під час запуску — не частіше
//! разу на добу (галка «Перевіряти автоматично» в меню, `update_check` в `ui.toml`), з
//! меню — будь-коли.

use hikview_core::lang::tr;
use hikview_core::trf;
use std::fmt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hikview_core::version;
use serde::Deserialize;

/// Репозиторій з релізами.
pub const REPO: &str = "andysu/hik-client";
/// Найменший проміжок між перевірками під час запуску.
pub const INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const TIMEOUT: Duration = Duration::from_secs(15);
/// Найдовший опис змін у вікні, символів.
const NOTES_MAX: usize = 4000;

/// Номер версії `X.Y.Z`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u32, pub u32, pub u32);

impl Version {
    /// `X.Y.Z` або `vX.Y.Z`; інше (зокрема `2.5.0-rc1`) — `None`.
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        let s = s.strip_prefix('v').unwrap_or(s);
        let mut parts = s.split('.').map(|p| {
            (!p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
                .then(|| p.parse::<u32>().ok())
                .flatten()
        });
        let v = Version(parts.next()??, parts.next()??, parts.next()??);
        parts.next().is_none().then_some(v)
    }

    /// Версія цієї збірки.
    pub fn current() -> Option<Self> {
        Self::parse(version::VERSION)
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// Реліз на GitHub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    /// Опис змін (з `CHANGELOG.md`), обрізаний до [`NOTES_MAX`].
    pub notes: String,
    /// Сторінка релізу на github.com.
    pub url: String,
    /// Файли релізу з адресою на github.com.
    pub assets: Vec<Asset>,
}

/// Файл релізу.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
}

impl Release {
    /// Пакет для цієї ОС і процесора.
    pub fn package(&self) -> Option<&Asset> {
        self.package_for(std::env::consts::OS, std::env::consts::ARCH)
    }

    /// Пакет для ОС і процесора (`std::env::consts`): macOS — образ диска (universal або
    /// під процесор), Linux x86_64 — `.tar.gz`, Windows x86_64 — `.zip`. Імена — як у
    /// `scripts/package-*.sh` і `scripts/build.ps1`.
    pub fn package_for(&self, os: &str, arch: &str) -> Option<&Asset> {
        let v = self.version;
        let names = match (os, arch) {
            ("macos", "aarch64") => vec![
                format!("HikView-{v}-universal.dmg"),
                format!("HikView-{v}-arm64.dmg"),
            ],
            ("macos", _) => vec![
                format!("HikView-{v}-universal.dmg"),
                format!("HikView-{v}-{arch}.dmg"),
            ],
            ("linux", "x86_64") => vec![format!("HikView-{v}-linux-x86_64.tar.gz")],
            ("windows", "x86_64") => vec![format!("HikView-{v}-windows-x64.zip")],
            _ => Vec::new(),
        };
        names
            .iter()
            .find_map(|n| self.assets.iter().find(|a| &a.name == n))
    }

    /// Файл контрольних сум релізу.
    pub fn sums(&self) -> Option<&Asset> {
        self.assets.iter().find(|a| a.name == "SHA256SUMS")
    }
}

/// Сума SHA-256 файла `name` з `SHA256SUMS` (рядки `<сума>  <ім'я>` або `<сума> *<ім'я>`),
/// малими літерами.
pub fn sum_of(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (hash, rest) = line.trim().split_once(char::is_whitespace)?;
        let file = rest.trim_start();
        let file = file.strip_prefix('*').unwrap_or(file);
        (file == name && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
            .then(|| hash.to_ascii_lowercase())
    })
}

/// Результат перевірки.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Є новіша версія.
    Newer(Release),
    /// Встановлена версія — остання (або новіша за реліз).
    Current(Version),
    Failed(String),
}

/// Відповідь `releases/latest` (потрібні поля).
#[derive(Deserialize)]
struct Latest {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    html_url: String,
    #[serde(default)]
    assets: Vec<LatestAsset>,
}

#[derive(Deserialize)]
struct LatestAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

/// Розібрати відповідь `releases/latest`.
pub fn parse_latest(json: &str) -> Result<Release, String> {
    let latest: Latest = serde_json::from_str(json).map_err(|e| {
        trf!(
            "незрозуміла відповідь GitHub: {e}",
            "unexpected GitHub response: {e}"
        )
    })?;
    let version = Version::parse(&latest.tag_name).ok_or_else(|| {
        trf!(
            "тег релізу «{}» не має вигляду vX.Y.Z",
            "release tag “{}” is not of the form vX.Y.Z",
            latest.tag_name
        )
    })?;
    // Відкривається в переглядачі — лише сторінка на github.com.
    if !latest.html_url.starts_with("https://github.com/") {
        return Err(tr(
            "адреса релізу не на github.com",
            "the release address is not on github.com",
        )
        .into());
    }
    let mut notes = latest.body.unwrap_or_default().replace("\r\n", "\n");
    if let Some((cut, _)) = notes.char_indices().nth(NOTES_MAX) {
        notes.truncate(cut);
        notes.push('…');
    }
    // Завантажуються лише файли з github.com (звідти — перенаправлення на сховище GitHub).
    let assets = latest
        .assets
        .into_iter()
        .filter(|a| a.browser_download_url.starts_with("https://github.com/"))
        .map(|a| Asset {
            name: a.name,
            url: a.browser_download_url,
            size: a.size,
        })
        .collect();
    Ok(Release {
        version,
        notes: notes.trim().to_string(),
        url: latest.html_url,
        assets,
    })
}

/// Порівняти встановлену версію з релізом.
pub fn compare(current: Version, latest: Release) -> Outcome {
    if latest.version > current {
        Outcome::Newer(latest)
    } else {
        Outcome::Current(current)
    }
}

/// Чи час перевіряти під час запуску: ще не перевіряли, минула доба або годинник
/// переведено назад.
pub fn due(last: Option<u64>, now: u64) -> bool {
    match last {
        None => true,
        Some(last) => now < last || now - last >= INTERVAL.as_secs(),
    }
}

/// Секунди Unix зараз.
pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Запитати останній реліз на GitHub.
pub fn fetch() -> Result<Release, String> {
    let http = reqwest::blocking::Client::builder()
        .timeout(TIMEOUT)
        .connect_timeout(TIMEOUT)
        .user_agent(format!("HikView/{}", version::VERSION))
        .build()
        .map_err(|e| e.to_string())?;
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let resp = http
        .get(&url)
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .send()
        .map_err(|e| trf!("немає зв'язку з GitHub ({e})", "cannot reach GitHub ({e})"))?;
    match resp.status().as_u16() {
        200 => {}
        404 => {
            return Err(tr(
                "на GitHub ще немає релізів",
                "there are no releases on GitHub yet",
            )
            .into());
        }
        403 | 429 => {
            return Err(tr(
                "GitHub тимчасово обмежив запити, спробуйте пізніше",
                "GitHub is rate-limiting requests, try again later",
            )
            .into());
        }
        s => {
            return Err(trf!(
                "GitHub відповів кодом {s}",
                "GitHub answered with code {s}"
            ));
        }
    }
    let text = resp.text().map_err(|e| {
        trf!(
            "відповідь GitHub не прочитано ({e})",
            "the GitHub response could not be read ({e})"
        )
    })?;
    parse_latest(&text)
}

/// Перевірити оновлення (блокує до [`TIMEOUT`]; викликати не з потоку інтерфейсу).
pub fn check() -> Outcome {
    let Some(current) = Version::current() else {
        return Outcome::Failed(trf!(
            "версія збірки «{}» не X.Y.Z",
            "build version “{}” is not X.Y.Z",
            version::VERSION
        ));
    };
    match fetch() {
        Ok(latest) => compare(current, latest),
        Err(e) => Outcome::Failed(e),
    }
}

/// Стан вікна «Оновлення».
#[derive(Debug)]
pub enum Stage {
    /// Можна завантажити.
    Ready,
    Downloading(Arc<crate::install::Progress>),
    /// Встановлено: перезапустити цей файл.
    Installed(PathBuf),
    /// Образ диска відкрито (macOS).
    Opened,
    Failed(String),
}

/// Новіша версія і що з нею зараз.
#[derive(Debug)]
pub struct Offer {
    pub release: Release,
    pub stage: Stage,
}

/// Вибір у вікні «Оновлення».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WindowAction {
    Close,
    Install,
    Cancel,
    Restart,
}

/// Мегабайти з одним знаком.
fn mb(bytes: u64) -> String {
    format!("{:.1}", bytes as f64 / 1_048_576.0).replace('.', ",")
}

/// Вікно «Оновлення».
pub fn window(ctx: &egui::Context, offer: &Offer) -> Option<WindowAction> {
    let release = &offer.release;
    let mut out = None;
    let busy = matches!(offer.stage, Stage::Downloading(_));
    let mut open = true;
    let mut win = egui::Window::new(tr("Оновлення", "Update"))
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO);
    // Під час завантаження вікно закривається лише через «Скасувати».
    if !busy {
        win = win.open(&mut open);
    }
    win.show(ctx, |ui| {
        ui.set_max_width(460.0);
        ui.heading(trf!("Доступна версія {}", "Version {} is available", release.version));
        ui.weak(trf!("Встановлено {}", "Installed {}", version::VERSION));
        if !release.notes.is_empty() {
            ui.add_space(6.0);
            egui::ScrollArea::vertical()
                .max_height(200.0)
                .show(ui, |ui| ui.label(&release.notes));
        }
        ui.add_space(8.0);
        let package = release.package();
        match &offer.stage {
            Stage::Ready | Stage::Failed(_) => {
                if let Stage::Failed(e) = &offer.stage {
                    ui.colored_label(ui.visuals().error_fg_color, e);
                    ui.add_space(4.0);
                }
                ui.horizontal(|ui| {
                    if let Some(p) = package {
                        let text = match (&offer.stage, cfg!(target_os = "macos")) {
                            (Stage::Failed(_), _) => tr("Спробувати ще раз", "Try again"),
                            (_, true) => tr("Завантажити", "Download"),
                            (_, false) => tr("Завантажити й встановити", "Download and install"),
                        };
                        let hint = trf!(
                            "{} ({} МБ) з GitHub, перевірка суми SHA-256; {}", "{} ({} MB) from GitHub, SHA-256 check; {}",
                            p.name,
                            mb(p.size),
                            if cfg!(target_os = "macos") {
                                tr("потім відкриється образ диска", "then the disk image opens")
                            } else {
                                tr("потім — перезапуск HikView", "then HikView restarts")
                            }
                        );
                        if ui.button(text).on_hover_text(hint).clicked() {
                            out = Some(WindowAction::Install);
                        }
                    }
                    ui.hyperlink_to(tr("Сторінка релізу", "Release page"), &release.url)
                        .on_hover_text(&release.url);
                });
                if package.is_none() {
                    ui.weak(
                        tr("У релізі немає пакета для цієї системи — завантажте зі сторінки релізу", "The release has no package for this system — download from the release page"),
                    );
                }
            }
            Stage::Downloading(p) => {
                let done = p.done.load(Ordering::Relaxed);
                let total = p.total.load(Ordering::Relaxed);
                let fraction = if total > 0 {
                    (done as f32 / total as f32).min(1.0)
                } else {
                    0.0
                };
                ui.add(egui::ProgressBar::new(fraction).text(trf!(
                    "Завантаження: {} з {} МБ", "Downloading: {} of {} MB",
                    mb(done),
                    mb(total)
                )));
                if ui.button(tr("Скасувати", "Cancel")).clicked() {
                    out = Some(WindowAction::Cancel);
                }
            }
            Stage::Installed(_) => {
                ui.label(trf!(
                    "Версію {} встановлено. Вона запуститься після перезапуску HikView.", "Version {} is installed. It starts after HikView restarts.",
                    release.version
                ));
                ui.horizontal(|ui| {
                    if ui.button(tr("Перезапустити", "Restart")).clicked() {
                        out = Some(WindowAction::Restart);
                    }
                    if ui.button(tr("Пізніше", "Later")).clicked() {
                        out = Some(WindowAction::Close);
                    }
                });
            }
            Stage::Opened => {
                ui.label(
                    tr("Образ диска відкрито. Закрийте HikView, перетягніть HikView з образу в \
                     «Програми» із заміною і запустіть знову.", "The disk image is open. Quit HikView, drag HikView from the image to \
                     Applications, replacing the old one, and start it again."),
                );
                if ui.button(tr("Закрити", "Close")).clicked() {
                    out = Some(WindowAction::Close);
                }
            }
        }
    });
    if !open {
        out = Some(WindowAction::Close);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_parse_and_order() {
        assert_eq!(Version::parse("2.4.0"), Some(Version(2, 4, 0)));
        assert_eq!(Version::parse("v2.10.1"), Some(Version(2, 10, 1)));
        assert_eq!(Version::parse(" v3.0.0 "), Some(Version(3, 0, 0)));
        for bad in [
            "",
            "v",
            "2.4",
            "2.4.0.1",
            "2.4.0-rc1",
            "2..0",
            "v2.x.0",
            "+2.4.0",
        ] {
            assert_eq!(Version::parse(bad), None, "{bad}");
        }
        assert!(Version(2, 10, 0) > Version(2, 9, 9));
        assert!(Version(3, 0, 0) > Version(2, 99, 99));
        assert!(Version::current().is_some(), "версія з Cargo.toml — X.Y.Z");
    }

    fn json(tag: &str, body: &str, url: &str) -> String {
        serde_json::json!({
            "tag_name": tag,
            "name": "HikView",
            "body": body,
            "html_url": url,
            "assets": [
                {"name": "SHA256SUMS", "size": 10,
                 "browser_download_url": "https://github.com/a/b/releases/download/v2.5.0/SHA256SUMS"},
                {"name": "HikView-2.5.0-linux-x86_64.tar.gz", "size": 100,
                 "browser_download_url": "https://github.com/a/b/releases/download/v2.5.0/HikView-2.5.0-linux-x86_64.tar.gz"},
                {"name": "evil.zip", "size": 1, "browser_download_url": "https://example.com/evil.zip"},
            ],
        })
        .to_string()
    }

    #[test]
    fn parse_latest_reads_github_answer() {
        let r = parse_latest(&json(
            "v2.5.0",
            "Зміни:\r\nрядок",
            "https://github.com/andysu/hik-client/releases/tag/v2.5.0",
        ))
        .unwrap();
        assert_eq!(r.version, Version(2, 5, 0));
        assert_eq!(r.notes, "Зміни:\nрядок");
        assert!(r.url.ends_with("/v2.5.0"));
        // Файл не з github.com відкинуто.
        let names: Vec<_> = r.assets.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["SHA256SUMS", "HikView-2.5.0-linux-x86_64.tar.gz"]);
        assert_eq!(r.assets[1].size, 100);
        // Без опису.
        let r = parse_latest(
            r#"{"tag_name":"v2.5.0","body":null,"html_url":"https://github.com/a/b"}"#,
        )
        .unwrap();
        assert_eq!(r.notes, "");
    }

    #[test]
    fn parse_latest_rejects_bad_answers() {
        let url = "https://github.com/a/b";
        assert!(parse_latest("не json").is_err());
        assert!(parse_latest(r#"{"message":"Not Found"}"#).is_err());
        assert!(parse_latest(&json("nightly", "", url)).is_err());
        assert!(parse_latest(&json("v2.5.0", "", "https://example.com/x")).is_err());
        assert!(parse_latest(&json("v2.5.0", "", "javascript:alert(1)")).is_err());
    }

    #[test]
    fn long_notes_are_cut_on_char_boundary() {
        let body = "ї".repeat(NOTES_MAX + 10);
        let r = parse_latest(&json("v2.5.0", &body, "https://github.com/a/b")).unwrap();
        assert_eq!(r.notes.chars().count(), NOTES_MAX + 1);
        assert!(r.notes.ends_with('…'));
    }

    #[test]
    fn compare_versions() {
        let rel = |v| Release {
            version: v,
            notes: String::new(),
            url: String::new(),
            assets: Vec::new(),
        };
        let cur = Version(2, 4, 0);
        assert_eq!(
            compare(cur, rel(Version(2, 5, 0))),
            Outcome::Newer(rel(Version(2, 5, 0)))
        );
        assert_eq!(compare(cur, rel(cur)), Outcome::Current(cur));
        assert_eq!(compare(cur, rel(Version(2, 3, 9))), Outcome::Current(cur));
    }

    #[test]
    fn package_for_each_os() {
        let asset = |name: &str| Asset {
            name: name.into(),
            url: format!("https://github.com/a/b/releases/download/v2.5.0/{name}"),
            size: 1,
        };
        let mut r = Release {
            version: Version(2, 5, 0),
            notes: String::new(),
            url: String::new(),
            assets: [
                "SHA256SUMS",
                "HikView-2.5.0-universal.zip",
                "HikView-2.5.0-universal.dmg",
                "HikView-2.5.0-linux-x86_64.tar.gz",
                "HikView-2.5.0-windows-x64.zip",
                "HikView-2.4.0-windows-x64.zip",
            ]
            .map(asset)
            .to_vec(),
        };
        let name = |r: &Release, os, arch| r.package_for(os, arch).map(|a| a.name.clone());
        assert_eq!(
            name(&r, "macos", "x86_64").unwrap(),
            "HikView-2.5.0-universal.dmg"
        );
        assert_eq!(
            name(&r, "macos", "aarch64").unwrap(),
            "HikView-2.5.0-universal.dmg"
        );
        assert_eq!(
            name(&r, "linux", "x86_64").unwrap(),
            "HikView-2.5.0-linux-x86_64.tar.gz"
        );
        assert_eq!(
            name(&r, "windows", "x86_64").unwrap(),
            "HikView-2.5.0-windows-x64.zip"
        );
        assert_eq!(name(&r, "linux", "aarch64"), None);
        assert_eq!(name(&r, "freebsd", "x86_64"), None);
        assert_eq!(r.sums().unwrap().name, "SHA256SUMS");
        // Без universal — образ під процесор (arm64 — як `uname -m` на Mac).
        r.assets = ["HikView-2.5.0-arm64.dmg", "HikView-2.5.0-x86_64.dmg"]
            .map(asset)
            .to_vec();
        assert_eq!(
            name(&r, "macos", "aarch64").unwrap(),
            "HikView-2.5.0-arm64.dmg"
        );
        assert_eq!(
            name(&r, "macos", "x86_64").unwrap(),
            "HikView-2.5.0-x86_64.dmg"
        );
        assert_eq!(r.sums(), None);
    }

    #[test]
    fn sums_lookup() {
        let a = "a".repeat(64);
        let b = "B".repeat(64);
        let text = format!(
            "{a}  HikView-2.5.0-universal.dmg\n{b} *HikView-2.5.0-windows-x64.zip\n\
             1234  short.zip\n{a}  HikView-2.5.0-universal.dmg.extra\n"
        );
        assert_eq!(
            sum_of(&text, "HikView-2.5.0-universal.dmg"),
            Some(a.clone())
        );
        assert_eq!(
            sum_of(&text, "HikView-2.5.0-windows-x64.zip"),
            Some(b.to_ascii_lowercase())
        );
        assert_eq!(sum_of(&text, "short.zip"), None);
        assert_eq!(sum_of(&text, "HikView-2.5.0-linux-x86_64.tar.gz"), None);
        assert_eq!(sum_of("", "x"), None);
    }

    #[test]
    fn due_once_a_day() {
        let day = INTERVAL.as_secs();
        assert!(due(None, 1000));
        assert!(!due(Some(1000), 1000));
        assert!(!due(Some(1000), 1000 + day - 1));
        assert!(due(Some(1000), 1000 + day));
        // Годинник переведено назад.
        assert!(due(Some(1000 + day), 1000));
    }
}
