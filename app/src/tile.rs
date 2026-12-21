//! Плитка сітки: субпотік і, для камер реєстратора, основний потік розгорнутої плитки.

use hikview_core::lang::tr;
use hikview_core::trf;
use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;
use std::time::{Duration, Instant};

use hikview_stream::{
    Frame, FrameSlot, Source, SourceConfig, SourceEvent, Stamped, StreamError, StreamInfo,
};

use crate::args::Spec;

/// Без нових кадрів довше цього плитка показує «немає сигналу» (watchdog воркера
/// перепідключить пізніше, за 10 с).
pub const NO_SIGNAL: Duration = Duration::from_secs(3);

/// Який потік плитки.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Sub,
    Main,
}

/// Стан потоку для накладки.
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
    /// Потік не запущено (основний потік поза розгортанням; субпотік, зупинений,
    /// щоб звільнити сесію реєстратора для основного).
    Idle,
}

/// Лічильники воркера.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counters {
    pub frames: u64,
    pub reconnects: u64,
    pub hw: u64,
    pub sw: u64,
    pub bytes: u64,
}

impl std::ops::Add for Counters {
    type Output = Self;
    fn add(self, o: Self) -> Self {
        Self {
            frames: self.frames + o.frames,
            reconnects: self.reconnects + o.reconnects,
            hw: self.hw + o.hw,
            sw: self.sw + o.sw,
            bytes: self.bytes + o.bytes,
        }
    }
}

/// Один потік плитки: воркер, слот кадру, стан.
pub struct Feed {
    /// URL з паролем (лише для FFmpeg).
    url: String,
    pub slot: Arc<FrameSlot<Frame>>,
    source: Option<Source>,
    /// Зупинені без очікування воркери: їх потоки завершуються у фоні, щоб не
    /// блокувати вікно; лічильники додаються, коли потік завершиться.
    retired: Vec<Source>,
    pub info: Option<StreamInfo>,
    pub state: State,
    /// Номер запуску воркера: події старих воркерів відкидаються.
    pub generation: u64,
    /// Лічильники зупинених воркерів, щоб підсумок рахував усі сеанси.
    past: Counters,
    /// Показано кадрів цього потоку.
    pub shown: u64,
    /// Кадри, відкинуті слотом, поки потік не було видно: це не втрати показу.
    hidden_from: Option<u64>,
    hidden_dropped: u64,
}

impl Feed {
    pub fn new(url: String, slot: Arc<FrameSlot<Frame>>, state: State) -> Self {
        Self {
            url,
            slot,
            source: None,
            retired: Vec::new(),
            info: None,
            state,
            generation: 0,
            past: Counters::default(),
            shown: 0,
            hidden_from: None,
            hidden_dropped: 0,
        }
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    /// Запустити воркер. `events` отримує номер запуску і події з потоку воркера.
    pub fn start(&mut self, cfg: SourceConfig, events: impl Fn(u64, SourceEvent) + Send + 'static) {
        self.stop_detached();
        // Номер унікальний на весь процес: після зміни пристрою плитки з тими самими
        // номерами не приймуть подій воркерів попереднього пристрою.
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let generation = NEXT
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .max(self.generation + 1);
        self.generation = generation;
        self.state = State::Connecting { attempt: 1 };
        match Source::spawn(cfg, Arc::clone(&self.slot), move |e| events(generation, e)) {
            Ok(source) => self.source = Some(source),
            Err(e) => {
                self.state = State::Failed(trf!(
                    "потік джерела не запустився: {e}",
                    "the source stream did not start: {e}"
                ))
            }
        }
    }

    pub fn running(&self) -> bool {
        self.source.is_some()
    }

    /// Запущений воркер (для команд архіву і позиції).
    pub fn source(&self) -> Option<&Source> {
        self.source.as_ref()
    }

    /// Зупинити воркер (з очікуванням його потоку і зупинених раніше).
    pub fn stop(&mut self) {
        self.stop_detached();
        for mut source in self.retired.drain(..) {
            source.stop();
            self.past = self.past + read(&source);
        }
    }

    /// Зупинити воркер без очікування: для дій користувача, щоб вікно не завмирало,
    /// поки FFmpeg завершує відкриття чи створення декодера.
    pub fn stop_detached(&mut self) {
        if let Some(source) = self.source.take() {
            source.request_stop();
            self.retired.push(source);
        }
    }

    /// Прибрати зупинені воркери, чиї потоки вже завершилися.
    pub fn reap(&mut self) {
        let (done, alive): (Vec<_>, Vec<_>) = self.retired.drain(..).partition(Source::is_finished);
        self.retired = alive;
        for mut source in done {
            source.stop();
            self.past = self.past + read(&source);
        }
    }

    /// Чи є зупинені воркери, що ще завершуються.
    pub fn retiring(&self) -> bool {
        !self.retired.is_empty()
    }

    /// Сигнал зупинки без очікування: потоки всіх плиток зупиняються паралельно.
    pub fn stop_async(&self) {
        for source in self.source.iter().chain(&self.retired) {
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
            SourceEvent::Running => State::Running,
            SourceEvent::Retrying { error, delay, .. } => State::Retrying {
                until: Instant::now() + delay,
                error: error.to_string(),
            },
            SourceEvent::Failed(e) => State::Failed(e.to_string()),
            SourceEvent::Ended => State::Ended,
        };
    }

    /// Лічильники за всі сеанси.
    pub fn counters(&self) -> Counters {
        self.source
            .iter()
            .chain(&self.retired)
            .fold(self.past, |c, s| c + read(s))
    }

    /// Потік сховано (розгорнута інша плитка або показується основний потік) або знову видно.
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

    /// Відкинуто слотом, поки потік було видно.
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

    /// Режим декодування за фактичними кадрами: декодер може не підтримати потік апаратно.
    pub fn decode_mode(&self) -> String {
        let device = self.info.as_ref().and_then(|i| i.hw_device.as_deref());
        let Counters { hw, sw, .. } = self.counters();
        match (device, hw, sw) {
            (None, ..) => tr("програмне", "software").into(),
            (Some(d), 0, 0) => trf!(
                "апаратне ({d}), очікування кадрів",
                "hardware ({d}), waiting for frames"
            ),
            (Some(d), _, 0) => trf!("апаратне ({d})", "hardware ({d})"),
            (Some(d), 0, _) => trf!(
                "програмне ({d} не підтримує потік)",
                "software ({d} does not support the stream)"
            ),
            (Some(d), _, _) => trf!(
                "змішане ({d}: апаратних {hw}, програмних {sw})",
                "mixed ({d}: {hw} hardware, {sw} software)"
            ),
        }
    }
}

fn read(source: &Source) -> Counters {
    let st = source.stats();
    Counters {
        frames: st.frames.load(Relaxed),
        reconnects: st.reconnects.load(Relaxed),
        hw: st.hw_frames.load(Relaxed),
        sw: st.sw_frames.load(Relaxed),
        bytes: st.bytes.load(Relaxed),
    }
}

/// Що робити після події основного потоку (вирішує плитка, виконує застосунок).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MainAction {
    None,
    /// Реєстратор відмовив через ліміт сесій: зупинити субпотік цієї плитки,
    /// щоб звільнити сесію; основний потік повторить спробу сам.
    ReleaseSub,
    /// Основний потік недоступний: зупинити його і повернути субпотік.
    GiveUp,
    /// Основний потік перепідключається, а субпотік зупинено заради сесії:
    /// повернути субпотік, щоб плитка показувала живе відео; основний потік
    /// продовжує спроби.
    RestoreSub,
}

pub struct Tile {
    pub spec: Spec,
    pub sub: Feed,
    /// Основний потік (лише для камер реєстратора, показаних субпотоком).
    pub main: Option<Feed>,
    /// Основний потік показується (прийшов його кадр і він не перепідключається).
    pub main_live: bool,
    /// Субпотік зупинено, щоб звільнити сесію для основного.
    pub sub_released: bool,
    /// Субпотік уже зупиняли заради сесії під час цього розгортання: удруге не зупиняємо.
    pub released_once: bool,
    /// Чому основний потік недоступний (показується, поки плитка розгорнута).
    pub main_notice: Option<String>,
    /// Коли попрошено основний потік і скільки чекали його першого кадру.
    pub main_requested: Option<Instant>,
    pub transitions: Vec<Duration>,
    /// Час останнього показаного кадру.
    pub last_frame: Option<Instant>,
    /// Останній показаний кадр (для стоп-кадру).
    pub image: Option<Arc<Stamped<Frame>>>,
    pub shown_since: u64,
    pub fps: f64,
    /// Бітрейт показуваного потоку, кбіт/с, і байти на початку вимірювання.
    pub kbps: f64,
    rate_from: Option<(Kind, u64)>,
}

impl Tile {
    pub fn new(spec: Spec, sub: Feed, main: Option<Feed>) -> Self {
        Self {
            spec,
            sub,
            main,
            main_live: false,
            sub_released: false,
            released_once: false,
            main_notice: None,
            main_requested: None,
            transitions: Vec::new(),
            last_frame: None,
            image: None,
            shown_since: 0,
            fps: 0.0,
            kbps: 0.0,
            rate_from: None,
        }
    }

    pub fn feed(&self, kind: Kind) -> Option<&Feed> {
        match kind {
            Kind::Sub => Some(&self.sub),
            Kind::Main => self.main.as_ref(),
        }
    }

    pub fn feed_mut(&mut self, kind: Kind) -> Option<&mut Feed> {
        match kind {
            Kind::Sub => Some(&mut self.sub),
            Kind::Main => self.main.as_mut(),
        }
    }

    /// Потік, чиї кадри зараз на екрані.
    pub fn shown_kind(&self) -> Kind {
        if self.main_live || self.sub_released {
            Kind::Main
        } else {
            Kind::Sub
        }
    }

    pub fn shown_feed(&self) -> &Feed {
        self.feed(self.shown_kind()).unwrap_or(&self.sub)
    }

    /// Подія основного потоку: оновити стан і вирішити, що робити далі.
    pub fn apply_main(&mut self, event: SourceEvent) -> MainAction {
        let action = match &event {
            SourceEvent::Failed(_) | SourceEvent::Ended => MainAction::GiveUp,
            // Відмова через ліміт сесій до показу: один раз звільняємо сесію субпотоку,
            // удруге — здаємося.
            SourceEvent::Retrying {
                error: StreamError::SessionLimit,
                ..
            } if !self.main_live => {
                if self.released_once {
                    MainAction::GiveUp
                } else {
                    MainAction::ReleaseSub
                }
            }
            // Будь-яке інше перепідключення без субпотоку — повернути субпотік.
            SourceEvent::Retrying { .. } if self.sub_released => MainAction::RestoreSub,
            _ => MainAction::None,
        };
        if let MainAction::GiveUp = action {
            let reason = match &event {
                SourceEvent::Retrying { error, .. } => error.to_string(),
                SourceEvent::Failed(e) => e.to_string(),
                _ => tr("потік закінчився", "the stream ended").into(),
            };
            self.main_notice = Some(trf!(
                "Основний потік недоступний: {reason}",
                "Main stream unavailable: {reason}"
            ));
        }
        let leaves_running = !matches!(event, SourceEvent::Running);
        if let Some(main) = self.main.as_mut() {
            main.apply(event);
        }
        if leaves_running {
            if let Some(main) = self.main.as_ref() {
                // Кадр, що встиг потрапити в слот перед обривом, уже застарів.
                let _ = main.slot.take();
            }
            if self.main_live {
                // Основний потік перепідключається: поки що показуємо субпотік.
                self.main_live = false;
                self.sub.set_hidden(false);
            }
        }
        action
    }

    /// Прийшов перший кадр основного потоку після запиту: тепер показуємо його.
    pub fn main_frame_shown(&mut self, now: Instant) -> Option<Duration> {
        if self.main_live {
            return None;
        }
        self.main_live = true;
        self.sub.set_hidden(true);
        let waited = self.main_requested.take().map(|t| now - t);
        if let Some(w) = waited {
            self.transitions.push(w);
        }
        waited
    }

    /// Текст стану поверх плитки; `None` — потік іде, накладка не потрібна.
    pub fn status_text(&self, now: Instant) -> Option<String> {
        let feed = self.shown_feed();
        match &feed.state {
            State::Queued => Some(tr("Очікування запуску", "Waiting to start").into()),
            State::Connecting { attempt: 1 } => Some(tr("Підключення…", "Connecting…").into()),
            State::Connecting { attempt } => Some(trf!(
                "Підключення, спроба {attempt}…",
                "Connecting, attempt {attempt}…"
            )),
            State::Opened => Some(tr("Очікування кадру…", "Waiting for a frame…").into()),
            State::Running => self
                .last_frame
                .is_some_and(|t| now.duration_since(t) > NO_SIGNAL)
                .then(|| tr("Немає сигналу", "No signal").into()),
            State::Retrying { until, error } => {
                let left = until.saturating_duration_since(now).as_secs_f64().ceil();
                Some(trf!(
                    "Перепідключення через {left:.0} с\n{error}",
                    "Reconnecting in {left:.0} s\n{error}"
                ))
            }
            State::Failed(e) => Some(trf!("Помилка\n{e}", "Error\n{e}")),
            State::Ended => Some(tr("Кінець файлу", "End of file").into()),
            State::Paused => Some(tr("Пауза", "Paused").into()),
            State::Idle => None,
        }
    }

    /// Короткий стан для списку камер і чи потребує він уваги (помилка, немає сигналу).
    /// «Немає сигналу» — лише для видимої плитки (`visible`): час останнього кадру
    /// оновлюється, коли кадр показано.
    pub fn short_state(&self, now: Instant, visible: bool) -> (&'static str, bool) {
        let state = match &self.shown_feed().state {
            State::Running
                if visible
                    && self
                        .last_frame
                        .is_some_and(|t| now.duration_since(t) > NO_SIGNAL) =>
            {
                tr("немає сигналу", "no signal")
            }
            State::Running => tr("відео", "video"),
            State::Queued | State::Connecting { .. } | State::Opened => {
                tr("підключення", "connecting")
            }
            State::Retrying { .. } => tr("перепідключення", "reconnecting"),
            State::Failed(_) => tr("помилка", "error"),
            State::Ended => tr("кінець", "end"),
            State::Paused => tr("пауза", "paused"),
            State::Idle => "—",
        };
        (
            state,
            state == tr("немає сигналу", "no signal") || state == tr("помилка", "error"),
        )
    }

    /// Напис у куті розгорнутої плитки про основний потік, поки показується субпотік.
    pub fn main_badge(&self, now: Instant) -> Option<String> {
        if let Some(notice) = &self.main_notice {
            return Some(notice.clone());
        }
        let main = self.main.as_ref().filter(|m| m.running())?;
        if self.main_live || self.sub_released {
            return None;
        }
        Some(match &main.state {
            State::Retrying { until, .. } => {
                let left = until.saturating_duration_since(now).as_secs_f64().ceil();
                trf!(
                    "Основний потік: перепідключення через {left:.0} с",
                    "Main stream: reconnecting in {left:.0} s"
                )
            }
            _ => tr("Основний потік: підключення…", "Main stream: connecting…").into(),
        })
    }

    /// Чи накладка цієї плитки змінюється з часом (зворотний відлік, «немає сигналу»).
    pub fn animated(&self) -> bool {
        let busy = |f: &Feed| matches!(f.state, State::Running | State::Retrying { .. });
        busy(&self.sub) || self.main.as_ref().is_some_and(|m| m.running() && busy(m))
    }

    /// Оновити бітрейт показуваного потоку; викликається раз на період `elapsed`.
    pub fn update_rate(&mut self, elapsed: Duration) {
        let kind = self.shown_kind();
        let bytes = self.shown_feed().counters().bytes;
        self.kbps = match self.rate_from {
            Some((k, from)) if k == kind && bytes >= from => {
                (bytes - from) as f64 * 8.0 / 1000.0 / elapsed.as_secs_f64()
            }
            _ => 0.0,
        };
        self.rate_from = Some((kind, bytes));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tile(main: bool) -> Tile {
        let feed = |url: &str, state| Feed::new(url.into(), Arc::new(FrameSlot::new()), state);
        Tile::new(
            Spec {
                source: "a.mp4".into(),
                label: "a.mp4".into(),
                main: None,
                channel: None,
            },
            feed("sub", State::Queued),
            main.then(|| feed("main", State::Idle)),
        )
    }

    #[test]
    fn status_follows_events() {
        let mut t = tile(false);
        let now = Instant::now();
        assert_eq!(t.status_text(now).as_deref(), Some("Очікування запуску"));
        t.sub.apply(SourceEvent::Connecting { attempt: 2 });
        assert_eq!(
            t.status_text(now).as_deref(),
            Some("Підключення, спроба 2…")
        );
        t.sub.apply(SourceEvent::Running);
        t.last_frame = Some(now);
        assert_eq!(t.status_text(now), None);
        assert_eq!(
            t.status_text(now + NO_SIGNAL + Duration::from_millis(1))
                .as_deref(),
            Some("Немає сигналу")
        );
        t.sub.apply(SourceEvent::Retrying {
            error: StreamError::Closed,
            attempt: 1,
            delay: Duration::from_millis(2500),
        });
        let text = t.status_text(Instant::now()).unwrap();
        assert!(text.starts_with("Перепідключення через 3 с\n"), "{text}");
        t.sub.apply(SourceEvent::Failed(StreamError::Auth));
        assert!(t.status_text(now).unwrap().starts_with("Помилка\n"));
    }

    #[test]
    fn main_takes_over_after_first_frame_and_falls_back_on_reconnect() {
        let mut t = tile(true);
        let now = Instant::now();
        t.sub.apply(SourceEvent::Running);
        t.main_requested = Some(now);
        assert_eq!(t.shown_kind(), Kind::Sub);
        assert_eq!(t.apply_main(SourceEvent::Running), MainAction::None);
        // До першого кадру основного потоку показується субпотік.
        assert_eq!(t.shown_kind(), Kind::Sub);
        let waited = t.main_frame_shown(now + Duration::from_millis(700));
        assert_eq!(waited, Some(Duration::from_millis(700)));
        assert_eq!(t.shown_kind(), Kind::Main);
        assert_eq!(t.main_frame_shown(now), None, "перехід рахується один раз");
        // Основний потік перепідключається — знову субпотік, без повідомлення.
        let action = t.apply_main(SourceEvent::Retrying {
            error: StreamError::Closed,
            attempt: 1,
            delay: Duration::from_secs(1),
        });
        assert_eq!(action, MainAction::None);
        assert_eq!(t.shown_kind(), Kind::Sub);
        assert!(t.main_notice.is_none());
    }

    #[test]
    fn session_limit_releases_sub_then_gives_up() {
        let mut t = tile(true);
        let limit = || SourceEvent::Retrying {
            error: StreamError::SessionLimit,
            attempt: 1,
            delay: Duration::from_secs(1),
        };
        assert_eq!(t.apply_main(limit()), MainAction::ReleaseSub);
        t.sub_released = true;
        t.released_once = true;
        assert_eq!(t.apply_main(limit()), MainAction::GiveUp);
        let notice = t.main_notice.clone().unwrap();
        assert!(notice.contains("немає вільних сесій"), "{notice}");
    }

    #[test]
    fn reconnect_without_sub_restores_sub_once() {
        let mut t = tile(true);
        t.sub_released = true;
        t.released_once = true;
        let action = t.apply_main(SourceEvent::Retrying {
            error: StreamError::Timeout(Duration::from_secs(5)),
            attempt: 1,
            delay: Duration::from_secs(1),
        });
        assert_eq!(action, MainAction::RestoreSub);
        // Після відновлення субпотоку повторна відмова за ліміт сесій — здатися,
        // а не зупиняти субпотік знову.
        t.sub_released = false;
        let action = t.apply_main(SourceEvent::Retrying {
            error: StreamError::SessionLimit,
            attempt: 2,
            delay: Duration::from_secs(1),
        });
        assert_eq!(action, MainAction::GiveUp);
    }

    #[test]
    fn main_failure_gives_up_with_reason() {
        let mut t = tile(true);
        assert_eq!(
            t.apply_main(SourceEvent::Failed(StreamError::Auth)),
            MainAction::GiveUp
        );
        assert!(
            t.main_notice
                .as_deref()
                .unwrap()
                .contains("невірний логін або пароль")
        );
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
                    Основний потік: підключення… недоступний 2560x1440 hevc к/с кбіт/с · \
                    невірний логін або пароль ліміт сесій їжак ґанок є a.mp4 — «»";
        let font = egui::FontId::proportional(13.0);
        let missing: String =
            ctx.fonts_mut(|f| text.chars().filter(|&c| !f.has_glyph(&font, c)).collect());
        assert!(missing.is_empty(), "немає гліфів: {missing:?}");
    }
}
