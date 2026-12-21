//! Перевірка оновлень (Фаза 14.U.4): останній реліз HikView на GitHub.
//!
//! Запит — `GET https://api.github.com/repos/<REPO>/releases/latest` без даних користувача
//! (у заголовку `User-Agent` лише назва й версія програми). Під час запуску — не частіше
//! разу на добу (галка «Перевіряти автоматично» в меню, `update_check` в `ui.toml`), з
//! меню — будь-коли.

use std::fmt;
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
}

/// Розібрати відповідь `releases/latest`.
pub fn parse_latest(json: &str) -> Result<Release, String> {
    let latest: Latest =
        serde_json::from_str(json).map_err(|e| format!("незрозуміла відповідь GitHub: {e}"))?;
    let version = Version::parse(&latest.tag_name)
        .ok_or_else(|| format!("тег релізу «{}» не має вигляду vX.Y.Z", latest.tag_name))?;
    // Відкривається в переглядачі — лише сторінка на github.com.
    if !latest.html_url.starts_with("https://github.com/") {
        return Err("адреса релізу не на github.com".into());
    }
    let mut notes = latest.body.unwrap_or_default().replace("\r\n", "\n");
    if let Some((cut, _)) = notes.char_indices().nth(NOTES_MAX) {
        notes.truncate(cut);
        notes.push('…');
    }
    Ok(Release {
        version,
        notes: notes.trim().to_string(),
        url: latest.html_url,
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
        .map_err(|e| format!("немає зв'язку з GitHub ({e})"))?;
    match resp.status().as_u16() {
        200 => {}
        404 => return Err("на GitHub ще немає релізів".into()),
        403 | 429 => return Err("GitHub тимчасово обмежив запити, спробуйте пізніше".into()),
        s => return Err(format!("GitHub відповів кодом {s}")),
    }
    let text = resp
        .text()
        .map_err(|e| format!("відповідь GitHub не прочитано ({e})"))?;
    parse_latest(&text)
}

/// Перевірити оновлення (блокує до [`TIMEOUT`]; викликати не з потоку інтерфейсу).
pub fn check() -> Outcome {
    let Some(current) = Version::current() else {
        return Outcome::Failed(format!("версія збірки «{}» не X.Y.Z", version::VERSION));
    };
    match fetch() {
        Ok(latest) => compare(current, latest),
        Err(e) => Outcome::Failed(e),
    }
}

/// Вікно «Оновлення»; `false` — закрито.
pub fn window(ctx: &egui::Context, release: &Release) -> bool {
    let mut open = true;
    let mut close = false;
    egui::Window::new("Оновлення")
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .open(&mut open)
        .show(ctx, |ui| {
            ui.set_max_width(460.0);
            ui.heading(format!("Доступна версія {}", release.version));
            ui.weak(format!("Встановлено {}", version::VERSION));
            if !release.notes.is_empty() {
                ui.add_space(6.0);
                egui::ScrollArea::vertical()
                    .max_height(240.0)
                    .show(ui, |ui| ui.label(&release.notes));
            }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                ui.hyperlink_to("Сторінка релізу", &release.url)
                    .on_hover_text(&release.url);
                if ui.button("Закрити").clicked() {
                    close = true;
                }
            });
        });
    open && !close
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
            "assets": [{"name": "SHA256SUMS", "size": 10}],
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
