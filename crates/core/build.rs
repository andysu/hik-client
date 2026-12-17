//! Відомості про збірку для `hikview_core::version` (Фаза 13.1.3, 8.7.4): хеш коміту
//! (короткий і повний), дата коміту (не дата збірки — збірки одного коміту однакові),
//! гілка, адреса репозиторію `origin` і платформа. Без Git
//! (архів джерел) — «невідомо»; значення можна задати змінними `HIKVIEW_COMMIT` і
//! `HIKVIEW_COMMIT_DATE`.

use std::path::Path;
use std::process::Command;

#[path = "src/web_url.rs"]
mod web_url;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?.trim().to_owned();
    (!s.is_empty()).then_some(s)
}

fn main() {
    println!("cargo:rerun-if-env-changed=HIKVIEW_COMMIT");
    println!("cargo:rerun-if-env-changed=HIKVIEW_COMMIT_DATE");
    println!("cargo:rerun-if-env-changed=HIKVIEW_COMMIT_FULL");
    println!("cargo:rerun-if-env-changed=HIKVIEW_BRANCH");
    println!("cargo:rerun-if-env-changed=HIKVIEW_REMOTE");
    // Перезапуск при новому коміті: HEAD, гілка, на яку він вказує, і упаковані посилання.
    // Лише файли, які існують: відсутній файл Cargo вважає зміною і перезапускав би
    // build.rs (і перекомпільовував увесь робочий простір) при кожній збірці. Якщо файл
    // гілки зникне (`git gc` пакує посилання), це теж зміна — і наступний запуск уже
    // стежитиме за `packed-refs`.
    let watch = |path: &Path| {
        if path.exists() {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    };
    if let Some(dir) = git(&["rev-parse", "--absolute-git-dir"]) {
        let dir = Path::new(&dir);
        watch(&dir.join("HEAD"));
        let common = git(&["rev-parse", "--path-format=absolute", "--git-common-dir"])
            .map_or_else(|| dir.to_path_buf(), Into::into);
        watch(&common.join("packed-refs"));
        if let Some(head) = git(&["symbolic-ref", "-q", "HEAD"]) {
            watch(&common.join(head));
        }
    }
    let commit = std::env::var("HIKVIEW_COMMIT")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| git(&["rev-parse", "--short=7", "HEAD"]))
        .unwrap_or_else(|| "невідомо".into());
    let date = std::env::var("HIKVIEW_COMMIT_DATE")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| git(&["log", "-1", "--format=%cs"]))
        .unwrap_or_else(|| "невідомо".into());
    let full = std::env::var("HIKVIEW_COMMIT_FULL")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| git(&["rev-parse", "HEAD"]))
        .unwrap_or_default();
    let branch = std::env::var("HIKVIEW_BRANCH")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| git(&["symbolic-ref", "-q", "--short", "HEAD"]))
        .unwrap_or_default();
    // Лише вебадреса: облікові дані з адреси `origin` (`https://user:token@…`) у двійковий
    // файл не потрапляють.
    let repo = std::env::var("HIKVIEW_REMOTE")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| git(&["remote", "get-url", "origin"]))
        .and_then(|r| web_url::web_url(&r))
        .unwrap_or_default();
    let target = std::env::var("TARGET").unwrap_or_default();
    println!("cargo:rustc-env=HIKVIEW_COMMIT={commit}");
    println!("cargo:rustc-env=HIKVIEW_COMMIT_DATE={date}");
    println!("cargo:rustc-env=HIKVIEW_TARGET={target}");
    println!("cargo:rustc-env=HIKVIEW_COMMIT_FULL={full}");
    println!("cargo:rustc-env=HIKVIEW_BRANCH={branch}");
    println!("cargo:rustc-env=HIKVIEW_REPO_URL={repo}");
}
