//! HikView: нативний клієнт для реєстраторів Hikvision.
//!
//! Фаза 4: сітка до 16 камер. Фаза 5: розгорнута плитка камери реєстратора
//! перемикається на основний потік.
//!   HIK_PASS=... hikview --host IP --user USER --channels 1-16 --stream sub
//!   hikview a.mp4 b.mp4 c.mp4 --loop

mod args;
mod gpu;
mod grid;
mod recorder;
mod tile;

use std::collections::VecDeque;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use hikview_core::rtsp;
use hikview_render::{Rect, grid as grid_cells, grid_dims};
use hikview_stream::{FrameSlot, SourceConfig, SourceEvent};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, KeyEvent, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::window::{Fullscreen, Window, WindowId};

use args::{Args, Parsed};
use gpu::{Gpu, Overlay};
use grid::Dir;
use tile::{Feed, Kind, MainAction, State, Tile};

/// Відступ підпису і стану від країв плитки, логічні пікселі.
const LABEL_MARGIN: f32 = 4.0;
/// Підкладка під текстом: білий текст на ній має контраст не нижче 6,4:1 на будь-якому кадрі.
const PLATE: egui::Color32 = egui::Color32::from_black_alpha(160);
/// Затемнення застиглого кадру (≈55 %), поки плитка не показує живе відео.
const STALE_DIM: egui::Color32 = egui::Color32::from_black_alpha(140);
/// Колір рамки вибраної плитки.
const SELECTED: egui::Color32 = egui::Color32::from_rgb(90, 160, 255);

/// F без модифікаторів або Control-Command-F (стандарт macOS) — повний екран.
/// Інші поєднання з F (наприклад, Command-F — пошук) не перехоплюються.
fn fullscreen_chord(m: ModifiersState) -> bool {
    m.is_empty() || m == ModifiersState::CONTROL | ModifiersState::SUPER
}

/// Подвійний клік: два натискання лівої кнопки не далі за цей інтервал.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);
/// Пауза між запусками потоків, щоб не навантажувати реєстратор одночасними підключеннями.
const START_STAGGER: Duration = Duration::from_millis(200);
/// Зупинити потоки, якщо вікно приховане довше цього (короткі приховування не рвуть сесії).
const HIDE_PAUSE: Duration = Duration::from_secs(5);
/// Проміжок між плитками, логічні пікселі.
const GAP: f64 = 2.0;
/// Як часто перевіряти, чи завершилися потоки зупинених воркерів.
const REAP: Duration = Duration::from_millis(100);
/// Як часто оновлювати накладку без нових кадрів (зворотний відлік, «немає сигналу»).
const TICK: Duration = Duration::from_millis(500);

/// Події з потоків джерел у головний цикл.
enum UserEvent {
    /// У слоті потоку плитки новий кадр.
    Frame(usize, Kind),
    /// Подія воркера потоку плитки з номером його запуску.
    Source(usize, Kind, u64, SourceEvent),
}

struct App {
    args: Args,
    proxy: EventLoopProxy<UserEvent>,
    tiles: Vec<Tile>,
    gpu: Option<Gpu>,
    egui: egui::Context,
    selected: usize,
    /// Плитка, розгорнута на все вікно.
    maximized: Option<usize>,
    /// Черга поступового запуску і час наступного запуску.
    start_queue: VecDeque<usize>,
    next_start: Instant,
    /// Вікно приховане (згорнуте) з цього моменту.
    hidden_since: Option<Instant>,
    paused: bool,
    cursor: (f64, f64),
    modifiers: ModifiersState,
    last_click: Option<(Instant, Option<usize>)>,
    close_at: Option<Instant>,
    title_at: Instant,
    next_tick: Instant,
    /// Тривалість перерисовки і очікування буфера поверхні в ній.
    redraw_time: Timing,
    surface_wait: Timing,
    /// Технічна інформація на плитках (клавіша I).
    info_overlay: bool,
    error: Option<String>,
}

/// Підсумок тривалостей без збереження окремих вимірів.
#[derive(Default)]
struct Timing {
    count: u64,
    total: Duration,
    max: Duration,
    /// Довших за період оновлення екрана 60 Гц.
    over_frame: u64,
}

impl Timing {
    fn add(&mut self, d: Duration) {
        self.count += 1;
        self.total += d;
        self.max = self.max.max(d);
        if d > Duration::from_micros(16_700) {
            self.over_frame += 1;
        }
    }

    fn describe(&self) -> String {
        if self.count == 0 {
            return "немає вимірів".into();
        }
        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        format!(
            "{} разів, середнє {:.1} мс, макс {:.1} мс, довше 16,7 мс: {}",
            self.count,
            ms(self.total) / self.count as f64,
            ms(self.max),
            self.over_frame
        )
    }
}

impl App {
    fn redraw_window(&self) {
        if let Some(gpu) = &self.gpu {
            gpu.window.request_redraw();
        }
    }

    /// Стовпців сітки для поточної кількості плиток.
    fn cols(&self) -> usize {
        grid_dims(self.tiles.len()).0 as usize
    }

    /// Комірки плиток у пікселях вікна; при розгорнутій плитці решта — нульові.
    fn cells(&self) -> Vec<Rect> {
        let Some(gpu) = &self.gpu else {
            return Vec::new();
        };
        let (w, h) = gpu.size();
        if let Some(i) = self.maximized {
            let mut cells = vec![
                Rect {
                    x: 0,
                    y: 0,
                    w: 0,
                    h: 0
                };
                self.tiles.len()
            ];
            cells[i] = Rect { x: 0, y: 0, w, h };
            return cells;
        }
        let (cols, rows) = grid_dims(self.tiles.len());
        let gap = (GAP * gpu.window.scale_factor()).round() as u32;
        let mut cells = grid_cells(cols, rows, w, h, gap);
        cells.truncate(self.tiles.len());
        cells
    }

    fn visible(&self, i: usize) -> bool {
        self.maximized.is_none_or(|m| m == i)
    }

    /// Поставити в чергу запуску плитки, які можна запускати.
    fn queue_all(&mut self) {
        self.start_queue = (0..self.tiles.len())
            .filter(|&i| self.tiles[i].sub.restartable())
            .collect();
        for &i in &self.start_queue {
            self.tiles[i].sub.state = State::Queued;
        }
        self.next_start = Instant::now();
    }

    /// Запустити чергові потоки, чий час настав.
    fn start_due(&mut self) {
        let now = Instant::now();
        while now >= self.next_start {
            let Some(i) = self.start_queue.pop_front() else {
                break;
            };
            self.start_feed(i, Kind::Sub);
            self.next_start = now + START_STAGGER;
        }
    }

    /// Налаштування воркера для потоку плитки.
    fn config(&self, url: &str, kind: Kind) -> SourceConfig {
        let mut cfg = SourceConfig::new(url.to_string());
        cfg.hwaccel = match kind {
            Kind::Sub => self.args.hwaccel.clone(),
            Kind::Main => self.args.main_hwaccel.clone(),
        };
        cfg.threads = self.args.threads;
        cfg.transport = self.args.transport.clone();
        cfg.timeout = self.args.timeout;
        // Watchdog має бути довшим за таймаут читання: див. SourceConfig::watchdog.
        cfg.watchdog = cfg.watchdog.max(self.args.timeout * 2);
        cfg.repeat = self.args.repeat;
        cfg
    }

    /// Запустити воркер потоку плитки.
    fn start_feed(&mut self, i: usize, kind: Kind) {
        let Some(url) = self.tiles[i].feed(kind).map(|f| f.url().to_string()) else {
            return;
        };
        let cfg = self.config(&url, kind);
        let proxy = self.proxy.clone();
        if let Some(feed) = self.tiles[i].feed_mut(kind) {
            feed.start(cfg, move |generation, e| {
                let _ = proxy.send_event(UserEvent::Source(i, kind, generation, e));
            });
        }
    }

    fn stop_all(&mut self) {
        for t in &self.tiles {
            t.sub.stop_async();
            if let Some(m) = &t.main {
                m.stop_async();
            }
        }
        for t in &mut self.tiles {
            t.sub.stop();
            if let Some(m) = &mut t.main {
                m.stop();
            }
        }
    }

    /// Розгорнута плитка: запустити основний потік, поки показуючи субпотік.
    fn begin_main(&mut self, i: usize) {
        let t = &mut self.tiles[i];
        if t.main.is_none() {
            return;
        }
        t.main_notice = None;
        t.released_once = false;
        t.main_requested = Some(Instant::now());
        if let Some(main) = t.main.as_ref() {
            let _ = main.slot.take();
        }
        self.start_feed(i, Kind::Main);
        eprintln!("{}: запит основного потоку", self.tiles[i].spec.label);
        // Потік воркера не запустився: подій від нього не буде.
        if let Some(State::Failed(e)) = self.tiles[i].main.as_ref().map(|m| m.state.clone()) {
            self.tiles[i].main_notice = Some(format!("Основний потік недоступний: {e}"));
            self.main_action(i, MainAction::GiveUp);
        }
    }

    /// Повернення до сітки або перемикання камери: зупинити основний потік,
    /// повернути субпотік, якщо його зупиняли заради сесії.
    fn end_main(&mut self, i: usize) {
        let t = &mut self.tiles[i];
        let Some(main) = t.main.as_mut() else {
            return;
        };
        main.stop_detached();
        main.state = State::Idle;
        let _ = main.slot.take();
        t.main_live = false;
        t.main_requested = None;
        t.main_notice = None;
        t.sub.set_hidden(false);
        if t.sub_released {
            t.sub_released = false;
            if !self.paused {
                self.start_feed(i, Kind::Sub);
            }
        }
    }

    /// Виконати рішення плитки після події основного потоку.
    fn main_action(&mut self, i: usize, action: MainAction) {
        match action {
            MainAction::None => {}
            // Субпотік з помилкою без повторів чи кінцем файлу сесії не займає:
            // звільняти нічого, а перезапускати його потім не можна.
            MainAction::ReleaseSub if !self.tiles[i].sub.restartable() => {
                let t = &mut self.tiles[i];
                t.main_notice = Some(
                    "Основний потік недоступний: реєстратор відмовив: немає вільних сесій".into(),
                );
                self.main_action(i, MainAction::GiveUp);
            }
            MainAction::ReleaseSub => {
                // Субпотік, що ще чекає в черзі запуску, теж не запускаємо.
                self.start_queue.retain(|&q| q != i);
                let t = &mut self.tiles[i];
                eprintln!(
                    "{}: немає вільних сесій для основного потоку, субпотік зупинено",
                    t.spec.label
                );
                t.sub.stop_detached();
                t.sub.state = State::Idle;
                t.sub_released = true;
                t.released_once = true;
            }
            MainAction::RestoreSub => {
                let t = &mut self.tiles[i];
                t.sub_released = false;
                eprintln!(
                    "{}: основний потік перепідключається, субпотік знову запущено",
                    t.spec.label
                );
                self.start_feed(i, Kind::Sub);
            }
            MainAction::GiveUp => {
                let notice = self.tiles[i].main_notice.clone();
                let t = &mut self.tiles[i];
                if let Some(main) = t.main.as_mut() {
                    main.stop_detached();
                }
                t.main_live = false;
                t.main_requested = None;
                t.sub.set_hidden(false);
                if t.sub_released {
                    t.sub_released = false;
                    self.start_feed(i, Kind::Sub);
                }
                if let Some(n) = notice {
                    eprintln!("{}: {n}", self.tiles[i].spec.label);
                }
            }
        }
    }

    fn pause(&mut self) {
        if self.paused {
            return;
        }
        eprintln!(
            "вікно приховане довше {} с: потоки зупинено",
            HIDE_PAUSE.as_secs()
        );
        self.paused = true;
        self.start_queue.clear();
        self.stop_all();
        for (i, t) in self.tiles.iter_mut().enumerate() {
            // Помилку без повторів і кінець файлу лишаємо як є: після паузи їх не запускаємо.
            if t.sub.restartable() {
                t.sub.state = State::Paused;
            }
            if let Some(main) = t.main.as_mut() {
                main.state = State::Idle;
                let _ = main.slot.take();
            }
            t.main_live = false;
            t.sub_released = false;
            t.main_requested = None;
            t.sub.set_hidden(self.maximized.is_some_and(|m| m != i));
            t.last_frame = None;
            let _ = t.sub.slot.take();
            if let Some(gpu) = self.gpu.as_mut() {
                gpu.clear(i);
            }
        }
    }

    fn resume(&mut self) {
        self.hidden_since = None;
        if !self.paused {
            return;
        }
        eprintln!("вікно знову видно: потоки запускаються");
        self.paused = false;
        self.queue_all();
        if let Some(i) = self.maximized {
            self.begin_main(i);
        }
        self.redraw_window();
    }

    fn set_hidden(&mut self, hidden: bool) {
        if hidden {
            self.hidden_since.get_or_insert_with(Instant::now);
        } else {
            self.resume();
        }
    }

    fn select(&mut self, i: usize) {
        if i < self.tiles.len() && i != self.selected {
            self.selected = i;
            self.update_title();
            self.redraw_window();
        }
    }

    fn toggle_maximized(&mut self) {
        let next = match self.maximized {
            Some(_) => None,
            None => Some(self.selected),
        };
        self.set_maximized(next);
    }

    fn set_maximized(&mut self, maximized: Option<usize>) {
        let previous = self.maximized;
        if previous == maximized {
            return;
        }
        if let Some(j) = previous {
            self.end_main(j);
        }
        self.maximized = maximized;
        for (i, t) in self.tiles.iter_mut().enumerate() {
            t.sub.set_hidden(maximized.is_some_and(|m| m != i));
        }
        if let Some(i) = maximized
            && !self.paused
        {
            self.begin_main(i);
        }
        self.update_title();
        self.redraw_window();
    }

    fn toggle_fullscreen(&self) {
        let Some(gpu) = &self.gpu else { return };
        let next = match gpu.window.fullscreen() {
            Some(_) => None,
            None => Some(Fullscreen::Borderless(None)),
        };
        gpu.window.set_fullscreen(next);
    }

    fn update_title(&self) {
        let Some(gpu) = &self.gpu else { return };
        let t = &self.tiles[self.selected];
        let mut parts = Vec::new();
        if self.tiles.len() > 1 {
            parts.push(format!("{} плиток", self.tiles.len()));
        }
        parts.push(t.spec.label.clone());
        let feed = t.shown_feed();
        if t.shown_kind() == Kind::Main {
            parts.push("основний потік".into());
        }
        if let Some(i) = &feed.info {
            parts.push(format!("{}x{} {}", i.width, i.height, i.codec));
            parts.push(format!("декодування {}", feed.decode_mode()));
            parts.push(format!("{:.1} к/с", t.fps));
        }
        gpu.window
            .set_title(&format!("HikView — {}", parts.join(" · ")));
    }

    /// Накладка: підписи, стан плиток, рамка вибраної.
    fn overlay(&self, cells: &[Rect]) -> Overlay {
        let gpu = self.gpu.as_ref().expect("накладка малюється лише з вікном");
        let ppp = gpu.window.scale_factor() as f32;
        let (w, h) = gpu.size();
        let mut input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(w as f32 / ppp, h as f32 / ppp),
            )),
            ..Default::default()
        };
        input
            .viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(ppp);
        let now = Instant::now();
        let many = self.tiles.len() > 1;
        let output = self.egui.run_ui(input, |ui| {
            let painter = ui.painter();
            for (i, (tile, cell)) in self.tiles.iter().zip(cells).enumerate() {
                if cell.w == 0 || cell.h == 0 {
                    continue;
                }
                let r = egui::Rect::from_min_size(
                    egui::pos2(cell.x as f32 / ppp, cell.y as f32 / ppp),
                    egui::vec2(cell.w as f32 / ppp, cell.h as f32 / ppp),
                );
                let font = egui::FontId::proportional(13.0);
                // Усе, що належить плитці, малюється лише в її межах.
                let painter = painter.with_clip_rect(r);
                let status = tile.status_text(now);
                if status.is_some() {
                    // Застиглий або порожній кадр затемнено, щоб його не сприйняли за живе відео.
                    painter.rect_filled(r, 0.0, STALE_DIM);
                }
                // Підпис у лівому нижньому куті; довгий обрізається з «…».
                let pad = egui::vec2(6.0, 3.0);
                let mut job = egui::text::LayoutJob::simple_singleline(
                    tile.spec.label.clone(),
                    font.clone(),
                    egui::Color32::WHITE,
                );
                job.wrap = egui::text::TextWrapping::truncate_at_width(
                    (r.width() - 2.0 * (LABEL_MARGIN + pad.x)).max(1.0),
                );
                let galley = painter.layout_job(job);
                let label = egui::Rect::from_min_size(
                    egui::pos2(
                        r.left() + LABEL_MARGIN,
                        r.bottom() - LABEL_MARGIN - galley.size().y - 2.0 * pad.y,
                    ),
                    galley.size() + 2.0 * pad,
                );
                painter.rect_filled(label, 3.0, PLATE);
                painter.galley(label.min + pad, galley, egui::Color32::WHITE);
                // Угорі ліворуч: стан основного потоку і технічна інформація.
                let mut corner = Vec::new();
                if self.maximized == Some(i)
                    && let Some(badge) = tile.main_badge(now)
                {
                    corner.push(badge);
                }
                if self.info_overlay {
                    corner.push(info_text(tile));
                }
                if !corner.is_empty() {
                    let job = egui::text::LayoutJob::simple(
                        corner.join("\n"),
                        font.clone(),
                        egui::Color32::WHITE,
                        (r.width() - 2.0 * (LABEL_MARGIN + pad.x)).max(1.0),
                    );
                    let galley = painter.layout_job(job);
                    let plate = egui::Rect::from_min_size(
                        r.min + egui::vec2(LABEL_MARGIN, LABEL_MARGIN),
                        galley.size() + 2.0 * pad,
                    );
                    painter.rect_filled(plate, 3.0, PLATE);
                    painter.galley(plate.min + pad, galley, egui::Color32::WHITE);
                }
                // Стан по центру на тій самій підкладці; довгий текст переноситься.
                if let Some(text) = status {
                    let mut job = egui::text::LayoutJob::simple(
                        text,
                        font,
                        egui::Color32::WHITE,
                        (r.width() - 2.0 * (LABEL_MARGIN + pad.x)).max(1.0),
                    );
                    job.halign = egui::Align::Center;
                    let galley = painter.layout_job(job);
                    let pos = r.center() - galley.rect.center().to_vec2();
                    let plate = galley.rect.translate(pos.to_vec2()).expand2(pad);
                    painter.rect_filled(plate, 3.0, PLATE);
                    painter.galley(pos, galley, egui::Color32::WHITE);
                }
                if many && i == self.selected && self.maximized.is_none() {
                    // Темна смуга під синьою рамкою: рамку видно і на світлому кадрі.
                    painter.rect_stroke(
                        r,
                        0.0,
                        egui::Stroke::new(4.0, egui::Color32::from_black_alpha(200)),
                        egui::StrokeKind::Inside,
                    );
                    painter.rect_stroke(
                        r,
                        0.0,
                        egui::Stroke::new(2.0, SELECTED),
                        egui::StrokeKind::Inside,
                    );
                }
            }
        });
        Overlay {
            primitives: self.egui.tessellate(output.shapes, output.pixels_per_point),
            textures: output.textures_delta,
            pixels_per_point: output.pixels_per_point,
        }
    }

    fn redraw(&mut self) {
        if self.gpu.is_none() {
            return;
        }
        let started = Instant::now();
        for i in 0..self.tiles.len() {
            if !self.visible(i) {
                continue;
            }
            // Основний потік розгорнутої плитки має перевагу; до його першого кадру
            // і під час його перепідключення показується субпотік.
            // Кадр основного потоку беремо лише з працюючого сеансу: до події
            // Running і під час перепідключення показується субпотік.
            let main_frame = match &self.tiles[i].main {
                Some(m)
                    if self.maximized == Some(i) && m.running() && m.state == State::Running =>
                {
                    m.slot.take()
                }
                _ => None,
            };
            let (kind, stamped) = match main_frame {
                Some(f) => (Kind::Main, f),
                None if self.tiles[i].main_live => continue,
                None => match self.tiles[i].sub.slot.take() {
                    Some(f) => (Kind::Sub, f),
                    None => continue,
                },
            };
            let gpu = self.gpu.as_mut().expect("перевірено вище");
            match gpu.upload(i, &stamped.frame) {
                Ok(()) => {
                    let t = &mut self.tiles[i];
                    if kind == Kind::Main
                        && let Some(waited) = t.main_frame_shown(started)
                    {
                        eprintln!(
                            "{}: основний потік — перший кадр через {:.2} с",
                            t.spec.label,
                            waited.as_secs_f64()
                        );
                    }
                    if let Some(feed) = t.feed_mut(kind) {
                        feed.shown += 1;
                    }
                    t.shown_since += 1;
                    t.last_frame = Some(started);
                }
                Err(e) => eprintln!("{}: кадр відкинуто: {e}", self.tiles[i].spec.label),
            }
        }
        let cells = self.cells();
        let overlay = self.overlay(&cells);
        let gpu = self.gpu.as_mut().expect("перевірено вище");
        if let Some(waited) = gpu.draw(&cells, overlay) {
            self.surface_wait.add(waited);
            self.redraw_time.add(started.elapsed());
        }
        let elapsed = self.title_at.elapsed();
        if elapsed >= Duration::from_secs(1) {
            for t in &mut self.tiles {
                // Під час перепідключення к/с не рахуємо: перерисовка старого кадру не є потоком.
                if t.shown_feed().state == State::Running {
                    t.fps = t.shown_since as f64 / elapsed.as_secs_f64();
                } else {
                    t.fps = 0.0;
                }
                t.shown_since = 0;
                t.update_rate(elapsed);
            }
            self.title_at = Instant::now();
            self.update_title();
        }
    }

    fn summary(&self) -> String {
        let mut lines = Vec::new();
        let (mut decoded, mut shown, mut dropped, mut reconnects) = (0, 0, 0, 0);
        let mut mains = Vec::new();
        for t in &self.tiles {
            let c = t.sub.counters();
            let d = t.sub.dropped_visible();
            if self.tiles.len() > 1 {
                lines.push(format!(
                    "  {}: декодовано {}, показано {}, відкинуто слотом {d}, \
                     повторних спроб {}, декодування {}",
                    t.spec.label,
                    c.frames,
                    t.sub.shown,
                    c.reconnects,
                    t.sub.decode_mode()
                ));
            }
            decoded += c.frames;
            shown += t.sub.shown;
            dropped += d;
            reconnects += c.reconnects;
            if let Some(m) = t.main.as_ref().filter(|m| m.generation > 0) {
                let c = m.counters();
                let waits = &t.transitions;
                let wait = if waits.is_empty() {
                    "першого кадру не було".to_string()
                } else {
                    let ms = |d: &Duration| d.as_secs_f64() * 1000.0;
                    format!(
                        "переходів {}, до першого кадру середнє {:.0} мс, макс {:.0} мс",
                        waits.len(),
                        waits.iter().map(ms).sum::<f64>() / waits.len() as f64,
                        waits.iter().map(ms).fold(0.0, f64::max)
                    )
                };
                decoded += c.frames;
                shown += m.shown;
                dropped += m.dropped_visible();
                reconnects += c.reconnects;
                mains.push(format!(
                    "  {} (основний потік): декодовано {}, показано {}, відкинуто слотом {}, \
                     повторних спроб {}, декодування {}; {wait}",
                    t.spec.label,
                    c.frames,
                    m.shown,
                    m.dropped_visible(),
                    c.reconnects,
                    m.decode_mode()
                ));
            }
        }
        lines.extend(mains);
        let mode = if self.tiles.len() == 1 {
            format!(", декодування {}", self.tiles[0].sub.decode_mode())
                + &self.tiles[0]
                    .main
                    .as_ref()
                    .filter(|m| m.generation > 0)
                    .map(|m| format!(" (основний потік: {})", m.decode_mode()))
                    .unwrap_or_default()
        } else {
            String::new()
        };
        lines.push(format!(
            "декодовано кадрів: {decoded}, показано: {shown}, відкинуто слотом: {dropped}{mode}, \
             повторних спроб підключення: {reconnects}"
        ));
        lines.push(format!("перерисовка: {}", self.redraw_time.describe()));
        lines.push(format!(
            "очікування буфера екрана: {}",
            self.surface_wait.describe()
        ));
        lines.join("\n")
    }

    fn key(&mut self, logical: Key, physical: PhysicalKey) {
        let digit = match physical {
            PhysicalKey::Code(c) => digit(c),
            _ => None,
        };
        match logical {
            // F — за фізичною клавішею, щоб працювало на будь-якій розкладці.
            _ if physical == PhysicalKey::Code(KeyCode::KeyF) => {
                if fullscreen_chord(self.modifiers) {
                    self.toggle_fullscreen();
                }
            }
            _ if physical == PhysicalKey::Code(KeyCode::KeyI) && self.modifiers.is_empty() => {
                self.info_overlay = !self.info_overlay;
                self.redraw_window();
            }
            Key::Named(NamedKey::F11) => self.toggle_fullscreen(),
            Key::Named(NamedKey::Escape) => {
                if self.maximized.is_some() {
                    self.toggle_maximized();
                } else if let Some(gpu) = &self.gpu {
                    gpu.window.set_fullscreen(None);
                }
            }
            // З однією плиткою Enter має сенс, лише якщо є основний потік.
            Key::Named(NamedKey::Enter) if self.tiles.len() > 1 || self.tiles[0].main.is_some() => {
                self.toggle_maximized()
            }
            Key::Named(n) => {
                let dir = match n {
                    NamedKey::ArrowLeft => Dir::Left,
                    NamedKey::ArrowRight => Dir::Right,
                    NamedKey::ArrowUp => Dir::Up,
                    NamedKey::ArrowDown => Dir::Down,
                    _ => return,
                };
                let next = grid::step(self.selected, self.tiles.len(), self.cols(), dir);
                self.select(next);
                // У розгорнутому режимі стрілки перемикають розгорнуту камеру.
                if self.maximized.is_some() {
                    self.set_maximized(Some(next));
                }
            }
            _ => {
                // У розгорнутому режимі цифра перемикає розгорнуту плитку.
                if let Some(d) = digit.filter(|&d| d < self.tiles.len()) {
                    self.select(d);
                    if self.maximized.is_some() {
                        self.set_maximized(Some(d));
                    }
                }
            }
        }
    }

    fn click(&mut self) {
        let now = Instant::now();
        let cells = self.cells();
        let hit = grid::hit(&cells, self.tiles.len(), self.cursor.0, self.cursor.1);
        let double = self
            .last_click
            .is_some_and(|(t, tile)| now - t <= DOUBLE_CLICK && tile == hit);
        if double {
            self.last_click = None;
            if self.tiles.len() > 1 {
                if hit.is_some() {
                    self.toggle_maximized();
                }
            } else if self.tiles[0].main.is_some() {
                // Одна камера реєстратора: подвійний клік перемикає на основний потік.
                self.toggle_maximized();
            } else {
                self.toggle_fullscreen();
            }
        } else {
            self.last_click = Some((now, hit));
            if let Some(i) = hit {
                self.select(i);
            }
        }
    }

    /// Найближчий момент, коли циклу треба прокинутися без подій.
    fn next_wake(&self) -> Option<Instant> {
        let mut at = self.close_at;
        let mut earliest = |t: Instant| at = Some(at.map_or(t, |a| a.min(t)));
        if !self.start_queue.is_empty() {
            earliest(self.next_start);
        }
        if let Some(h) = self.hidden_since
            && !self.paused
        {
            earliest(h + HIDE_PAUSE);
        }
        // Накладка змінюється з часом: зворотний відлік і «немає сигналу».
        if self.hidden_since.is_none() && self.tiles.iter().any(Tile::animated) {
            earliest(self.next_tick);
        }
        // Зупинені воркери завершуються у фоні: перевіряти, чи їх можна прибрати.
        let retiring = |t: &Tile| t.sub.retiring() || t.main.as_ref().is_some_and(Feed::retiring);
        if self.tiles.iter().any(retiring) {
            earliest(Instant::now() + REAP);
        }
        at
    }
}

/// Технічна інформація про показуваний потік плитки (клавіша I).
fn info_text(t: &Tile) -> String {
    let feed = t.shown_feed();
    let stream = match t.shown_kind() {
        Kind::Main => "основний потік",
        Kind::Sub if t.main.is_some() => "субпотік",
        Kind::Sub => "потік",
    };
    let format = feed.info.as_ref().map_or_else(
        || "формат невідомий".to_string(),
        |i| format!("{}x{} {}", i.width, i.height, i.codec),
    );
    format!(
        "{stream}: {format}\n{:.1} к/с · {:.0} кбіт/с\nдекодування {}\nвідкинуто кадрів {}",
        t.fps,
        t.kbps,
        feed.decode_mode(),
        feed.dropped_visible()
    )
}

/// Цифри 1–9 (основний ряд і цифровий блок) → індекс плитки 0–8.
fn digit(code: KeyCode) -> Option<usize> {
    use KeyCode::*;
    let n = match code {
        Digit1 | Numpad1 => 1,
        Digit2 | Numpad2 => 2,
        Digit3 | Numpad3 => 3,
        Digit4 | Numpad4 => 4,
        Digit5 | Numpad5 => 5,
        Digit6 | Numpad6 => 6,
        Digit7 | Numpad7 => 7,
        Digit8 | Numpad8 => 8,
        Digit9 | Numpad9 => 9,
        _ => return None,
    };
    Some(n - 1)
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.gpu.is_some() {
            return;
        }
        let mut attrs = Window::default_attributes()
            .with_title("HikView")
            .with_inner_size(LogicalSize::new(1280.0, 720.0));
        if self.args.fullscreen {
            attrs = attrs.with_fullscreen(Some(Fullscreen::Borderless(None)));
        }
        let gpu = event_loop
            .create_window(attrs)
            .map_err(|e| e.to_string())
            .and_then(|w| Gpu::new(Arc::new(w)).map_err(|e| e.to_string()));
        match gpu {
            Ok(gpu) => {
                eprintln!("{}", gpu.describe());
                self.gpu = Some(gpu);
                self.queue_all();
                self.start_due();
                if let Some(i) = self.args.maximized.filter(|&i| i < self.tiles.len()) {
                    self.select(i);
                    self.set_maximized(Some(i));
                }
                self.update_title();
                self.redraw_window();
            }
            Err(e) => {
                self.error = Some(format!("вікно або GPU: {e}"));
                event_loop.exit();
            }
        }
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Frame(i, kind) => {
                let wanted = match kind {
                    Kind::Main => self.maximized == Some(i),
                    Kind::Sub => self.visible(i) && !self.tiles[i].main_live,
                };
                if wanted {
                    self.redraw_window();
                }
            }
            UserEvent::Source(i, kind, generation, event) => {
                // Подія від воркера, зупиненого раніше (пауза, повернення до сітки).
                let current = self.tiles[i]
                    .feed(kind)
                    .is_some_and(|f| f.running() && f.generation == generation);
                if self.paused || !current {
                    return;
                }
                let label = match kind {
                    Kind::Sub => self.tiles[i].spec.label.clone(),
                    Kind::Main => format!("{} (основний потік)", self.tiles[i].spec.label),
                };
                match &event {
                    SourceEvent::Opened(info) => eprintln!(
                        "{label}: відкрито {}x{} {}, апаратний пристрій: {}",
                        info.width,
                        info.height,
                        info.codec,
                        info.hw_device.as_deref().unwrap_or("немає")
                    ),
                    SourceEvent::Retrying {
                        error,
                        attempt,
                        delay,
                    } => eprintln!(
                        "{label}: помилка джерела: {error}; спроба {attempt}, наступна через {:.1} с",
                        delay.as_secs_f64()
                    ),
                    SourceEvent::Failed(e) => eprintln!("{label}: помилка джерела: {e}"),
                    _ => {}
                }
                match kind {
                    Kind::Sub => self.tiles[i].sub.apply(event),
                    Kind::Main => {
                        let action = self.tiles[i].apply_main(event);
                        self.main_action(i, action);
                    }
                }
                if i == self.selected {
                    self.update_title();
                }
                if self.visible(i) {
                    self.redraw_window();
                }
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => {
                // Розмір 0×0 — згорнуте вікно (Windows).
                self.set_hidden(size.width == 0 || size.height == 0);
                if let Some(gpu) = self.gpu.as_mut() {
                    gpu.resize(size.width, size.height);
                    gpu.window.request_redraw();
                }
            }
            WindowEvent::Occluded(hidden) => self.set_hidden(hidden),
            WindowEvent::RedrawRequested => self.redraw(),
            WindowEvent::ModifiersChanged(m) => self.modifiers = m.state(),
            WindowEvent::KeyboardInput {
                event:
                    KeyEvent {
                        logical_key,
                        physical_key,
                        state: ElementState::Pressed,
                        repeat: false,
                        ..
                    },
                ..
            } => self.key(logical_key, physical_key),
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = (position.x, position.y);
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => self.click(),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        if self.close_at.is_some_and(|at| now >= at) {
            event_loop.exit();
            return;
        }
        if self.hidden_since.is_some_and(|h| now >= h + HIDE_PAUSE) {
            self.pause();
        }
        if !self.paused {
            self.start_due();
        }
        for t in &mut self.tiles {
            t.sub.reap();
            if let Some(m) = &mut t.main {
                m.reap();
            }
        }
        if now >= self.next_tick {
            self.next_tick = now + TICK;
            if self.hidden_since.is_none() && self.tiles.iter().any(Tile::animated) {
                self.redraw_window();
            }
        }
        event_loop.set_control_flow(match self.next_wake() {
            Some(at) => ControlFlow::WaitUntil(at),
            None => ControlFlow::Wait,
        });
    }
}

fn main() -> ExitCode {
    let mut args = match args::parse(std::env::args().skip(1)) {
        Ok(Parsed::Run(a)) => *a,
        Ok(Parsed::Help) => {
            println!("{}", args::USAGE);
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("помилка: {e}\n\n{}", args::USAGE);
            return ExitCode::from(1);
        }
    };

    let password = std::env::var("HIK_PASS").ok().filter(|p| !p.is_empty());
    if password.is_some()
        && args
            .sources
            .iter()
            .any(|s| hikview_stream::source::is_rtsp(&s.source) && !rtsp::has_user(&s.source))
    {
        eprintln!("увага: HIK_PASS задано, але користувача не вказано (--user або user@ в URL)");
    }
    if password.is_none()
        && args
            .sources
            .iter()
            .any(|s| hikview_stream::source::is_rtsp(&s.source) && rtsp::has_user(&s.source))
    {
        eprintln!(
            "увага: HIK_PASS не задано, підключення без пароля; задайте його: read -rs HIK_PASS && export HIK_PASS"
        );
    }

    // Назви і список каналів з реєстратора — до відкриття вікна. Кілька запитів, кожен
    // з таймаутом --timeout-ms; недоступний хост зупиняє опитування на першому запиті.
    recorder::query(&mut args, password.as_deref());
    if let Err(e) = args::check_maximized(&args) {
        eprintln!("помилка: {e}");
        return ExitCode::from(1);
    }

    let event_loop = match EventLoop::<UserEvent>::with_user_event().build() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("помилка: не вдалося створити цикл подій: {e}");
            return ExitCode::from(1);
        }
    };
    // Перерисовка за подіями: нові кадри, зміна розміру, таймер накладки.
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();
    let tiles = args
        .sources
        .iter()
        .enumerate()
        .map(|(i, spec)| {
            let url = |source: &str| match &password {
                Some(p) => rtsp::with_password(source, p),
                None => source.to_string(),
            };
            let slot = |kind| {
                let proxy = proxy.clone();
                Arc::new(FrameSlot::with_notify(move || {
                    let _ = proxy.send_event(UserEvent::Frame(i, kind));
                }))
            };
            let sub = Feed::new(url(&spec.source), slot(Kind::Sub), State::Queued);
            let main = spec
                .main
                .as_deref()
                .map(|m| Feed::new(url(m), slot(Kind::Main), State::Idle));
            Tile::new(spec.clone(), sub, main)
        })
        .collect();
    let close_at = args
        .seconds
        .map(|s| Instant::now() + Duration::from_secs(s));
    let now = Instant::now();
    let mut app = App {
        args,
        proxy,
        tiles,
        gpu: None,
        egui: egui::Context::default(),
        selected: 0,
        maximized: None,
        start_queue: VecDeque::new(),
        next_start: now,
        hidden_since: None,
        paused: false,
        cursor: (0.0, 0.0),
        modifiers: ModifiersState::empty(),
        last_click: None,
        close_at,
        title_at: now,
        next_tick: now,
        redraw_time: Timing::default(),
        surface_wait: Timing::default(),
        info_overlay: false,
        error: None,
    };
    if let Err(e) = event_loop.run_app(&mut app) {
        eprintln!("помилка циклу подій: {e}");
        return ExitCode::from(1);
    }
    app.stop_all();
    if let Some(e) = &app.error {
        eprintln!("помилка: {e}");
        return ExitCode::from(1);
    }
    println!("{}", app.summary());
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fullscreen_only_for_plain_f_or_control_command_f() {
        assert!(fullscreen_chord(ModifiersState::empty()));
        assert!(fullscreen_chord(
            ModifiersState::CONTROL | ModifiersState::SUPER
        ));
        assert!(!fullscreen_chord(ModifiersState::SUPER));
        assert!(!fullscreen_chord(ModifiersState::CONTROL));
        assert!(!fullscreen_chord(ModifiersState::SHIFT));
    }

    /// Довгий підпис обрізається до ширини, текст стану переноситься в межах ширини.
    #[test]
    fn long_text_fits_the_tile() {
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
        out.textures_delta.clear();
        let font = egui::FontId::proportional(13.0);
        let width = 120.0;
        let mut job = egui::text::LayoutJob::simple_singleline(
            "дуже-довга-назва-файлу-із-камери-на-вході.mp4".into(),
            font.clone(),
            egui::Color32::WHITE,
        );
        job.wrap = egui::text::TextWrapping::truncate_at_width(width);
        let label = ctx.fonts_mut(|f| f.layout_job(job));
        assert_eq!(label.rows.len(), 1);
        assert!(label.size().x <= width + 0.5, "{}", label.size().x);
        assert!(label.text().ends_with('…') || label.rows[0].text().ends_with('…'));

        let mut job = egui::text::LayoutJob::simple(
            "Перепідключення через 30 с\nServer returned 5XX Server Error reply".into(),
            font,
            egui::Color32::WHITE,
            width,
        );
        job.halign = egui::Align::Center;
        let status = ctx.fonts_mut(|f| f.layout_job(job));
        assert!(status.rows.len() > 2);
        assert!(
            status.rect.width() <= width + 0.5,
            "{}",
            status.rect.width()
        );
    }
}
