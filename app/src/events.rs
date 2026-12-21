//! Події відкритого реєстратора (Фаза 9): фоновий потік `alertStream` з перепідключенням
//! і журнал, що зводить повтори в одну подію.
//!
//! Що надсилає DS-7108NI-Q1 (.54, перевірено 2026-12-21): поки триває рух, `VMD active`
//! того самого каналу щосекунди, без `inactive` наприкінці; коли подій немає — «пульс»
//! `videoloss inactive` без каналу кожні ≈9,3 с. Подія руху приходить, лише якщо в діях на
//! подію реєстратора ввімкнено «Сповістити центр спостереження» (`center`).

use hikview_core::lang::tr;
use hikview_core::trf;
use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use hikview_core::time::RecTime;
use hikview_isapi::{Alert, Client, Config, IsapiError, StreamItem};

/// Подія закінчилась, якщо стільки часу немає повтору.
pub const QUIET: Duration = Duration::from_secs(10);
/// Найбільше подій у журналі: старіші відкидаються.
pub const MAX_EPISODES: usize = 500;
/// Пауза перед перепідключенням: від першої до найбільшої, удвічі після кожної невдачі.
const RETRY_FIRST: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(30);
/// Один запит потоку тримається не довше: потім перепідключення (свіжий Digest, захист від
/// з'єднання, що зависло без помилки).
const STREAM_MAX: Duration = Duration::from_secs(3600);

/// Подія в журналі: повтори `active` того самого типу і каналу без перерви довшої за
/// [`QUIET`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Episode {
    pub channel: Option<u32>,
    pub kind: String,
    /// Місцевий час першого повідомлення (час комп'ютера, як в архіві).
    pub start: RecTime,
    pub first: Instant,
    pub last: Instant,
    /// Реєстратор повідомив кінець (`inactive` цього каналу і типу).
    pub ended: bool,
}

impl Episode {
    /// Чи подія ще триває.
    pub fn active(&self, now: Instant) -> bool {
        !self.ended && now.saturating_duration_since(self.last) < QUIET
    }

    /// Тривалість від першого до останнього повідомлення (не менше 1 с).
    pub fn duration(&self) -> Duration {
        self.last
            .saturating_duration_since(self.first)
            .max(Duration::from_secs(1))
    }
}

/// Журнал подій: нові спереду.
#[derive(Debug, Default)]
pub struct Journal {
    pub episodes: VecDeque<Episode>,
    /// Змінюється з кожною новою подією (для прокрутки панелі вгору).
    pub added: u64,
}

impl Journal {
    /// Врахувати повідомлення реєстратора, що прийшло в `now` (`at` — місцевий час).
    pub fn push(&mut self, alert: &Alert, now: Instant, at: RecTime) {
        let same = |e: &Episode| e.channel == alert.channel && e.kind == alert.kind;
        if !alert.active {
            // «Пульс» (videoloss без каналу) і кінець події: лише закрити відкриту.
            if let Some(e) = self.episodes.iter_mut().find(|e| same(e) && e.active(now)) {
                e.ended = true;
            }
            return;
        }
        if let Some(e) = self.episodes.iter_mut().find(|e| same(e) && e.active(now)) {
            e.last = now;
            return;
        }
        self.episodes.push_front(Episode {
            channel: alert.channel,
            kind: alert.kind.clone(),
            start: at,
            first: now,
            last: now,
            ended: false,
        });
        self.episodes.truncate(MAX_EPISODES);
        self.added += 1;
    }

    /// Чи на каналі зараз є подія.
    pub fn active_on(&self, channel: u32, now: Instant) -> bool {
        // Порядок — за початком, тож тривала подія може стояти за давно закінченими.
        self.episodes
            .iter()
            .any(|e| e.channel == Some(channel) && e.active(now))
    }

    /// Скільки подій триває.
    pub fn active_count(&self, now: Instant) -> usize {
        self.episodes.iter().filter(|e| e.active(now)).count()
    }

    /// Коли наступна подія закінчиться сама (для перемалювання).
    pub fn next_change(&self, now: Instant) -> Option<Instant> {
        self.episodes
            .iter()
            .filter(|e| e.active(now))
            .map(|e| e.last + QUIET)
            .min()
    }
}

/// Тип події українською.
pub fn kind_label(kind: &str) -> String {
    match kind.to_ascii_lowercase().as_str() {
        "vmd" => tr("Рух", "Motion").into(),
        "linedetection" => tr("Перетин лінії", "Line crossing").into(),
        "fielddetection" => tr("Вторгнення в зону", "Intrusion").into(),
        "regionentrance" => tr("Вхід у зону", "Region entrance").into(),
        "regionexiting" => tr("Вихід із зони", "Region exit").into(),
        "scenechangedetection" => tr("Зміна сцени", "Scene change").into(),
        "tamperdetection" | "shelteralarm" => tr("Закриття камери", "Video tampering").into(),
        "facedetection" => tr("Обличчя", "Face").into(),
        "audioexception" => tr("Звук", "Audio").into(),
        "videoloss" => tr("Втрата відео", "Video loss").into(),
        "io" => tr("Тривожний вхід", "Alarm input").into(),
        "diskfull" => tr("Диск заповнено", "Disk full").into(),
        "diskerror" => tr("Помилка диска", "Disk error").into(),
        "recordingfailure" => tr("Збій запису", "Recording failure").into(),
        "illaccess" => tr("Невірний вхід", "Illegal login").into(),
        "ipconflict" => tr("Конфлікт IP", "IP conflict").into(),
        "nicbroken" => tr("Мережа відключена", "Network disconnected").into(),
        "videomismatch" => tr("Невідповідність відео", "Video standard mismatch").into(),
        "badvideo" => tr("Погане відео", "Bad video").into(),
        _ => kind.to_string(),
    }
}

/// Стан з'єднання з потоком подій.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    Connecting,
    Connected,
    /// Обрив: причина і пауза до наступної спроби.
    Lost(String, Duration),
    /// Подальші спроби безглузді (невірний пароль, немає `alertStream`).
    Failed(String),
}

impl Link {
    pub fn text(&self) -> String {
        match self {
            Link::Connecting => tr("Підключення до подій…", "Connecting to events…").into(),
            Link::Connected => tr("Події: підключено", "Events: connected").into(),
            Link::Lost(e, wait) => trf!(
                "Події: обрив ({e}), повтор через {} с",
                "Events: disconnected ({e}), retry in {} s",
                wait.as_secs()
            ),
            Link::Failed(e) => trf!("Події недоступні: {e}", "Events unavailable: {e}"),
        }
    }
}

/// Що фоновий потік передає в головний цикл.
#[derive(Debug, Clone)]
pub enum Message {
    Link(Link),
    Alert(Alert),
}

/// Фоновий потік подій; зупиняється з [`Listener::stop`] чи при скиданні. Прапорець
/// перевіряється, коли приходять дані (на .54 «пульс» кожні ≈10 с) і в паузі між
/// спробами; потік, що чекає відповіді від реєстратора, який мовчить, живе до кінця
/// запиту.
pub struct Listener {
    stop: Arc<AtomicBool>,
}

impl Listener {
    pub fn start(cfg: Config, send: impl Fn(Message) -> bool + Send + 'static) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let spawned = std::thread::Builder::new()
            .name("events".into())
            .spawn(move || guarded(cfg, &flag, &send));
        if let Err(e) = spawned {
            tracing::warn!("події: потік не запустився: {e}");
        }
        Self { stop }
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.stop();
    }
}

/// [`run`] з перехопленням паніки (Фаза 12.2): після неї — повідомлення про обрив і
/// новий запуск через [`PANIC_WAIT`], поки слухача не зупинено.
fn guarded(cfg: Config, stop: &AtomicBool, send: &dyn Fn(Message) -> bool) {
    while !stop.load(Ordering::Relaxed) {
        let Err(p) = hikview_core::panic::catch(|| run(cfg.clone(), stop, send)) else {
            return;
        };
        if !send(Message::Link(Link::Lost(
            trf!("внутрішня помилка: {p}", "internal error: {p}"),
            PANIC_WAIT,
        ))) {
            return;
        }
        let until = Instant::now() + PANIC_WAIT;
        while Instant::now() < until {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
    }
}

/// Пауза перед новим запуском слухача після паніки.
const PANIC_WAIT: Duration = Duration::from_secs(30);

fn run(cfg: Config, stop: &AtomicBool, send: &dyn Fn(Message) -> bool) {
    let client = match Client::new(cfg) {
        Ok(c) => c,
        Err(e) => {
            send(Message::Link(Link::Failed(e.to_string())));
            return;
        }
    };
    let mut wait = RETRY_FIRST;
    while !stop.load(Ordering::Relaxed) {
        if !send(Message::Link(Link::Connecting)) {
            return;
        }
        let mut connected = false;
        let started = Instant::now();
        let result = client.alert_stream(STREAM_MAX, |item| {
            if stop.load(Ordering::Relaxed) {
                return false;
            }
            if !connected {
                connected = true;
                if !send(Message::Link(Link::Connected)) {
                    return false;
                }
            }
            match item {
                StreamItem::Data => true,
                StreamItem::Alert(a) => send(Message::Alert(a)),
            }
        });
        if stop.load(Ordering::Relaxed) {
            return;
        }
        // Пауза скидається лише після з'єднання, що протрималось: реєстратор, який
        // відповідає і одразу закриває (ліміт підписників), не опитується щосекунди.
        if connected && started.elapsed() >= Duration::from_secs(60) {
            wait = RETRY_FIRST;
        }
        let reason = match result {
            // Невірний пароль: повтори наближали б блокування користувача.
            Err(e @ (IsapiError::Unauthorized | IsapiError::NotSupported(_))) => {
                send(Message::Link(Link::Failed(e.to_string())));
                return;
            }
            Err(IsapiError::Timeout(_)) if started.elapsed() >= STREAM_MAX => {
                // Запит тримався STREAM_MAX: одразу знову.
                continue;
            }
            // Таймаут підключення чи обрив (TCP keepalive) — той самий тип помилки, але
            // текст з тривалістю STREAM_MAX тут неправдивий.
            Err(IsapiError::Timeout(_)) => tr("немає відповіді", "no response").into(),
            Err(e) => e.to_string(),
            Ok(()) => tr(
                "реєстратор закрив з'єднання",
                "the recorder closed the connection",
            )
            .into(),
        };
        tracing::info!("події: {reason}; повтор через {} с", wait.as_secs());
        if !send(Message::Link(Link::Lost(reason, wait))) {
            return;
        }
        let until = Instant::now() + wait;
        while Instant::now() < until {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        wait = (wait * 2).min(RETRY_MAX);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alert(channel: Option<u32>, kind: &str, active: bool) -> Alert {
        Alert {
            channel,
            kind: kind.into(),
            active,
            time: None,
            description: None,
        }
    }

    fn at(s: i64) -> RecTime {
        RecTime::from_seconds(s)
    }

    /// Як на .54: рух каналу 2 щосекунди 5 с, пауза 6 с, знову; між ними — канал 4.
    #[test]
    fn repeats_make_one_episode() {
        let t0 = Instant::now();
        let s = Duration::from_secs;
        let mut j = Journal::default();
        for i in 0..5 {
            j.push(&alert(Some(2), "VMD", true), t0 + s(i), at(i as i64));
            j.push(&alert(Some(4), "VMD", true), t0 + s(i), at(i as i64));
        }
        // «Пульс» нічого не додає і не закриває рух.
        j.push(&alert(None, "videoloss", false), t0 + s(5), at(5));
        for i in 10..20 {
            j.push(&alert(Some(2), "VMD", true), t0 + s(i), at(i as i64));
        }
        assert_eq!(j.episodes.len(), 2, "{:?}", j.episodes);
        let on = |c| j.episodes.iter().find(|e| e.channel == Some(c)).unwrap();
        assert_eq!(on(2).start, at(0));
        assert_eq!(on(2).duration(), s(19));
        assert_eq!(on(4).duration(), s(4));
        let now = t0 + s(19);
        assert!(j.active_on(2, now));
        assert!(!j.active_on(4, now), "канал 4 мовчить 15 с");
        assert_eq!(j.next_change(now), Some(t0 + s(29)));
        // Після 10 с тиші — нова подія.
        j.push(&alert(Some(2), "VMD", true), t0 + s(40), at(40));
        assert_eq!(j.episodes.len(), 3);
        assert_eq!(j.added, 3);
    }

    #[test]
    fn inactive_ends_and_types_differ() {
        let t0 = Instant::now();
        let mut j = Journal::default();
        j.push(&alert(Some(1), "linedetection", true), t0, at(0));
        j.push(&alert(Some(1), "VMD", true), t0, at(0));
        assert_eq!(j.episodes.len(), 2);
        j.push(&alert(Some(1), "linedetection", false), t0, at(0));
        assert!(j.episodes[1].ended);
        assert!(j.active_on(1, t0), "рух на каналі 1 ще триває");
    }

    #[test]
    fn journal_is_bounded() {
        let t0 = Instant::now();
        let mut j = Journal::default();
        for i in 0..(MAX_EPISODES as u32 + 20) {
            j.push(&alert(Some(i), "VMD", true), t0, at(0));
        }
        assert_eq!(j.episodes.len(), MAX_EPISODES);
        assert_eq!(j.episodes[0].channel, Some(MAX_EPISODES as u32 + 19));
    }

    #[test]
    fn labels() {
        assert_eq!(kind_label("VMD"), "Рух");
        assert_eq!(kind_label("linedetection"), "Перетин лінії");
        assert_eq!(kind_label("somethingNew"), "somethingNew");
    }
}
