//! Меню, тема, іконка за темою і вікно «Про HikView» (Фаза 8.7).

use hikview_core::lang::{Lang, Language, tr};
use hikview_core::ui_state::{Graphics, Theme};
use hikview_core::version;

/// Вибір у меню.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MenuAction {
    SetTheme(Theme),
    /// Графічний рушій (13.D.1), з наступного запуску.
    SetGraphics(Graphics),
    About,
    /// Скопіювати діагностику (Фаза 12.6).
    Diagnose,
    /// Перевірити оновлення зараз (14.U.4).
    CheckUpdates,
    /// Перевіряти оновлення під час запуску (14.U.4).
    SetUpdateAuto(bool),
    /// Мова інтерфейсу (14.L), з наступного запуску.
    SetLanguage(Language),
}

/// Поточні значення для меню: тема, графіка в налаштуваннях і графіка цього запуску,
/// автоматична перевірка оновлень.
#[derive(Debug, Clone, Copy, Default)]
pub struct Choice {
    pub theme: Theme,
    pub graphics: Graphics,
    pub graphics_running: Graphics,
    /// Галка «Перевіряти автоматично»; `None` — не показувати (запуск без списку пристроїв).
    pub update_auto: Option<bool>,
    /// Мова в налаштуваннях (`None` — не показувати: запуск без списку пристроїв, вибір
    /// нікуди не зберігається) і мова цього запуску.
    pub language: Option<Language>,
    pub lang_running: Lang,
}

/// Кнопка меню: тема, графіка, діагностика і «Про HikView».
pub fn menu_button(ui: &mut egui::Ui, choice: Choice) -> Option<MenuAction> {
    let mut out = None;
    // Значок зі шрифту Phosphor (8.9); пункти меню — текстом.
    let icon = egui::RichText::new(crate::icons::ph::LIST)
        .size(crate::icons::SIZE)
        .color(crate::icons::Tone::Nav.color(ui.visuals().dark_mode));
    ui.menu_button(icon, |ui| {
        if let Some(a) = menu_items(ui, choice) {
            out = Some(a);
            ui.close();
        }
    })
    .response
    .on_hover_text(tr(
        "Меню: тема, мова, оновлення, діагностика, про програму",
        "Menu: theme, language, updates, diagnostics, about",
    ));
    out
}

/// Пункти меню (тема, оновлення, діагностика, про програму): і в кнопці «Меню», і внизу
/// контекстного меню плитки (8.10).
pub fn menu_items(ui: &mut egui::Ui, choice: Choice) -> Option<MenuAction> {
    let mut out = None;
    ui.label(egui::RichText::new(tr("Тема", "Theme")).strong());
    for t in Theme::ALL {
        if ui.radio(choice.theme == t, t.label()).clicked() {
            out = Some(MenuAction::SetTheme(t));
        }
    }
    // Вибір лише на Windows; на Linux і macOS — один рушій.
    if Graphics::available().len() > 2 {
        ui.separator();
        ui.label(egui::RichText::new(tr("Графіка", "Graphics")).strong())
            .on_hover_text(tr(
                "Рушій виводу на екран; діє після перезапуску. Якщо повний екран білий \
                 чи вікно не малюється — спробуйте OpenGL",
                "Rendering backend; takes effect after a restart. If full screen is white \
                 or the window does not draw, try OpenGL",
            ));
        for &g in Graphics::available() {
            if ui.radio(choice.graphics == g, g.label()).clicked() {
                out = Some(MenuAction::SetGraphics(g));
            }
        }
        if choice.graphics != choice.graphics_running {
            after_restart(ui);
        }
    }
    if let Some(language) = choice.language {
        ui.separator();
        // Заголовок обома мовами: пункт має знайти той, хто не читає поточної.
        ui.label(egui::RichText::new("Мова / Language").strong());
        for l in Language::ALL {
            if ui.radio(language == l, l.label()).clicked() {
                out = Some(MenuAction::SetLanguage(l));
            }
        }
        if language.resolve(crate::locale::system_language().as_deref()) != choice.lang_running {
            after_restart(ui);
        }
    }
    ui.separator();
    if ui
        .button(tr("Перевірити оновлення", "Check for updates"))
        .on_hover_text(tr(
            "Запитати на GitHub останній реліз HikView",
            "Ask GitHub for the latest HikView release",
        ))
        .clicked()
    {
        out = Some(MenuAction::CheckUpdates);
    }
    if let Some(mut auto) = choice.update_auto
        && ui
            .checkbox(
                &mut auto,
                tr("Перевіряти автоматично", "Check automatically"),
            )
            .on_hover_text(tr(
                "Раз на добу під час запуску. На GitHub іде лише запит останнього релізу — \
             без даних про вас, ваші пристрої й камери",
                "Once a day at startup. Only a request for the latest release goes to \
             GitHub — no data about you, your devices or cameras",
            ))
            .changed()
    {
        out = Some(MenuAction::SetUpdateAuto(auto));
    }
    ui.separator();
    if ui
        .button(tr("Діагностика", "Diagnostics"))
        .on_hover_text(tr(
            "Скопіювати в буфер обміну відомості про систему, GPU і FFmpeg — для звіту про помилку",
            "Copy system, GPU and FFmpeg details to the clipboard — for a bug report",
        ))
        .clicked()
    {
        out = Some(MenuAction::Diagnose);
    }
    if ui.button(tr("Про HikView", "About HikView")).clicked() {
        out = Some(MenuAction::About);
    }
    out
}

/// Примітка під вибором, що діє лише після перезапуску.
fn after_restart(ui: &mut egui::Ui) {
    ui.label(
        egui::RichText::new(tr("Діє після перезапуску", "Takes effect after a restart"))
            .small()
            .color(ui.visuals().weak_text_color()),
    );
}

/// Кольори теми: як у `egui`, але другорядний текст, помилки й посилання — не нижче
/// 4,5:1 на фоні панелей і вікон (у типових `egui` вони 2,3–3,8:1).
pub fn visuals(dark: bool) -> egui::Visuals {
    let mut v = if dark {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };
    if dark {
        v.weak_text_color = Some(egui::Color32::from_gray(160));
        v.error_fg_color = egui::Color32::from_rgb(255, 120, 120);
    } else {
        v.weak_text_color = Some(egui::Color32::from_gray(95));
        v.error_fg_color = egui::Color32::from_rgb(185, 25, 25);
        v.hyperlink_color = egui::Color32::from_rgb(0, 90, 190);
    }
    v
}

/// Поставити кольори обох тем у контекст `egui`.
pub fn install_visuals(ctx: &egui::Context) {
    ctx.set_visuals_of(egui::Theme::Dark, visuals(true));
    ctx.set_visuals_of(egui::Theme::Light, visuals(false));
}

/// Системна тема на Linux (Фаза 8.7.2): winit її там не повідомляє (X11 — завжди `None`,
/// Wayland — лише власна тема рамок), тож береться з GNOME:
/// `gsettings get|monitor org.gnome.desktop.interface color-scheme`. Значення:
/// `'prefer-dark'` — темна, `'default'` і `'prefer-light'` — світла.
#[cfg(any(test, all(unix, not(target_os = "macos"))))]
pub fn parse_color_scheme(line: &str) -> Option<bool> {
    let value = line.rsplit(':').next()?.trim().trim_matches('\'');
    match value {
        "prefer-dark" => Some(true),
        "default" | "prefer-light" => Some(false),
        _ => None,
    }
}

/// Стежити за системною темою Linux: одразу поточна, далі кожна зміна (`on_change(темна)`).
/// Без `gsettings` (не GNOME) — нічого: тема лишається темною. Викликати з головного
/// потоку: `gsettings monitor` завершується разом із ним (`PR_SET_PDEATHSIG`).
#[cfg(all(unix, not(target_os = "macos")))]
pub fn watch_linux_theme(on_change: impl Fn(bool) + Send + 'static) {
    use std::io::BufRead;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};
    const SCHEMA: [&str; 2] = ["org.gnome.desktop.interface", "color-scheme"];
    let Ok(now) = Command::new("gsettings").arg("get").args(SCHEMA).output() else {
        return;
    };
    if let Some(dark) = parse_color_scheme(&String::from_utf8_lossy(&now.stdout)) {
        on_change(dark);
    }
    let mut cmd = Command::new("gsettings");
    cmd.arg("monitor")
        .args(SCHEMA)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // SAFETY: між fork і exec викликається лише async-signal-safe `prctl`.
    unsafe {
        cmd.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    let Ok(mut child) = cmd.spawn() else {
        return;
    };
    let Some(out) = child.stdout.take() else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("hikview-theme".into())
        .spawn(move || {
            for line in std::io::BufReader::new(out).lines() {
                let Ok(line) = line else { break };
                if let Some(dark) = parse_color_scheme(&line) {
                    on_change(dark);
                }
            }
            let _ = child.wait();
        });
}

#[cfg(not(all(unix, not(target_os = "macos"))))]
pub fn watch_linux_theme(_on_change: impl Fn(bool) + Send + 'static) {}

/// Чи темна тема з урахуванням системної; системна невідома — темна.
pub fn is_dark(theme: Theme, system: Option<winit::window::Theme>) -> bool {
    match theme {
        Theme::Light => false,
        Theme::Dark => true,
        Theme::System => system != Some(winit::window::Theme::Light),
    }
}

/// 64×64 RGBA з `packaging/icon/png/<тема>/64x64.png`
/// (`magick 64x64.png -depth 8 RGBA:window-<тема>.rgba`).
const WINDOW_DARK: &[u8] = include_bytes!("../../packaging/icon/window-dark.rgba");
const WINDOW_LIGHT: &[u8] = include_bytes!("../../packaging/icon/window-light.rgba");
const WINDOW_SIZE: u32 = 64;

fn window_rgba(dark: bool) -> &'static [u8] {
    if dark { WINDOW_DARK } else { WINDOW_LIGHT }
}

/// Іконка вікна і панелі задач (Linux, Windows; на macOS winit її не ставить).
pub fn window_icon(dark: bool) -> Option<winit::window::Icon> {
    winit::window::Icon::from_rgba(window_rgba(dark).to_vec(), WINDOW_SIZE, WINDOW_SIZE).ok()
}

/// Іконка в Dock за темою (macOS): пакет містить темну, під час роботи — за темою.
#[cfg(target_os = "macos")]
pub fn set_dock_icon(dark: bool) {
    use objc2::{AnyThread, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSImage};
    use objc2_foundation::NSData;
    const DARK: &[u8] = include_bytes!("../../packaging/icon/png/dark/512x512.png");
    const LIGHT: &[u8] = include_bytes!("../../packaging/icon/png/light/512x512.png");
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let data = NSData::with_bytes(if dark { DARK } else { LIGHT });
    let Some(image) = NSImage::initWithData(NSImage::alloc(), &data) else {
        return;
    };
    // SAFETY: головний потік (перевірено `MainThreadMarker`), зображення живе, доки його
    // тримає NSApplication.
    unsafe { NSApplication::sharedApplication(mtm).setApplicationIconImage(Some(&image)) };
}

#[cfg(not(target_os = "macos"))]
pub fn set_dock_icon(_dark: bool) {}

/// Відомості для «Про HikView» і для «Копіювати».
pub fn about_lines() -> Vec<(&'static str, String)> {
    let or_unknown = |s: &str| {
        if s.is_empty() {
            tr("невідомо", "unknown").to_string()
        } else {
            s.to_string()
        }
    };
    let mut lines = vec![
        (tr("Версія", "Version"), version::VERSION.to_string()),
        (tr("Коміт", "Commit"), or_unknown(version::COMMIT_FULL)),
        (
            tr("Дата коміту", "Commit date"),
            version::COMMIT_DATE.to_string(),
        ),
        (tr("Гілка", "Branch"), or_unknown(version::BRANCH)),
        (tr("Платформа", "Platform"), version::TARGET.to_string()),
        ("FFmpeg", hikview_stream::ffmpeg_version()),
        (
            tr("Ліцензія", "License"),
            tr(
                "MIT; FFmpeg — LGPL 2.1 (окремими бібліотеками)",
                "MIT; FFmpeg — LGPL 2.1 (as separate libraries)",
            )
            .to_string(),
        ),
    ];
    if let Some(repo) = version::repo_url() {
        lines.push((repo_label(), repo));
    }
    lines
}

/// Назва рядка з репозиторієм: у таблиці його не показують, бо він є посиланням.
fn repo_label() -> &'static str {
    tr("Репозиторій", "Repository")
}

/// Посилання вікна «Про HikView»: репозиторій, коміт, історія гілки.
pub fn about_links() -> Vec<(&'static str, String)> {
    let Some(repo) = version::repo_url() else {
        return Vec::new();
    };
    let mut links = vec![(repo_label(), repo.clone())];
    if !version::COMMIT_FULL.is_empty() {
        links.push((
            tr("Коміт", "Commit"),
            format!("{repo}/commit/{}", version::COMMIT_FULL),
        ));
    }
    if !version::BRANCH.is_empty() {
        links.push((
            tr("Історія змін", "Change history"),
            format!("{repo}/commits/{}", version::BRANCH),
        ));
    }
    links
}

/// Текст для буфера обміну.
pub fn about_text() -> String {
    let mut text = String::from("HikView\n");
    for (k, v) in about_lines() {
        text.push_str(&format!("{k}: {v}\n"));
    }
    text
}

/// Вікно «Про HikView»; `false` — закрито.
pub fn about_window(ctx: &egui::Context, icon: &egui::TextureHandle) -> bool {
    let mut open = true;
    egui::Window::new(tr("Про HikView", "About HikView"))
        .collapsible(false)
        .resizable(false)
        .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
        .open(&mut open)
        .show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.image((icon.id(), egui::vec2(64.0, 64.0)));
                ui.vertical(|ui| {
                    ui.heading("HikView");
                    ui.label(tr(
                        "Клієнт для реєстраторів Hikvision",
                        "Client for Hikvision recorders",
                    ));
                });
            });
            ui.add_space(8.0);
            egui::Grid::new("about")
                .num_columns(2)
                .spacing([12.0, 4.0])
                .show(ui, |ui| {
                    for (k, v) in about_lines() {
                        if k == repo_label() {
                            continue;
                        }
                        ui.weak(k);
                        ui.label(v);
                        ui.end_row();
                    }
                });
            let links = about_links();
            if !links.is_empty() {
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    for (text, url) in links {
                        ui.hyperlink_to(text, url.clone()).on_hover_text(url);
                    }
                });
            }
            ui.add_space(8.0);
            if crate::icons::button(
                ui,
                crate::icons::ph::COPY,
                crate::icons::Tone::Nav,
                tr(
                    "Копіювати: усі ці дані одним текстом — наприклад, для звіту про помилку",
                    "Copy: all of this as one text — for example, for a bug report",
                ),
            )
            .clicked()
            {
                ui.ctx().copy_text(about_text());
            }
        });
    open
}

/// Текстура іконки для вікна «Про HikView».
pub fn icon_texture(ctx: &egui::Context, dark: bool) -> egui::TextureHandle {
    let size = WINDOW_SIZE as usize;
    let image = egui::ColorImage::from_rgba_unmultiplied([size, size], window_rgba(dark));
    ctx.load_texture("hikview-icon", image, egui::TextureOptions::LINEAR)
}

/// Команди `egui`, які без можливостей `links` і `clipboard` egui-winit не виконує:
/// посилання відкриваються системним переглядачем, текст іде в буфер обміну системною
/// утилітою. Решта команд повертається.
pub fn take_os_commands(commands: &mut Vec<egui::OutputCommand>) {
    commands.retain(|c| match c {
        egui::OutputCommand::OpenUrl(open) => {
            open_url(&open.url);
            false
        }
        egui::OutputCommand::CopyText(text) => {
            copy_text(text);
            false
        }
        _ => true,
    });
}

/// Відкрити вебадресу (лише `https://` і `http://`) у переглядачі за замовчуванням.
fn open_url(url: &str) {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        tracing::warn!("посилання не відкрито: не вебадреса");
        return;
    }
    let mut cmd = if cfg!(target_os = "macos") {
        std::process::Command::new("open")
    } else if cfg!(windows) {
        let mut c = std::process::Command::new("rundll32");
        c.arg("url.dll,FileProtocolHandler");
        c
    } else {
        std::process::Command::new("xdg-open")
    };
    match cmd.arg(url).spawn() {
        // Дочекатися поза потоком інтерфейсу, щоб не лишати процес-зомбі.
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => tracing::warn!("посилання не відкрито: {e}"),
    }
}

/// Текст у буфер обміну: `pbcopy` (macOS), `wl-copy`, `xclip` чи `xsel` (Linux),
/// PowerShell `Set-Clipboard` (Windows).
fn copy_text(text: &str) {
    use std::io::Write;
    use std::process::{Command, Stdio};
    let candidates: Vec<Command> = if cfg!(target_os = "macos") {
        let mut c = Command::new("pbcopy");
        // Без UTF-8 у середовищі (пакет, запущений з Finder) pbcopy псує не-ASCII.
        c.env("LANG", "en_US.UTF-8");
        vec![c]
    } else if cfg!(windows) {
        // Текст — у base64 в аргументі: stdin PowerShell читає в кодовій сторінці консолі
        // і псує кирилицю.
        let mut c = Command::new("powershell");
        c.args([
            "-NoProfile",
            "-Command",
            &format!(
                "Set-Clipboard -Value ([Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{}')))",
                base64(text.as_bytes())
            ),
        ]);
        vec![c]
    } else {
        // wl-copy — лише у сеансі Wayland: без нього він запускається і одразу падає.
        let mut list = Vec::new();
        if std::env::var_os("WAYLAND_DISPLAY").is_some() {
            let mut wl = Command::new("wl-copy");
            wl.arg("--type").arg("text/plain;charset=utf-8");
            list.push(wl);
        }
        if std::env::var_os("DISPLAY").is_some() {
            let mut xclip = Command::new("xclip");
            xclip.args(["-selection", "clipboard"]);
            let mut xsel = Command::new("xsel");
            xsel.args(["--clipboard", "--input"]);
            list.extend([xclip, xsel]);
        }
        list
    };
    for mut cmd in candidates {
        let Ok(mut child) = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        else {
            continue;
        };
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(text.as_bytes());
        }
        // Не чекати в потоці інтерфейсу: wl-copy і xclip лишаються, доки буфер чийсь.
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        return;
    }
    tracing::warn!("буфер обміну недоступний: немає wl-copy, xclip чи xsel");
}

/// Base64 (RFC 4648, з доповненням).
fn base64(data: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ABC[(n >> (18 - 6 * i)) as usize & 63]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc_4648() {
        for (raw, enc) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foobar", "Zm9vYmFy"),
            ("Ї", "0Ic="),
        ] {
            assert_eq!(base64(raw.as_bytes()), enc, "{raw}");
        }
    }

    #[test]
    fn gnome_color_scheme() {
        assert_eq!(parse_color_scheme("'prefer-dark'\n"), Some(true));
        assert_eq!(parse_color_scheme("'default'"), Some(false));
        assert_eq!(
            parse_color_scheme("color-scheme: 'prefer-light'"),
            Some(false)
        );
        assert_eq!(
            parse_color_scheme("color-scheme: 'prefer-dark'"),
            Some(true)
        );
        assert_eq!(parse_color_scheme("No such schema"), None);
    }

    #[test]
    fn icons_are_64_square_rgba() {
        for dark in [true, false] {
            assert_eq!(window_rgba(dark).len(), 64 * 64 * 4);
            assert!(window_icon(dark).is_some());
        }
    }

    #[test]
    fn dark_follows_choice_then_system() {
        use winit::window::Theme as W;
        assert!(is_dark(Theme::Dark, Some(W::Light)));
        assert!(!is_dark(Theme::Light, Some(W::Dark)));
        assert!(!is_dark(Theme::System, Some(W::Light)));
        assert!(is_dark(Theme::System, Some(W::Dark)));
        assert!(is_dark(Theme::System, None));
    }

    #[test]
    fn about_text_has_version_and_commit() {
        let text = about_text();
        assert!(text.starts_with("HikView\n"));
        assert!(text.contains(&format!("Версія: {}\n", version::VERSION)));
        assert!(text.contains("Коміт: "));
        assert!(text.contains("FFmpeg: "));
        // Облікові дані з адреси origin не потрапляють у текст.
        assert!(!text.contains('@') || !text.contains("Репозиторій: https://"));
        for (_, url) in about_links() {
            assert!(url.starts_with("https://"), "{url}");
        }
    }

    fn luminance(c: egui::Color32) -> f64 {
        let f = |v: u8| {
            let v = f64::from(v) / 255.0;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * f(c.r()) + 0.7152 * f(c.g()) + 0.0722 * f(c.b())
    }

    fn contrast(a: egui::Color32, b: egui::Color32) -> f64 {
        let (x, y) = (luminance(a), luminance(b));
        (x.max(y) + 0.05) / (x.min(y) + 0.05)
    }

    #[test]
    fn theme_text_contrast_is_at_least_4_5() {
        for dark in [true, false] {
            let v = visuals(dark);
            for bg in [v.panel_fill, v.window_fill] {
                for (name, fg) in [
                    ("текст", v.text_color()),
                    ("другорядний", v.weak_text_color()),
                    ("помилка", v.error_fg_color),
                    ("посилання", v.hyperlink_color),
                ] {
                    assert_eq!(fg.a(), 255, "{name}: непрозорий колір");
                    let c = contrast(fg, bg);
                    assert!(c >= 4.5, "темна={dark} {name}: {c:.2}");
                }
            }
        }
    }
}
