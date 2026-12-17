//! Адреса Git → вебадреса репозиторію (Фаза 8.7.4). Окремий файл без залежностей:
//! його підключає і `build.rs` (`#[path]`), щоб облікові дані з адреси `origin` не
//! потрапили у двійковий файл.

/// Адреса Git → вебадреса: `git@host:user/repo.git`, `ssh://git@host/user/repo`,
/// `https://user:token@host/user/repo.git` → `https://host/user/repo` (`http://` лишається). Облікові дані
/// й порт SSH прибираються; локальні шляхи — `None`.
pub fn web_url(remote: &str) -> Option<String> {
    let r = remote.trim();
    let scheme = if r.starts_with("http://") {
        "http"
    } else {
        "https"
    };
    let (host, path) = if let Some(rest) = r
        .strip_prefix("https://")
        .or_else(|| r.strip_prefix("http://"))
        .or_else(|| r.strip_prefix("ssh://"))
        .or_else(|| r.strip_prefix("git://"))
    {
        let (authority, path) = rest.split_once('/')?;
        let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        // Порт лише для SSH і git: у вебадресі він інший.
        let host = if r.starts_with("ssh://") || r.starts_with("git://") {
            host.split_once(':').map_or(host, |(h, _)| h)
        } else {
            host
        };
        (host, path)
    } else {
        // scp-подібна: `[user@]host:path`.
        let (authority, path) = r.split_once(':')?;
        // Інші схеми (`file://`), шляхи і диски Windows (`C:/…`) — не вебадреса.
        if r.contains("://") || authority.contains('/') || authority.len() == 1 {
            return None;
        }
        (
            authority.rsplit_once('@').map_or(authority, |(_, h)| h),
            path,
        )
    };
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    if host.is_empty() || path.is_empty() {
        return None;
    }
    Some(format!("{scheme}://{host}/{path}"))
}
