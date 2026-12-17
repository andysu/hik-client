//! Версія збірки (Фаза 13.1.3): номер з `Cargo.toml` робочого простору, коміт, його дата і
//! платформа з `build.rs`.

/// Номер версії, наприклад `2.0.0`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Короткий хеш коміту або «невідомо».
pub const COMMIT: &str = env!("HIKVIEW_COMMIT");
/// Дата коміту `YYYY-MM-DD` або «невідомо».
pub const COMMIT_DATE: &str = env!("HIKVIEW_COMMIT_DATE");
/// Платформа збірки, наприклад `x86_64-unknown-linux-gnu`.
pub const TARGET: &str = env!("HIKVIEW_TARGET");

/// Повний хеш коміту або порожньо.
pub const COMMIT_FULL: &str = env!("HIKVIEW_COMMIT_FULL");
/// Гілка, з якої зібрано, або порожньо (відокремлений HEAD).
pub const BRANCH: &str = env!("HIKVIEW_BRANCH");
/// Вебадреса репозиторію (з `origin`, без облікових даних — їх прибирає `build.rs`
/// до вбудовування) або порожньо.
const REPO_URL: &str = env!("HIKVIEW_REPO_URL");

/// Вебадреса репозиторію збірки, наприклад `https://github.com/user/repo`.
pub fn repo_url() -> Option<String> {
    (!REPO_URL.is_empty()).then(|| REPO_URL.to_string())
}

pub use crate::web_url::web_url;

/// Рядок версії: `HikView 2.0.0 (a710644, 2026-12-17, x86_64-unknown-linux-gnu)`.
pub fn describe(name: &str) -> String {
    format!("{name} {VERSION} ({COMMIT}, {COMMIT_DATE}, {TARGET})")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_url_from_remotes() {
        let want = Some("https://github.com/andysu/hik-client".to_string());
        for r in [
            "git@github.com:andysu/hik-client.git",
            "git@github.com:andysu/hik-client",
            "ssh://git@github.com:22/andysu/hik-client.git",
            "https://github.com/andysu/hik-client.git",
            "https://user:ghp_secret@github.com/andysu/hik-client.git",
            " https://github.com/andysu/hik-client/ ",
        ] {
            assert_eq!(web_url(r), want, "{r}");
        }
        assert_eq!(
            web_url("https://gitlab.example.com:8443/team/app.git").as_deref(),
            Some("https://gitlab.example.com:8443/team/app")
        );
        assert_eq!(
            web_url("http://gitea.local:3000/team/app.git").as_deref(),
            Some("http://gitea.local:3000/team/app")
        );
        // Облікові дані не вбудовуються у двійковий файл.
        assert!(!REPO_URL.contains('@'));
        for r in ["", "/srv/git/repo.git", "C:/repos/app", "file:///srv/repo"] {
            assert_eq!(web_url(r), None, "{r}");
        }
    }

    #[test]
    fn version_line() {
        assert!(VERSION.starts_with("2."));
        assert!(!COMMIT.is_empty() && !COMMIT_DATE.is_empty() && !TARGET.is_empty());
        let line = describe("HikView");
        assert!(line.starts_with("HikView 2."), "{line}");
        assert!(line.contains(TARGET) && line.contains(COMMIT));
    }
}
