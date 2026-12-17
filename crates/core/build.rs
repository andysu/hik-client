//! Відомості про збірку для `hikview_core::version` (Фаза 13.1.3): короткий хеш коміту,
//! дата коміту (не дата збірки — збірки одного коміту однакові) і платформа. Без Git
//! (архів джерел) — «невідомо»; значення можна задати змінними `HIKVIEW_COMMIT` і
//! `HIKVIEW_COMMIT_DATE`.

use std::path::Path;
use std::process::Command;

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
    let target = std::env::var("TARGET").unwrap_or_default();
    println!("cargo:rustc-env=HIKVIEW_COMMIT={commit}");
    println!("cargo:rustc-env=HIKVIEW_COMMIT_DATE={date}");
    println!("cargo:rustc-env=HIKVIEW_TARGET={target}");
}
