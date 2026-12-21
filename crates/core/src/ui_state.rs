//! Стан вікна між запусками (Фаза 8.4): останній пристрій, вигляд кожного пристрою
//! (розкладка, порядок камер, камери без галки — 8.4.1), розмір і положення вікна. Файл `ui.toml` лежить поруч із файлом пристроїв.
//!
//! Це лише зручність: пошкоджений чи новіший файл не заважає запуску, застосунок
//! починає з типового стану і під час виходу перезаписує файл.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const FORMAT_VERSION: u32 = 1;
pub const FILE_NAME: &str = "ui.toml";

/// Найменший і найбільший збережений розмір вікна, логічні пікселі.
pub const MIN_SIZE: u32 = 320;
pub const MAX_SIZE: u32 = 16384;
/// Найбільша сторона квадратної сітки старого формату (`grid`, 4×4 = 16 плиток).
pub const MAX_GRID: u32 = 4;
/// Найбільше стовпців чи рядків у розкладці.
pub const MAX_SIDE: u32 = 8;

/// Розкладка сітки: «Авто» (усі відмічені камери на одній сторінці з найбільшою площею
/// відео) або сітка стовпці×рядки зі сторінками.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Layout {
    #[default]
    Auto,
    Grid {
        cols: u32,
        rows: u32,
    },
}

impl Layout {
    /// `auto` або `<стовпці>x<рядки>`, наприклад `4x3`; сторона — від 1 до [`MAX_SIDE`].
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        if s.eq_ignore_ascii_case("auto") {
            return Some(Self::Auto);
        }
        let (c, r) = s.split_once(['x', 'X', '×'])?;
        let side = |v: &str| {
            v.trim()
                .parse::<u32>()
                .ok()
                .filter(|n| (1..=MAX_SIDE).contains(n))
        };
        Some(Self::Grid {
            cols: side(c)?,
            rows: side(r)?,
        })
    }

    pub fn text(self) -> String {
        match self {
            Self::Auto => "auto".into(),
            Self::Grid { cols, rows } => format!("{cols}x{rows}"),
        }
    }
}

/// Вигляд пристрою: розкладка, порядок камер і камери без галки. Камери — за номером
/// каналу: нові канали стають у кінець з галкою, канали, яких уже немає, пропускаються.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceView {
    /// [`Layout::text`]: `auto` або, наприклад, `4x3`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Option<String>,
    /// Канали в порядку показу.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub order: Vec<u32>,
    /// Канали без галки: не показуються, потік не запускається.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub off: Vec<u32>,
}

impl DeviceView {
    /// Розкладка; невідома чи пошкоджена (ручне редагування) — `None`.
    pub fn layout(&self) -> Option<Layout> {
        self.layout.as_deref().and_then(Layout::parse)
    }
}

/// Тема інтерфейсу (Фаза 8.7.2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    /// Як у системі; змінюється разом із нею.
    #[default]
    System,
    Light,
    Dark,
}

impl Theme {
    pub const ALL: [Theme; 3] = [Theme::System, Theme::Light, Theme::Dark];

    pub fn label(self) -> &'static str {
        match self {
            Theme::System => crate::lang::tr("Як у системі", "System default"),
            Theme::Light => crate::lang::tr("Світла", "Light"),
            Theme::Dark => crate::lang::tr("Темна", "Dark"),
        }
    }

    fn is_system(&self) -> bool {
        *self == Theme::System
    }
}

/// Графічний рушій (Фаза 13.D.1): «Авто» — вибір wgpu; інший — лише він. Деякі
/// старі драйвери з Vulkan чи DirectX 12 у повноекранному режимі показують білий екран.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Graphics {
    #[default]
    Auto,
    Vulkan,
    Dx12,
    Metal,
    Gl,
}

impl Graphics {
    /// Варіанти для цієї ОС: «Авто» і рушії, які тут можуть бути. На Linux OpenGL
    /// через EGL з вікном Wayland не відкривається (перевірено 2026-12-21: «gl not
    /// compatible with provided surface»), на macOS лише Metal — там вибору немає.
    pub fn available() -> &'static [Graphics] {
        if cfg!(windows) {
            &[
                Graphics::Auto,
                Graphics::Dx12,
                Graphics::Vulkan,
                Graphics::Gl,
            ]
        } else if cfg!(target_os = "macos") {
            &[Graphics::Auto, Graphics::Metal]
        } else {
            &[Graphics::Auto, Graphics::Vulkan]
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Graphics::Auto => crate::lang::tr("Авто", "Auto"),
            Graphics::Vulkan => "Vulkan",
            Graphics::Dx12 => "DirectX 12",
            Graphics::Metal => "Metal",
            Graphics::Gl => "OpenGL",
        }
    }

    fn is_auto(&self) -> bool {
        *self == Graphics::Auto
    }
}

/// Перевірка оновлень під час запуску (Фаза 14.U.4): раз на добу або лише з меню.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateCheck {
    #[default]
    Auto,
    Off,
}

impl UpdateCheck {
    fn is_auto(&self) -> bool {
        *self == UpdateCheck::Auto
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UiState {
    #[serde(default)]
    pub version: u32,
    /// Ідентифікатор пристрою, відкритого останнім.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_device: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<WindowState>,
    /// Старий формат (до 8.4.1): сторона сітки пристрою N, 0 — усі камери. Лише читається;
    /// запис вигляду пристрою прибирає його звідси.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub grid: BTreeMap<String, u32>,
    /// Вигляд пристрою (ключ — ідентифікатор у нижньому регістрі).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub view: BTreeMap<String, DeviceView>,
    /// Тема; невідоме значення з новішої версії — як у системі.
    #[serde(
        default,
        skip_serializing_if = "Theme::is_system",
        deserialize_with = "theme_or_system"
    )]
    pub theme: Theme,
    /// Графічний рушій; діє з наступного запуску. Невідоме чи недоступне на цій ОС
    /// значення — «Авто».
    #[serde(
        default,
        skip_serializing_if = "Graphics::is_auto",
        deserialize_with = "graphics_or_auto"
    )]
    pub graphics: Graphics,
    /// Мова інтерфейсу (14.L); діє з наступного запуску. Невідоме значення — як у системі.
    #[serde(
        default,
        skip_serializing_if = "crate::lang::Language::is_system",
        deserialize_with = "crate::lang::language_or_system"
    )]
    pub language: crate::lang::Language,
    /// Перевіряти оновлення під час запуску; невідоме значення — так.
    #[serde(
        default,
        skip_serializing_if = "UpdateCheck::is_auto",
        deserialize_with = "update_check_or_auto"
    )]
    pub update_check: UpdateCheck,
    /// Остання перевірка оновлень, секунди Unix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_checked_at: Option<u64>,
}

fn update_check_or_auto<'de, D: serde::Deserializer<'de>>(d: D) -> Result<UpdateCheck, D::Error> {
    let value = toml::Value::deserialize(d)?;
    Ok(match value.as_str().unwrap_or_default() {
        "off" => UpdateCheck::Off,
        _ => UpdateCheck::Auto,
    })
}

fn graphics_or_auto<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Graphics, D::Error> {
    // Файл міг прийти з іншої ОС: рушій, якого тут немає, — «Авто».
    let value = toml::Value::deserialize(d)?;
    let g = match value.as_str().unwrap_or_default() {
        "vulkan" => Graphics::Vulkan,
        "dx12" => Graphics::Dx12,
        "metal" => Graphics::Metal,
        "gl" => Graphics::Gl,
        _ => Graphics::Auto,
    };
    Ok(if Graphics::available().contains(&g) {
        g
    } else {
        Graphics::Auto
    })
}

fn theme_or_system<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Theme, D::Error> {
    // Будь-яке значення: не рядок (`theme = 1`) не скидає решту файла.
    let value = toml::Value::deserialize(d)?;
    Ok(match value.as_str().unwrap_or_default() {
        "light" => Theme::Light,
        "dark" => Theme::Dark,
        _ => Theme::System,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowState {
    /// Внутрішній розмір, логічні пікселі.
    pub width: u32,
    pub height: u32,
    /// Положення зовнішньої рамки, фізичні пікселі (на Wayland невідоме).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<i32>,
    #[serde(default)]
    pub maximized: bool,
}

impl WindowState {
    /// Розмір у допустимих межах.
    pub fn clamped(mut self) -> Self {
        self.width = self.width.clamp(MIN_SIZE, MAX_SIZE);
        self.height = self.height.clamp(MIN_SIZE, MAX_SIZE);
        self
    }
}

impl UiState {
    /// Сітка пристрою: `Some(None)` — усі камери, `Some(Some(n))` — сторона n.
    /// Значення поза 0..=4 (ручне редагування) вважаються відсутніми.
    pub fn grid_of(&self, device: &str) -> Option<Option<u32>> {
        self.grid
            .get(&device.to_ascii_lowercase())
            .filter(|&&n| n <= MAX_GRID)
            .map(|&n| (n > 0).then_some(n))
    }

    /// Вигляд пристрою. Без запису нового формату — зі старої сторони сітки: 0 — «Авто»
    /// (раніше «усі камери на одній сторінці»), N — N×N.
    pub fn view_of(&self, device: &str) -> DeviceView {
        if let Some(v) = self.view.get(&device.to_ascii_lowercase()) {
            return v.clone();
        }
        let layout = self.grid_of(device).map(|side| match side {
            None => Layout::Auto,
            Some(n) => Layout::Grid { cols: n, rows: n },
        });
        DeviceView {
            layout: layout.map(Layout::text),
            ..Default::default()
        }
    }

    pub fn set_view(&mut self, device: &str, view: DeviceView) {
        let id = device.to_ascii_lowercase();
        self.grid.remove(&id);
        self.view.insert(id, view);
    }

    /// Прибрати згадки про пристрої, яких уже немає (`exists` — чи є пристрій у списку).
    pub fn retain_devices(&mut self, exists: impl Fn(&str) -> bool) {
        self.grid.retain(|id, _| exists(id));
        self.view.retain(|id, _| exists(id));
        if self.last_device.as_deref().is_some_and(|id| !exists(id)) {
            self.last_device = None;
        }
    }
}

/// Файл стану поруч із файлом пристроїв: для `devices.toml` — `ui.toml`, для іншого
/// файлу — `<назва>.ui.toml`, щоб різні списки в одному каталозі не ділили стан.
pub fn path_near(devices_file: &Path) -> PathBuf {
    let dir = devices_file.parent().unwrap_or(Path::new("."));
    match devices_file.file_name().and_then(|n| n.to_str()) {
        Some(crate::devices::FILE_NAME) | None => dir.join(FILE_NAME),
        Some(_) => {
            let stem = devices_file
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default();
            dir.join(format!("{stem}.{FILE_NAME}"))
        }
    }
}

/// Прочитати стан. Відсутній файл — типовий стан; помилка — з поясненням (стан теж типовий).
pub fn load(path: &Path) -> (UiState, Option<String>) {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (UiState::default(), None),
        Err(e) => return (UiState::default(), Some(format!("{}: {e}", path.display()))),
    };
    match toml::from_str::<UiState>(&text) {
        Ok(s) if s.version > FORMAT_VERSION => (
            UiState::default(),
            Some(format!(
                "{}: формат версії {} новіший за підтримуваний",
                path.display(),
                s.version
            )),
        ),
        Ok(mut s) => {
            s.window = s.window.map(WindowState::clamped);
            (s, None)
        }
        Err(e) => (
            UiState::default(),
            Some(format!("{}: {}", path.display(), e.to_string().trim())),
        ),
    }
}

pub fn save(path: &Path, state: &UiState) -> Result<(), String> {
    let mut out = state.clone();
    out.version = FORMAT_VERSION;
    let text = toml::to_string_pretty(&out).map_err(|e| e.to_string())?;
    crate::devices::write_atomic(path, "# Стан вікна HikView між запусками.\n", &text)
        .map_err(|(p, e)| format!("{}: {e}", p.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d =
            std::env::temp_dir().join(format!("hikview-ui-state-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn round_trip_and_missing_file() {
        let d = dir("rt");
        let p = d.join(FILE_NAME);
        assert_eq!(load(&p), (UiState::default(), None));
        let mut s = UiState {
            last_device: Some("d2".into()),
            window: Some(WindowState {
                width: 1280,
                height: 720,
                x: Some(-10),
                y: None,
                maximized: true,
            }),
            theme: Theme::Light,
            ..Default::default()
        };
        let view = DeviceView {
            layout: Some(Layout::Grid { cols: 4, rows: 3 }.text()),
            order: vec![3, 1, 2],
            off: vec![2],
        };
        s.set_view("D2", view.clone());
        s.set_view("d1", DeviceView::default());
        save(&p, &s).unwrap();
        let (back, err) = load(&p);
        assert_eq!(err, None);
        assert_eq!(back.version, FORMAT_VERSION);
        assert_eq!(back.last_device.as_deref(), Some("d2"));
        assert_eq!(back.window, s.window);
        assert_eq!(back.theme, Theme::Light);
        assert_eq!(back.view_of("d2"), view);
        assert_eq!(
            back.view_of("d2").layout(),
            Some(Layout::Grid { cols: 4, rows: 3 })
        );
        assert_eq!(back.view_of("D1"), DeviceView::default());
        assert_eq!(back.view_of("d3"), DeviceView::default());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn language_round_trip_and_fallback() {
        use crate::lang::Language;
        let mut s = UiState::default();
        assert!(!toml::to_string(&s).unwrap().contains("language"));
        for l in [Language::Uk, Language::En] {
            s.language = l;
            let back: UiState = toml::from_str(&toml::to_string(&s).unwrap()).unwrap();
            assert_eq!(back.language, l);
        }
        for bad in ["language = \"de\"", "language = 1"] {
            let back: UiState = toml::from_str(&format!("{bad}\ntheme = \"dark\"\n")).unwrap();
            assert_eq!(back.language, Language::System, "{bad}");
            assert_eq!(back.theme, Theme::Dark, "{bad}");
        }
    }

    #[test]
    fn graphics_round_trip_and_fallback() {
        let mut s = UiState::default();
        assert!(
            !toml::to_string(&s).unwrap().contains("graphics"),
            "«Авто» не пишеться"
        );
        let other = Graphics::available()[1];
        s.graphics = other;
        let text = toml::to_string(&s).unwrap();
        let back: UiState = toml::from_str(&text).unwrap();
        assert_eq!(back.graphics, other);
        // Невідоме значення, число чи рушій іншої ОС — «Авто», решта файла читається.
        for bad in ["graphics = \"warp\"", "graphics = 3"] {
            let s: UiState = toml::from_str(&format!("{bad}\ntheme = \"dark\"")).unwrap();
            assert_eq!(s.graphics, Graphics::Auto);
            assert_eq!(s.theme, Theme::Dark);
        }
        let foreign = if cfg!(target_os = "macos") {
            "gl"
        } else {
            "metal"
        };
        let s: UiState = toml::from_str(&format!("graphics = \"{foreign}\"")).unwrap();
        assert_eq!(s.graphics, Graphics::Auto);
    }

    #[test]
    fn update_check_default_round_trip_and_unknown() {
        let s: UiState = toml::from_str("").unwrap();
        assert_eq!(s.update_check, UpdateCheck::Auto);
        assert_eq!(s.update_checked_at, None);
        let text = toml::to_string(&s).unwrap();
        assert!(
            !text.contains("update"),
            "типові значення не пишуться: {text}"
        );
        let s = UiState {
            update_check: UpdateCheck::Off,
            update_checked_at: Some(1_766_300_000),
            ..Default::default()
        };
        let back: UiState = toml::from_str(&toml::to_string(&s).unwrap()).unwrap();
        assert_eq!(back, s);
        for bad in ["update_check = \"weekly\"", "update_check = 1"] {
            let s: UiState = toml::from_str(&format!("{bad}\ntheme = \"dark\"")).unwrap();
            assert_eq!(s.update_check, UpdateCheck::Auto);
            assert_eq!(s.theme, Theme::Dark);
        }
    }

    #[test]
    fn theme_default_and_unknown_value_are_system() {
        let s: UiState = toml::from_str("").unwrap();
        assert_eq!(s.theme, Theme::System);
        assert!(!toml::to_string(&s).unwrap().contains("theme"));
        let s: UiState = toml::from_str("theme = \"dark\"").unwrap();
        assert_eq!(s.theme, Theme::Dark);
        let s: UiState = toml::from_str("theme = \"sepia\"").unwrap();
        assert_eq!(s.theme, Theme::System);
        let s: UiState = toml::from_str("last_device = \"d1\"\ntheme = 1").unwrap();
        assert_eq!(
            (s.theme, s.last_device.as_deref()),
            (Theme::System, Some("d1"))
        );
    }

    #[test]
    fn bad_or_newer_file_gives_default_with_message() {
        let d = dir("bad");
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join(FILE_NAME);
        std::fs::write(&p, "last_device = [").unwrap();
        let (s, err) = load(&p);
        assert_eq!(s, UiState::default());
        assert!(err.is_some());
        std::fs::write(&p, "version = 9\n").unwrap();
        let (s, err) = load(&p);
        assert_eq!(s, UiState::default());
        assert!(err.unwrap().contains("версії 9"));
        // Невідомі поля (від новішої версії того самого формату) не заважають.
        std::fs::write(&p, "version = 1\nlast_device = \"d1\"\nfuture = 1\n").unwrap();
        assert_eq!(load(&p).0.last_device.as_deref(), Some("d1"));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn window_size_is_clamped_and_gone_devices_dropped() {
        let d = dir("clamp");
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join(FILE_NAME);
        std::fs::write(&p, "[window]\nwidth = 1\nheight = 99999\n").unwrap();
        let w = load(&p).0.window.unwrap();
        assert_eq!((w.width, w.height), (MIN_SIZE, MAX_SIZE));
        let mut s = UiState {
            last_device: Some("d1".into()),
            ..Default::default()
        };
        s.grid.insert("d1".into(), 2);
        s.grid.insert("d2".into(), 4);
        s.set_view("d3", DeviceView::default());
        s.set_view("d4", DeviceView::default());
        s.retain_devices(|id| id == "d2" || id == "d4");
        assert_eq!(s.last_device, None);
        assert_eq!(s.grid.len(), 1);
        assert_eq!(s.view.keys().collect::<Vec<_>>(), ["d4"]);
        assert_eq!(
            path_near(Path::new("/x/devices.toml")),
            Path::new("/x/ui.toml")
        );
        assert_eq!(
            path_near(Path::new("/x/test.toml")),
            Path::new("/x/test.ui.toml")
        );
        // Сітка поза межами (ручне редагування) не застосовується.
        s.grid.insert("d9".into(), 100_000);
        assert_eq!(s.grid_of("d9"), None);
        assert_eq!(s.grid_of("d2"), Some(Some(4)));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn layout_text_and_old_grid_format() {
        assert_eq!(Layout::parse("auto"), Some(Layout::Auto));
        assert_eq!(
            Layout::parse(" 5x4 "),
            Some(Layout::Grid { cols: 5, rows: 4 })
        );
        assert_eq!(
            Layout::parse("3×2"),
            Some(Layout::Grid { cols: 3, rows: 2 })
        );
        for bad in ["", "0x2", "9x1", "x", "4", "ax3"] {
            assert_eq!(Layout::parse(bad), None, "{bad}");
        }
        for l in [Layout::Auto, Layout::Grid { cols: 5, rows: 5 }] {
            assert_eq!(Layout::parse(&l.text()), Some(l));
        }
        // Старий ключ `grid`: 0 — «Авто», N — N×N; новий запис його прибирає.
        let d = dir("old");
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join(FILE_NAME);
        std::fs::write(&p, "version = 1\n[grid]\nd1 = 0\nd2 = 3\n").unwrap();
        let mut s = load(&p).0;
        assert_eq!(s.view_of("d1").layout(), Some(Layout::Auto));
        assert_eq!(
            s.view_of("D2").layout(),
            Some(Layout::Grid { cols: 3, rows: 3 })
        );
        assert_eq!(s.view_of("d2").order, Vec::<u32>::new());
        s.set_view("d2", DeviceView::default());
        assert!(!s.grid.contains_key("d2"));
        // Пошкоджена розкладка не застосовується, решта вигляду лишається.
        let v = DeviceView {
            layout: Some("99x99".into()),
            order: vec![1],
            off: vec![],
        };
        assert_eq!(v.layout(), None);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
