//! Журнал (Фаза 12.1): `tracing` з рівнями, вивід у термінал і у файл з ротацією.
//!
//! Рівень — змінна `HIKVIEW_LOG` (`error`, `warn`, `info`, `debug`, `trace`; типово
//! `info`). Файл — `hikview.log` у теці журналу ОС; коли він перевищує [`MAX_BYTES`],
//! стає `hikview.1.log`, старіші зсуваються, найстаріший понад [`KEEP`] видаляється.
//! Пароль в адресі (`rtsp://user:пароль@…`) замінюється на `***` перед записом —
//! і в терміналі, і у файлі.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::fmt::format::Writer;
use tracing_subscriber::fmt::time::FormatTime;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// Розмір файла журналу, після якого — ротація.
pub const MAX_BYTES: u64 = 5 * 1024 * 1024;
/// Скільки файлів журналу зберігати разом із поточним.
pub const KEEP: usize = 5;
const NAME: &str = "hikview";

/// Тека журналу ОС: `~/Library/Logs/HikView` (macOS), `$XDG_STATE_HOME/hikview` чи
/// `~/.local/state/hikview` (Linux), `%LOCALAPPDATA%\HikView\logs` (Windows).
pub fn dir() -> Option<PathBuf> {
    let env = |k: &str| {
        std::env::var_os(k)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if cfg!(target_os = "macos") {
        env("HOME").map(|h| h.join("Library/Logs/HikView"))
    } else if cfg!(windows) {
        env("LOCALAPPDATA").map(|d| d.join("HikView").join("logs"))
    } else {
        env("XDG_STATE_HOME")
            .or_else(|| env("HOME").map(|h| h.join(".local/state")))
            .map(|d| d.join("hikview"))
    }
}

/// Рівень з `HIKVIEW_LOG`.
fn level(value: Option<&str>) -> tracing::Level {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("error") => tracing::Level::ERROR,
        Some("warn" | "warning") => tracing::Level::WARN,
        Some("debug") => tracing::Level::DEBUG,
        Some("trace") => tracing::Level::TRACE,
        _ => tracing::Level::INFO,
    }
}

/// Увімкнути журнал. Повертає шлях до файла журналу (`None` — лише термінал: теки
/// немає чи її не створити).
pub fn init() -> Option<PathBuf> {
    let level = level(std::env::var("HIKVIEW_LOG").ok().as_deref());
    let file = dir().and_then(|d| Rotating::open(&d, NAME, MAX_BYTES, KEEP).ok());
    let path = file.as_ref().map(|f| f.path());
    let terminal = tracing_subscriber::fmt::layer()
        .with_writer(Scrubbed(io::stderr))
        .without_time()
        .with_target(false)
        .with_ansi(false);
    let file_layer = file.map(|f| {
        tracing_subscriber::fmt::layer()
            .with_writer(Scrubbed(Shared(Arc::new(Mutex::new(f)))))
            .with_timer(LocalTime)
            .with_target(false)
            .with_ansi(false)
    });
    let _ = tracing_subscriber::registry()
        .with(tracing_subscriber::filter::LevelFilter::from_level(level))
        .with(terminal)
        .with(file_layer)
        .try_init();
    let file = path.clone();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("без назви");
        let place = info
            .location()
            .map_or_else(String::new, |l| format!(" ({}:{})", l.file(), l.line()));
        let text = hikview_core::panic::message(info.payload());
        let trace = std::backtrace::Backtrace::force_capture();
        if name == "main" {
            let log = file
                .as_ref()
                .map_or_else(String::new, |f| format!("; журнал: {}", f.display()));
            tracing::error!(
                "аварійне завершення: паніка в головному потоці{place}: {text}{log}\n{trace}"
            );
        } else {
            // Воркер перехоплює паніку сам (hikview_core::panic::catch) і працює далі.
            tracing::error!("паніка в потоці «{name}»{place}: {text}\n{trace}");
        }
    }));
    path
}

/// Місцевий час з мілісекундами.
struct LocalTime;

impl FormatTime for LocalTime {
    fn format_time(&self, w: &mut Writer<'_>) -> std::fmt::Result {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default();
        let secs = now.as_secs() as i64;
        let t = hikview_core::time::RecTime::from_seconds(secs + crate::archive::utc_offset(secs));
        write!(
            w,
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
            t.year,
            t.month,
            t.day,
            t.hour,
            t.minute,
            t.second,
            now.subsec_millis()
        )
    }
}

/// Замінити паролі в адресах рядка: `схема://user:пароль@хост` → `схема://user:***@хост`.
pub fn scrub(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains("://") {
        return text.into();
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let head = at + 3;
        out.push_str(&rest[..head]);
        rest = &rest[head..];
        // Як `rtsp::mask_url`: ім'я користувача — до першого `/?#@:`; якщо за ним `:`, то
        // пароль — до останнього `@` у фрагменті до пробілу чи лапок (у незакодованому
        // паролі бувають `/ ? # @ '`). Пароль із пробілом не розпізнається: адреса з
        // пробілом недійсна і такою не формується.
        let user_end = rest
            .find(|c: char| matches!(c, '/' | '?' | '#' | '@' | ':') || c.is_whitespace())
            .unwrap_or(rest.len());
        let segment_end = rest
            .find(|c: char| c.is_whitespace() || c == '"' || c == '>' || c == '<')
            .unwrap_or(rest.len());
        let amp = (rest[user_end..].starts_with(':'))
            .then(|| rest[..segment_end].rfind('@'))
            .flatten()
            .filter(|&a| a > user_end);
        match amp {
            Some(amp) => {
                out.push_str(&rest[..user_end]);
                out.push_str(":***");
                rest = &rest[amp..];
            }
            None => {
                out.push_str(&rest[..user_end]);
                rest = &rest[user_end..];
            }
        }
    }
    out.push_str(rest);
    out.into()
}

/// Записувач, що прибирає паролі з кожного рядка журналу.
struct Scrubbed<M>(M);

struct ScrubWriter<W>(W);

impl<W: Write> Write for ScrubWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // `fmt` пише подію одним `write_all` відформатованого рядка.
        match std::str::from_utf8(buf) {
            Ok(text) => self.0.write_all(scrub(text).as_bytes())?,
            Err(_) => self.0.write_all(buf)?,
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

impl<'a, M: MakeWriter<'a>> MakeWriter<'a> for Scrubbed<M> {
    type Writer = ScrubWriter<M::Writer>;

    fn make_writer(&'a self) -> Self::Writer {
        ScrubWriter(self.0.make_writer())
    }
}

/// Файл з ротацією за розміром.
pub struct Rotating {
    dir: PathBuf,
    name: &'static str,
    max: u64,
    keep: usize,
    file: File,
    size: u64,
}

impl Rotating {
    pub fn open(dir: &Path, name: &'static str, max: u64, keep: usize) -> io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join(format!("{name}.log"));
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let size = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(Self {
            dir: dir.to_path_buf(),
            name,
            max,
            keep,
            file,
            size,
        })
    }

    pub fn path(&self) -> PathBuf {
        self.numbered(0)
    }

    fn numbered(&self, n: usize) -> PathBuf {
        if n == 0 {
            self.dir.join(format!("{}.log", self.name))
        } else {
            self.dir.join(format!("{}.{n}.log", self.name))
        }
    }

    fn rotate(&mut self) -> io::Result<()> {
        let _ = std::fs::remove_file(self.numbered(self.keep - 1));
        for n in (0..self.keep - 1).rev() {
            let _ = std::fs::rename(self.numbered(n), self.numbered(n + 1));
        }
        self.file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.numbered(0))?;
        self.size = 0;
        Ok(())
    }
}

impl Write for Rotating {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.size > 0 && self.size + buf.len() as u64 > self.max && self.rotate().is_err() {
            // Новий файл не відкрився (немає місця, прав): писати далі в старий дескриптор,
            // а наступну спробу — лише через `max` байтів, інакше кожен запис зсував би
            // і видаляв старі журнали.
            self.size = 0;
        }
        self.file.write_all(buf)?;
        self.size += buf.len() as u64;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

/// Спільний файл для потоків.
#[derive(Clone)]
struct Shared(Arc<Mutex<Rotating>>);

struct Locked(Arc<Mutex<Rotating>>);

impl Write for Locked {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // Отруєний м'ютекс (паніка під час запису) — пишемо далі: журнал важливіший.
        let mut f = self.0.lock().unwrap_or_else(|e| e.into_inner());
        f.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut f = self.0.lock().unwrap_or_else(|e| e.into_inner());
        f.flush()
    }
}

impl<'a> MakeWriter<'a> for Shared {
    type Writer = Locked;

    fn make_writer(&'a self) -> Self::Writer {
        Locked(self.0.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_are_scrubbed() {
        assert_eq!(
            scrub("відкрито rtsp://admin:S3cr:et@10.0.0.2:554/Streaming/Channels/101 за 1 с"),
            "відкрито rtsp://admin:***@10.0.0.2:554/Streaming/Channels/101 за 1 с"
        );
        assert_eq!(
            scrub("a http://u:p@h/x та rtsp://u2:p2@h2 кінець"),
            "a http://u:***@h/x та rtsp://u2:***@h2 кінець"
        );
        // Без пароля чи без адреси — як є.
        let plain = "rtsp://admin@10.0.0.2/Streaming/Channels/101 і http://h:80/x";
        assert_eq!(scrub(plain), plain);
        // Незакодовані `/ ? # @ '` у паролі (як у rtsp::mask_url).
        for (raw, masked) in [
            (
                "rtsp://admin:pa/ss@10.0.0.1:554/Streaming/Channels/101",
                "rtsp://admin:***@10.0.0.1:554/Streaming/Channels/101",
            ),
            ("x rtsp://admin:p'ss@h/x y", "x rtsp://admin:***@h/x y"),
            ("rtsp://a:p?q#r@s@h:554/1", "rtsp://a:***@h:554/1"),
            (
                "\"rtsp://a:b@h/1\" і rtsp://c:d@g/2",
                "\"rtsp://a:***@h/1\" і rtsp://c:***@g/2",
            ),
        ] {
            assert_eq!(scrub(raw), masked);
        }
        assert_eq!(scrub("просто текст: a@b"), "просто текст: a@b");
    }

    #[test]
    fn scrub_writer_masks_before_writing() {
        let mut out = Vec::new();
        ScrubWriter(&mut out)
            .write_all(b"rtsp://admin:pass@host/1\n")
            .unwrap();
        assert_eq!(out, b"rtsp://admin:***@host/1\n");
    }

    #[test]
    fn rotation_keeps_limited_files() {
        let dir = std::env::temp_dir().join(format!("hikview-log-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut r = Rotating::open(&dir, "t", 100, 3).unwrap();
        for i in 0..20 {
            writeln!(r, "рядок {i:02} {}", "x".repeat(30)).unwrap();
        }
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names, ["t.1.log", "t.2.log", "t.log"]);
        let last = std::fs::read_to_string(dir.join("t.log")).unwrap();
        assert!(last.contains("рядок 19"), "{last}");
        assert!(std::fs::metadata(dir.join("t.1.log")).unwrap().len() <= 100);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn level_from_env() {
        assert_eq!(level(None), tracing::Level::INFO);
        assert_eq!(level(Some("Debug")), tracing::Level::DEBUG);
        assert_eq!(level(Some("warning")), tracing::Level::WARN);
        assert_eq!(level(Some("???")), tracing::Level::INFO);
    }
}
