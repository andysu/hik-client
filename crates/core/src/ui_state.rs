//! Стан вікна між запусками (Фаза 8.4): останній пристрій, сітка кожного пристрою,
//! розмір і положення вікна. Файл `ui.toml` лежить поруч із файлом пристроїв.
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
/// Найбільша сторона сітки (4×4 = 16 плиток).
pub const MAX_GRID: u32 = 4;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UiState {
    #[serde(default)]
    pub version: u32,
    /// Ідентифікатор пристрою, відкритого останнім.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_device: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<WindowState>,
    /// Сітка пристрою (ключ — ідентифікатор у нижньому регістрі): сторона N, 0 — усі камери.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub grid: BTreeMap<String, u32>,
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

    pub fn set_grid(&mut self, device: &str, layout: Option<u32>) {
        self.grid
            .insert(device.to_ascii_lowercase(), layout.unwrap_or(0));
    }

    /// Прибрати згадки про пристрої, яких уже немає (`exists` — чи є пристрій у списку).
    pub fn retain_devices(&mut self, exists: impl Fn(&str) -> bool) {
        self.grid.retain(|id, _| exists(id));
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
            ..Default::default()
        };
        s.set_grid("D2", Some(3));
        s.set_grid("d1", None);
        save(&p, &s).unwrap();
        let (back, err) = load(&p);
        assert_eq!(err, None);
        assert_eq!(back.version, FORMAT_VERSION);
        assert_eq!(back.last_device.as_deref(), Some("d2"));
        assert_eq!(back.window, s.window);
        assert_eq!(back.grid_of("d2"), Some(Some(3)));
        assert_eq!(back.grid_of("D1"), Some(None));
        assert_eq!(back.grid_of("d3"), None);
        std::fs::remove_dir_all(&d).unwrap();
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
        s.set_grid("d1", Some(2));
        s.set_grid("d2", Some(4));
        s.retain_devices(|id| id == "d2");
        assert_eq!(s.last_device, None);
        assert_eq!(s.grid.len(), 1);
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
}
