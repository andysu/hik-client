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

/// Рядок версії: `HikView 2.0.0 (a710644, 2026-12-17, x86_64-unknown-linux-gnu)`.
pub fn describe(name: &str) -> String {
    format!("{name} {VERSION} ({COMMIT}, {COMMIT_DATE}, {TARGET})")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_line() {
        assert!(VERSION.starts_with("2."));
        assert!(!COMMIT.is_empty() && !COMMIT_DATE.is_empty() && !TARGET.is_empty());
        let line = describe("HikView");
        assert!(line.starts_with("HikView 2."), "{line}");
        assert!(line.contains(TARGET) && line.contains(COMMIT));
    }
}
