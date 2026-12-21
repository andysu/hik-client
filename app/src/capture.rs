//! Збереження стоп-кадрів і фрагментів архіву: теки, назви файлів, запис у фоні.

use hikview_core::lang::tr;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use hikview_core::time::RecTime;

use crate::archive::RecFile;
use crate::timeline::Span;

/// Кліп — не довший за стільки мс (3 хв): по половині до і після позиції.
pub const CLIP_MS: i64 = 180_000;

/// Межі кліпу (мс, час реєстратора) у фрагменті запису `fragment` з позицією `pos`
/// (рішення користувача 2026-12-20, 7.3): фрагмент до [`CLIP_MS`] — цілком; довший —
/// [`CLIP_MS`] навколо позиції, а біля краю вікно зсувається всередину фрагмента. За межі
/// фрагмента кліп не виходить.
pub fn clip_window(fragment: Span, pos: i64) -> (i64, i64) {
    if fragment.end - fragment.start <= CLIP_MS {
        return (fragment.start, fragment.end);
    }
    let from = (pos - CLIP_MS / 2).clamp(fragment.start, fragment.end - CLIP_MS);
    (from, from + CLIP_MS)
}

/// Що завантажити для кліпу з позицією `pos`: файл запису і межі кліпу в ньому (мс від
/// початку файла). Фрагмент — запис на смузі (`records`), у якому стоїть позиція; межі —
/// [`clip_window`]. Файл — той, що найбільше покриває ці межі (пошук дає і довгі файли, і
/// короткі відрізки подій поверх них), за рівності — довший; межа файла посеред вікна
/// обрізає кліп (файли не склеюються). `None` — у цій точці запису немає.
pub fn clip_range<'a>(
    records: &[Span],
    files: &'a [RecFile],
    pos: i64,
) -> Option<(&'a RecFile, i64, i64)> {
    let fragment = *records.iter().find(|r| r.start <= pos && pos < r.end)?;
    let (from, to) = clip_window(fragment, pos);
    let cover = |f: &RecFile| f.end.min(to) - f.start.max(from);
    let f = files
        .iter()
        .filter(|f| cover(f) > 0)
        // Позиція може бути в розриві до 2 с між відрізками, злитими в один фрагмент.
        .max_by_key(|f| (f.start <= pos && pos < f.end, cover(f), f.end - f.start))?;
    let (from, to) = (from.max(f.start), to.min(f.end));
    Some((f, from - f.start, to - f.start))
}

/// Куди зберігати.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Стоп-кадри: «Зображення» користувача.
    Picture,
    /// Фрагменти відео: «Фільми» (macOS) чи «Відео».
    Video,
}

/// Тека збереження `<тека користувача>/HikView`.
pub fn dir(kind: Kind) -> Option<PathBuf> {
    dir_from(kind, |k| std::env::var_os(k), read_user_dirs)
}

/// [`dir`] з підставним оточенням і читанням `user-dirs.dirs` (для тестів).
pub fn dir_from(
    kind: Kind,
    env: impl Fn(&str) -> Option<OsString>,
    user_dirs: impl Fn(&Path) -> Option<String>,
) -> Option<PathBuf> {
    let nonempty = |k: &str| env(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let base = if cfg!(target_os = "macos") {
        nonempty("HOME")?.join(match kind {
            Kind::Picture => "Pictures",
            Kind::Video => "Movies",
        })
    } else if cfg!(windows) {
        nonempty("USERPROFILE")?.join(match kind {
            Kind::Picture => "Pictures",
            Kind::Video => "Videos",
        })
    } else {
        let home = nonempty("HOME")?;
        let config = nonempty("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config"));
        let key = match kind {
            Kind::Picture => "XDG_PICTURES_DIR",
            Kind::Video => "XDG_VIDEOS_DIR",
        };
        user_dirs(&config.join("user-dirs.dirs"))
            .and_then(|text| xdg_user_dir(&text, key, &home))
            .unwrap_or_else(|| {
                home.join(match kind {
                    Kind::Picture => "Pictures",
                    Kind::Video => "Videos",
                })
            })
    };
    Some(base.join("HikView"))
}

fn read_user_dirs(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

/// Значення `KEY="$HOME/…"` з `user-dirs.dirs` (формат xdg-user-dirs).
fn xdg_user_dir(text: &str, key: &str, home: &Path) -> Option<PathBuf> {
    let value = text.lines().find_map(|line| {
        let (k, v) = line.trim().split_once('=')?;
        (k == key).then(|| v.trim().trim_matches('"').to_string())
    })?;
    let path = match value.strip_prefix("$HOME") {
        Some(rest) => home.join(rest.trim_start_matches('/')),
        None if value.starts_with('/') => PathBuf::from(value),
        None => return None,
    };
    // Тека «Відео» = домашня тека означає, що її вимкнено.
    (path != home).then_some(path)
}

/// Частина назви файлу: без символів, заборонених у назвах на macOS, Linux і Windows.
fn clean(part: &str) -> String {
    let s: String = part
        .trim()
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let s = s.trim_matches(['.', ' ']).to_string();
    if s.is_empty() { "_".into() } else { s }
}

/// `<пристрій>_<камера>_<YYYY-MM-DD>_<HH-MM-SS>.<ext>`; без пристрою — без першої частини.
pub fn file_name(device: Option<&str>, camera: &str, at: RecTime, ext: &str) -> String {
    let t = at.isapi();
    let date = t.get(..10).unwrap_or_default();
    let time = t.get(11..19).unwrap_or_default().replace(':', "-");
    let mut parts: Vec<String> = device.map(clean).into_iter().collect();
    parts.push(clean(camera));
    parts.push(date.to_string());
    parts.push(time);
    format!("{}.{ext}", parts.join("_"))
}

/// Створити новий порожній файл без перезапису: `назва.ext`, `назва_2.ext`, `назва_3.ext`…
/// Файл створюється атомарно (`create_new`), тож два одночасні збереження не потраплять
/// в одну назву.
pub fn create_free(dir: &Path, name: &str) -> std::io::Result<(PathBuf, std::fs::File)> {
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    for n in 1..10_000 {
        let path = if n == 1 {
            dir.join(name)
        } else {
            dir.join(format!("{stem}_{n}.{ext}"))
        };
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other(tr(
        "забагато файлів з такою назвою",
        "too many files with this name",
    )))
}

/// Тимчасові файли збереження відео (`.<назва>.download`, `.<назва>.part.mp4`), що
/// лишилися після закриття застосунку посеред збереження.
pub fn remove_stale_parts(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let name = e.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') && (name.ends_with(".download") || name.ends_with(".part.mp4")) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Лише для тестів тек Linux і macOS.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn env<'a>(vars: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<OsString> + 'a {
        move |k| {
            vars.iter()
                .find(|(n, _)| *n == k)
                .map(|(_, v)| OsString::from(v))
        }
    }

    fn span(start: i64, end: i64) -> Span {
        Span { start, end }
    }

    const MIN: i64 = 60_000;

    #[test]
    fn clip_window_stays_in_fragment() {
        // Фрагмент до 3 хв — цілком, де б не стояла позиція.
        assert_eq!(clip_window(span(0, 2 * MIN), MIN), (0, 2 * MIN));
        assert_eq!(clip_window(span(0, 3 * MIN), 10), (0, 3 * MIN));
        // Довгий: ±1,5 хв від позиції посередині.
        assert_eq!(
            clip_window(span(0, 20 * MIN), 10 * MIN),
            (8 * MIN + 30_000, 11 * MIN + 30_000)
        );
        // Біля початку і кінця — зсув усередину, усе одно 3 хв.
        assert_eq!(clip_window(span(0, 20 * MIN), 30_000), (0, 3 * MIN));
        assert_eq!(
            clip_window(span(0, 20 * MIN), 20 * MIN - 1),
            (17 * MIN, 20 * MIN)
        );
    }

    #[test]
    fn clip_range_from_fragment_not_file() {
        let f = |start: i64, end: i64| RecFile {
            start,
            end,
            uri: format!("rtsp://h/{start}"),
        };
        // Два фрагменти подій у одному 15-хвилинному файлі: кліп не заходить у сусідній.
        let records = [span(MIN, 2 * MIN), span(2 * MIN + 30_000, 10 * MIN)];
        let files = [f(0, 15 * MIN), f(MIN, 2 * MIN)];
        let (file, from, to) = clip_range(&records, &files, MIN + 30_000).unwrap();
        assert_eq!((file.start, from, to), (0, MIN, 2 * MIN));
        // Позиція біля початку довгого фрагмента — вікно зсунуто вправо.
        let (file, from, to) = clip_range(&records, &files, 2 * MIN + 40_000).unwrap();
        assert_eq!(
            (file.start, from, to),
            (0, 2 * MIN + 30_000, 5 * MIN + 30_000)
        );
        // Межа файла посеред вікна обрізає кліп.
        let records = [span(0, 30 * MIN)];
        let files = [f(0, 15 * MIN), f(15 * MIN, 30 * MIN)];
        let (file, from, to) = clip_range(&records, &files, 15 * MIN - 10_000).unwrap();
        assert_eq!((file.start, from, to), (0, 13 * MIN + 20_000, 15 * MIN));
        // Позиція в розриві між злитими відрізками — файл поруч.
        let records = [span(0, 4 * MIN + 1_000)];
        let files = [f(0, 2 * MIN), f(2 * MIN + 1_000, 4 * MIN + 1_000)];
        let (_, from, to) = clip_range(&records, &files, 2 * MIN + 500).unwrap();
        assert_eq!(to - from, 89_500);
        // Поза фрагментами — нічого.
        assert!(clip_range(&records, &files, 31 * MIN).is_none());
    }

    #[test]
    fn names_are_safe_and_dated() {
        let at = RecTime::parse("2026-12-17T21:49:35").unwrap();
        assert_eq!(
            file_name(Some("off1"), "01", at, "jpg"),
            "off1_01_2026-12-17_21-49-35.jpg"
        );
        assert_eq!(
            file_name(Some(" a/b:c "), "Склад?", at, "mp4"),
            "a_b_c_Склад__2026-12-17_21-49-35.mp4"
        );
        assert_eq!(
            file_name(None, "..", at, "jpg"),
            "__2026-12-17_21-49-35.jpg"
        );
    }

    #[test]
    fn create_free_adds_number_and_stale_parts_go() {
        let dir = std::env::temp_dir().join(format!("hikview-capture-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.jpg"), b"x").unwrap();
        std::fs::write(dir.join("a_2.jpg"), b"x").unwrap();
        assert_eq!(create_free(&dir, "a.jpg").unwrap().0, dir.join("a_3.jpg"));
        assert_eq!(create_free(&dir, "a.jpg").unwrap().0, dir.join("a_4.jpg"));
        assert_eq!(create_free(&dir, "b.jpg").unwrap().0, dir.join("b.jpg"));
        assert_eq!(
            std::fs::read(dir.join("a.jpg")).unwrap(),
            b"x",
            "не перезаписано"
        );
        std::fs::write(dir.join(".c.mp4.download"), b"x").unwrap();
        std::fs::write(dir.join(".c.mp4.part.mp4"), b"x").unwrap();
        remove_stale_parts(&dir);
        assert!(!dir.join(".c.mp4.download").exists());
        assert!(!dir.join(".c.mp4.part.mp4").exists());
        assert!(dir.join("b.jpg").exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_dirs_follow_xdg_user_dirs() {
        let vars = [("HOME", "/home/u")];
        let dirs = |_: &Path| {
            Some(
                "# comment\nXDG_PICTURES_DIR=\"$HOME/Зображення\"\nXDG_VIDEOS_DIR=\"$HOME/\"\n"
                    .into(),
            )
        };
        assert_eq!(
            dir_from(Kind::Picture, env(&vars), dirs),
            Some(PathBuf::from("/home/u/Зображення/HikView"))
        );
        // Тека «Відео» вимкнена (= домашня): типова.
        assert_eq!(
            dir_from(Kind::Video, env(&vars), dirs),
            Some(PathBuf::from("/home/u/Videos/HikView"))
        );
        assert_eq!(
            dir_from(Kind::Picture, env(&vars), |_: &Path| None),
            Some(PathBuf::from("/home/u/Pictures/HikView"))
        );
        assert_eq!(dir_from(Kind::Picture, env(&[]), |_: &Path| None), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_dirs() {
        let vars = [("HOME", "/Users/u")];
        assert_eq!(
            dir_from(Kind::Video, env(&vars), |_: &Path| None),
            Some(PathBuf::from("/Users/u/Movies/HikView"))
        );
    }
}
