//! HikView: нативний клієнт для реєстраторів Hikvision.
//!
//! Фаза 3: вікно з відео однієї камери.
//!   HIK_PASS=... hikview --host IP --user USER --channel 1 --stream sub
//!   hikview clip.mp4 --loop

mod args;
mod gpu;

use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use hikview_core::rtsp;
use hikview_stream::{Frame, FrameSlot, Source, SourceConfig, SourceEvent, StreamInfo};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, KeyEvent, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, KeyCode, NamedKey, PhysicalKey};
use winit::window::{Fullscreen, Window, WindowId};

use args::{Args, Parsed};
use gpu::Gpu;

/// Подвійний клік: два натискання лівої кнопки не далі за цей інтервал.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);

/// Події з потоку джерела в головний цикл.
enum UserEvent {
    /// У слоті новий кадр.
    Frame,
    Source(SourceEvent),
}

struct App {
    args: Args,
    /// URL з паролем (лише для FFmpeg); для показу — `masked`.
    url: String,
    masked: String,
    proxy: EventLoopProxy<UserEvent>,
    slot: Arc<FrameSlot<Frame>>,
    source: Option<Source>,
    gpu: Option<Gpu>,
    info: Option<StreamInfo>,
    status: String,
    last_click: Option<Instant>,
    close_at: Option<Instant>,
    /// Показано кадрів усього і з моменту останнього оновлення заголовка.
    shown: u64,
    shown_since: u64,
    title_at: Instant,
    fps: f64,
    /// Тривалість перерисовки і очікування буфера поверхні в ній.
    redraw_time: Timing,
    surface_wait: Timing,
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
    fn start_source(&mut self) {
        let mut cfg = SourceConfig::new(self.url.clone());
        cfg.hwaccel = self.args.hwaccel.clone();
        cfg.threads = self.args.threads;
        cfg.transport = self.args.transport.clone();
        cfg.timeout = self.args.timeout;
        // Watchdog має бути довшим за таймаут читання: див. SourceConfig::watchdog.
        cfg.watchdog = cfg.watchdog.max(self.args.timeout * 2);
        cfg.repeat = self.args.repeat;
        let proxy = self.proxy.clone();
        match Source::spawn(cfg, Arc::clone(&self.slot), move |e| {
            let _ = proxy.send_event(UserEvent::Source(e));
        }) {
            Ok(source) => {
                self.source = Some(source);
                self.status = "підключення…".into();
            }
            Err(e) => self.status = format!("не вдалося запустити потік джерела: {e}"),
        }
    }

    fn update_title(&self) {
        let Some(gpu) = &self.gpu else { return };
        let mut parts = vec![self.masked.clone()];
        if let Some(i) = &self.info {
            parts.push(format!("{}x{} {}", i.width, i.height, i.codec));
            parts.push(format!("декодування {}", self.decode_mode()));
            parts.push(format!("{:.1} к/с", self.fps));
        }
        if !self.status.is_empty() {
            parts.push(self.status.clone());
        }
        gpu.window
            .set_title(&format!("HikView — {}", parts.join(" · ")));
    }

    fn toggle_fullscreen(&self) {
        let Some(gpu) = &self.gpu else { return };
        let next = match gpu.window.fullscreen() {
            Some(_) => None,
            None => Some(Fullscreen::Borderless(None)),
        };
        gpu.window.set_fullscreen(next);
    }

    fn redraw(&mut self) {
        let Some(gpu) = self.gpu.as_mut() else { return };
        let started = Instant::now();
        if let Some(stamped) = self.slot.take() {
            match gpu.upload(&stamped.frame) {
                Ok(()) => {
                    self.shown += 1;
                    self.shown_since += 1;
                }
                Err(e) => eprintln!("кадр відкинуто: {e}"),
            }
        }
        if let Some(waited) = gpu.draw() {
            self.surface_wait.add(waited);
            self.redraw_time.add(started.elapsed());
        }
        let elapsed = self.title_at.elapsed();
        // Під час перепідключення к/с не рахуємо: перерисовка старого кадру не є потоком.
        if elapsed >= Duration::from_secs(1) && self.status.is_empty() {
            self.fps = self.shown_since as f64 / elapsed.as_secs_f64();
            self.shown_since = 0;
            self.title_at = Instant::now();
            self.update_title();
        }
    }

    /// Режим декодування за фактичними кадрами: декодер може не підтримати потік апаратно.
    fn decode_mode(&self) -> String {
        let device = self.info.as_ref().and_then(|i| i.hw_device.as_deref());
        let (hw, sw) = self.source.as_ref().map_or((0, 0), |s| {
            let st = s.stats();
            (st.hw_frames.load(Relaxed), st.sw_frames.load(Relaxed))
        });
        match (device, hw, sw) {
            (None, ..) => "програмне".into(),
            (Some(d), 0, 0) => format!("апаратне ({d}), очікування кадрів"),
            (Some(d), _, 0) => format!("апаратне ({d})"),
            (Some(d), 0, _) => format!("програмне ({d} не підтримує потік)"),
            (Some(d), _, _) => format!("змішане ({d}: апаратних {hw}, програмних {sw})"),
        }
    }

    fn summary(&self) -> String {
        let (decoded, reconnects) = self.source.as_ref().map_or((0, 0), |s| {
            let st = s.stats();
            (st.frames.load(Relaxed), st.reconnects.load(Relaxed))
        });
        format!(
            "декодовано кадрів: {decoded}, показано: {}, відкинуто слотом: {}, декодування {}, \
             повторних спроб підключення: {reconnects}\n\
             перерисовка: {}\nочікування буфера екрана: {}",
            self.shown,
            self.slot.dropped(),
            self.decode_mode(),
            self.redraw_time.describe(),
            self.surface_wait.describe()
        )
    }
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
                self.start_source();
                self.update_title();
                if let Some(gpu) = &self.gpu {
                    gpu.window.request_redraw();
                }
            }
            Err(e) => {
                self.error = Some(format!("вікно або GPU: {e}"));
                event_loop.exit();
            }
        }
        if let Some(at) = self.close_at {
            event_loop.set_control_flow(ControlFlow::WaitUntil(at));
        }
    }

    fn user_event(&mut self, _event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::Frame => {
                if let Some(gpu) = &self.gpu {
                    gpu.window.request_redraw();
                }
            }
            UserEvent::Source(SourceEvent::Connecting { attempt }) => {
                self.status = if attempt > 1 {
                    format!("підключення, спроба {attempt}…")
                } else {
                    "підключення…".into()
                };
                self.update_title();
            }
            UserEvent::Source(SourceEvent::Opened(info)) => {
                eprintln!(
                    "відкрито: {}x{} {}, апаратний пристрій: {}",
                    info.width,
                    info.height,
                    info.codec,
                    info.hw_device.as_deref().unwrap_or("немає")
                );
                self.info = Some(info);
                self.status = "очікування кадру…".into();
                self.update_title();
            }
            UserEvent::Source(SourceEvent::Running) => {
                // Рахувати к/с заново від першого кадру нового сеансу.
                self.shown_since = 0;
                self.title_at = Instant::now();
                self.status.clear();
                self.update_title();
            }
            UserEvent::Source(SourceEvent::Retrying {
                error,
                attempt,
                delay,
            }) => {
                eprintln!(
                    "помилка джерела: {error}; спроба {attempt}, наступна через {:.1} с",
                    delay.as_secs_f64()
                );
                // Кадр у вікні застарів: показуємо, що потік зупинився.
                self.fps = 0.0;
                self.status = format!(
                    "перепідключення через {:.0} с: {error}",
                    delay.as_secs_f64().ceil()
                );
                self.update_title();
            }
            UserEvent::Source(SourceEvent::Failed(e)) => {
                eprintln!("помилка джерела: {e}");
                self.fps = 0.0;
                self.status = format!("помилка: {e}");
                self.update_title();
            }
            UserEvent::Source(SourceEvent::Ended) => {
                self.status = "кінець файлу".into();
                self.update_title();
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::Resized(size) => {
                if let Some(gpu) = self.gpu.as_mut() {
                    gpu.resize(size.width, size.height);
                    gpu.window.request_redraw();
                }
            }
            WindowEvent::RedrawRequested => self.redraw(),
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
            } => match logical_key {
                // F — за фізичною клавішею, щоб працювало на будь-якій розкладці.
                _ if physical_key == PhysicalKey::Code(KeyCode::KeyF) => self.toggle_fullscreen(),
                Key::Named(NamedKey::F11) => self.toggle_fullscreen(),
                Key::Named(NamedKey::Escape) => {
                    if let Some(gpu) = &self.gpu {
                        gpu.window.set_fullscreen(None);
                    }
                }
                _ => {}
            },
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } => {
                let now = Instant::now();
                if self.last_click.is_some_and(|t| now - t <= DOUBLE_CLICK) {
                    self.last_click = None;
                    self.toggle_fullscreen();
                } else {
                    self.last_click = Some(now);
                }
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if self.close_at.is_some_and(|at| Instant::now() >= at) {
            event_loop.exit();
        }
    }
}

fn main() -> ExitCode {
    let args = match args::parse(std::env::args().skip(1)) {
        Ok(Parsed::Run(a)) => a,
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
    let url = match &password {
        Some(p) => rtsp::with_password(&args.source, p),
        None => args.source.clone(),
    };
    if password.is_some()
        && hikview_stream::source::is_rtsp(&args.source)
        && !rtsp::has_user(&args.source)
    {
        eprintln!("увага: HIK_PASS задано, але користувача не вказано (--user або user@ в URL)");
    }
    let masked = rtsp::mask_url(&url);

    let event_loop = match EventLoop::<UserEvent>::with_user_event().build() {
        Ok(l) => l,
        Err(e) => {
            eprintln!("помилка: не вдалося створити цикл подій: {e}");
            return ExitCode::from(1);
        }
    };
    // Перерисовка лише за подіями: новий кадр, зміна розміру.
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();
    let slot = {
        let proxy = proxy.clone();
        Arc::new(FrameSlot::with_notify(move || {
            let _ = proxy.send_event(UserEvent::Frame);
        }))
    };
    let close_at = args
        .seconds
        .map(|s| Instant::now() + Duration::from_secs(s));
    let mut app = App {
        args,
        url,
        masked,
        proxy,
        slot,
        source: None,
        gpu: None,
        info: None,
        status: String::new(),
        last_click: None,
        close_at,
        shown: 0,
        shown_since: 0,
        title_at: Instant::now(),
        fps: 0.0,
        redraw_time: Timing::default(),
        surface_wait: Timing::default(),
        error: None,
    };
    if let Err(e) = event_loop.run_app(&mut app) {
        eprintln!("помилка циклу подій: {e}");
        return ExitCode::from(1);
    }
    if let Some(mut source) = app.source.take() {
        source.stop();
        app.source = Some(source);
    }
    if let Some(e) = &app.error {
        eprintln!("помилка: {e}");
        return ExitCode::from(1);
    }
    println!("{}", app.summary());
    ExitCode::SUCCESS
}
