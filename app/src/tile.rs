//! Плитка сітки: джерело, слот кадру і стан для накладки.

use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use hikview_stream::{Frame, FrameSlot, Source, SourceConfig, SourceEvent, StreamInfo};

use crate::args::{Args, Spec};

/// Без нових кадрів довше цього плитка показує «немає сигналу» (watchdog воркера
/// перепідключить пізніше, за 10 с).
pub const NO_SIGNAL: Duration = Duration::from_secs(3);

/// Стан плитки для накладки.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// У черзі на запуск (поступовий запуск).
    Queued,
    Connecting {
        attempt: u32,
    },
    /// Джерело відкрито, перший кадр ще не прийшов.
    Opened,
    Running,
    Retrying {
        until: Instant,
        error: String,
    },
    Failed(String),
    Ended,
    /// Потоки зупинено, бо вікно згорнуте.
    Paused,
}

pub struct Tile {
    pub spec: Spec,
    /// URL з паролем (лише для FFmpeg).
    url: String,
    pub slot: Arc<FrameSlot<Frame>>,
    source: Option<Source>,
    pub info: Option<StreamInfo>,
    pub state: State,
    /// Час останнього показаного кадру.
    pub last_frame: Option<Instant>,
    pub shown: u64,
    pub shown_since: u64,
    pub fps: f64,
    /// Лічильники зупинених джерел (після паузи), щоб підсумок рахував усі сеанси.
    past_frames: u64,
    past_reconnects: u64,
    past_hw: u64,
    past_sw: u64,
    /// Номер запуску воркера: події старих воркерів (після паузи) відкидаються.
    pub generation: u64,
    /// Кадри, відкинуті слотом, поки плитку не було видно (інша плитка розгорнута):
    /// це не втрати показу, у підсумку їх не рахуємо.
    hidden_from: Option<u64>,
    hidden_dropped: u64,
}

impl Tile {
    pub fn new(spec: Spec, url: String, slot: Arc<FrameSlot<Frame>>) -> Self {
        Self {
            spec,
            url,
            slot,
            source: None,
            info: None,
            state: State::Queued,
            last_frame: None,
            shown: 0,
            shown_since: 0,
            fps: 0.0,
            past_frames: 0,
            past_reconnects: 0,
            past_hw: 0,
            past_sw: 0,
            generation: 0,
            hidden_from: None,
            hidden_dropped: 0,
        }
    }

    /// Запустити воркер. `events` отримує номер запуску і події з потоку воркера.
    pub fn start(&mut self, args: &Args, events: impl Fn(u64, SourceEvent) + Send + 'static) {
        self.generation += 1;
        let generation = self.generation;
        let mut cfg = SourceConfig::new(self.url.clone());
        cfg.hwaccel = args.hwaccel.clone();
        cfg.threads = args.threads;
        cfg.transport = args.transport.clone();
        cfg.timeout = args.timeout;
        // Watchdog має бути довшим за таймаут читання: див. SourceConfig::watchdog.
        cfg.watchdog = cfg.watchdog.max(args.timeout * 2);
        cfg.repeat = args.repeat;
        self.state = State::Connecting { attempt: 1 };
        match Source::spawn(cfg, Arc::clone(&self.slot), move |e| events(generation, e)) {
            Ok(source) => self.source = Some(source),
            Err(e) => self.state = State::Failed(format!("потік джерела не запустився: {e}")),
        }
    }

    /// Зупинити воркер (з очікуванням його потоку).
    pub fn stop(&mut self) {
        if let Some(mut source) = self.source.take() {
            source.stop();
            let st = source.stats();
            self.past_frames += st.frames.load(Relaxed);
            self.past_reconnects += st.reconnects.load(Relaxed);
            self.past_hw += st.hw_frames.load(Relaxed);
            self.past_sw += st.sw_frames.load(Relaxed);
        }
    }

    /// Сигнал зупинки без очікування: потоки всіх плиток зупиняються паралельно.
    pub fn stop_async(&mut self) {
        if let Some(source) = &self.source {
            source.request_stop();
        }
    }

    pub fn apply(&mut self, event: SourceEvent) {
        self.state = match event {
            SourceEvent::Connecting { attempt } => State::Connecting { attempt },
            SourceEvent::Opened(info) => {
                self.info = Some(info);
                State::Opened
            }
            SourceEvent::Running => {
                self.shown_since = 0;
                State::Running
            }
            SourceEvent::Retrying { error, delay, .. } => {
                self.fps = 0.0;
                State::Retrying {
                    until: Instant::now() + delay,
                    error: error.to_string(),
                }
            }
            SourceEvent::Failed(e) => {
                self.fps = 0.0;
                State::Failed(e.to_string())
            }
            SourceEvent::Ended => State::Ended,
        };
    }

    /// Текст стану поверх плитки; `None` — потік іде, накладка не потрібна.
    pub fn status_text(&self, now: Instant) -> Option<String> {
        match &self.state {
            State::Queued => Some("Очікування запуску".into()),
            State::Connecting { attempt: 1 } => Some("Підключення…".into()),
            State::Connecting { attempt } => Some(format!("Підключення, спроба {attempt}…")),
            State::Opened => Some("Очікування кадру…".into()),
            State::Running => self
                .last_frame
                .is_some_and(|t| now.duration_since(t) > NO_SIGNAL)
                .then(|| "Немає сигналу".into()),
            State::Retrying { until, error } => {
                let left = until.saturating_duration_since(now).as_secs_f64().ceil();
                Some(format!("Перепідключення через {left:.0} с\n{error}"))
            }
            State::Failed(e) => Some(format!("Помилка\n{e}")),
            State::Ended => Some("Кінець файлу".into()),
            State::Paused => Some("Пауза".into()),
        }
    }

    /// Кадрів передано воркером і повторних спроб підключення (за всі сеанси).
    pub fn counters(&self) -> (u64, u64) {
        let (f, r) = self.source.as_ref().map_or((0, 0), |s| {
            let st = s.stats();
            (st.frames.load(Relaxed), st.reconnects.load(Relaxed))
        });
        (self.past_frames + f, self.past_reconnects + r)
    }

    /// Плитку сховано (розгорнута інша) або знову видно.
    pub fn set_hidden(&mut self, hidden: bool) {
        let dropped = self.slot.dropped();
        match (hidden, self.hidden_from) {
            (true, None) => self.hidden_from = Some(dropped),
            (false, Some(from)) => {
                self.hidden_dropped += dropped.saturating_sub(from);
                self.hidden_from = None;
            }
            _ => {}
        }
    }

    /// Відкинуто слотом, поки плитку було видно.
    pub fn dropped_visible(&self) -> u64 {
        let dropped = self.slot.dropped();
        let hidden_now = self
            .hidden_from
            .map_or(0, |from| dropped.saturating_sub(from));
        dropped.saturating_sub(self.hidden_dropped + hidden_now)
    }

    /// Чи воркер потрібно запускати знову після паузи: помилку без повторів (наприклад,
    /// невірний пароль) і кінець файлу не повторюємо.
    pub fn restartable(&self) -> bool {
        !matches!(self.state, State::Failed(_) | State::Ended)
    }

    /// Чи накладка цієї плитки змінюється з часом (зворотний відлік, «немає сигналу»).
    pub fn animated(&self) -> bool {
        matches!(self.state, State::Running | State::Retrying { .. })
    }

    /// Режим декодування за фактичними кадрами: декодер може не підтримати потік апаратно.
    pub fn decode_mode(&self) -> String {
        let device = self.info.as_ref().and_then(|i| i.hw_device.as_deref());
        let (hw, sw) = self.source.as_ref().map_or((0, 0), |s| {
            let st = s.stats();
            (st.hw_frames.load(Relaxed), st.sw_frames.load(Relaxed))
        });
        let (hw, sw) = (self.past_hw + hw, self.past_sw + sw);
        match (device, hw, sw) {
            (None, ..) => "програмне".into(),
            (Some(d), 0, 0) => format!("апаратне ({d}), очікування кадрів"),
            (Some(d), _, 0) => format!("апаратне ({d})"),
            (Some(d), 0, _) => format!("програмне ({d} не підтримує потік)"),
            (Some(d), _, _) => format!("змішане ({d}: апаратних {hw}, програмних {sw})"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hikview_stream::StreamError;

    fn tile() -> Tile {
        Tile::new(
            Spec {
                source: "a.mp4".into(),
                label: "a.mp4".into(),
            },
            "a.mp4".into(),
            Arc::new(FrameSlot::new()),
        )
    }

    #[test]
    fn status_follows_events() {
        let mut t = tile();
        let now = Instant::now();
        assert_eq!(t.status_text(now).as_deref(), Some("Очікування запуску"));
        t.apply(SourceEvent::Connecting { attempt: 2 });
        assert_eq!(
            t.status_text(now).as_deref(),
            Some("Підключення, спроба 2…")
        );
        t.apply(SourceEvent::Running);
        t.last_frame = Some(now);
        assert_eq!(t.status_text(now), None);
        assert_eq!(
            t.status_text(now + NO_SIGNAL + Duration::from_millis(1))
                .as_deref(),
            Some("Немає сигналу")
        );
        t.apply(SourceEvent::Retrying {
            error: StreamError::Closed,
            attempt: 1,
            delay: Duration::from_millis(2500),
        });
        let text = t.status_text(Instant::now()).unwrap();
        assert!(text.starts_with("Перепідключення через 3 с\n"), "{text}");
        t.apply(SourceEvent::Failed(StreamError::Auth));
        assert!(t.status_text(now).unwrap().starts_with("Помилка\n"));
    }
}

#[cfg(test)]
mod font_tests {
    /// Усі символи текстів накладки є у вбудованому шрифті (інакше egui малює квадратики).
    #[test]
    fn overlay_text_has_glyphs() {
        let ctx = egui::Context::default();
        // Шрифти завантажуються в першому кадрі.
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| {});
        out.textures_delta.clear();
        let text = "Канал 16 Очікування запуску Підключення, спроба 2… Очікування кадру… \
                    Немає сигналу Перепідключення через 30 с Помилка Кінець файлу Пауза \
                    невірний логін або пароль ліміт сесій їжак ґанок є a.mp4 — «»";
        let font = egui::FontId::proportional(13.0);
        let missing: String =
            ctx.fonts_mut(|f| text.chars().filter(|&c| !f.has_glyph(&font, c)).collect());
        assert!(missing.is_empty(), "немає гліфів: {missing:?}");
    }
}
