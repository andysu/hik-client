//! HikView: нативний клієнт для реєстраторів Hikvision.
//!
//! Фаза 4: сітка камер (з 8.4.1 — до 32, розкладки, порядок і галки). Фаза 5: розгорнута плитка камери реєстратора
//! перемикається на основний потік. Фаза 7.2: архів розгорнутої камери з шкалою часу.
//!   HIK_PASS=... hikview --host IP --user USER --channels 1-16 --stream sub
//!   hikview a.mp4 b.mp4 c.mp4 --loop

mod archive;
mod args;
mod capture;
mod context_menu;
mod devices_ui;
mod diagnose;
mod events;
mod gpu;
mod grid;
mod hc_check;
mod hikconnect_ui;
mod icons;
mod install;
mod locale;
mod log;
mod menu;
mod palette;
mod recorder;
mod relay_source;
mod secrets;
mod stats;
mod tile;
mod timeline;
mod update;
mod wake;

use std::collections::VecDeque;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use hikview_core::lang::tr;
use hikview_core::rtsp;
use hikview_core::time::RecTime;
use hikview_core::trf;
use hikview_render::{Rect, grid as grid_cells};
use hikview_stream::{
    Archive, Control, FrameSlot, NalInput, SourceConfig, SourceEvent, Speed, Step, StreamError,
};
use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{ElementState, KeyEvent, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};
use winit::window::{Fullscreen, Window, WindowId};

use archive::{ArchiveView, Search, SearchResult, Start};
use args::{Args, Parsed};
use gpu::{Gpu, Overlay};
use grid::Dir;
use hikview_core::ui_state::{self, DeviceView, Layout, UiState};
use tile::{Feed, Kind, MainAction, State, Tile};

/// Відступ підпису і стану від країв плитки, логічні пікселі.
const LABEL_MARGIN: f32 = 4.0;
/// Розмір тексту стану в списку камер (точки): не менше мінімуму macOS у 10 pt.
const STATE_SIZE: f32 = 11.0;

/// Повідомлення угорі посередині вікна на підкладці, поверх панелей.
fn draw_notice(ctx: &egui::Context, text: &str) {
    let pal = palette::of_ctx(ctx);
    let screen = ctx.viewport_rect();
    let painter = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Tooltip,
        egui::Id::unique("notice"),
    ));
    let galley = painter.layout(
        text.to_string(),
        egui::FontId::proportional(13.0),
        pal.text,
        (screen.width() - 48.0).clamp(1.0, 720.0),
    );
    let pad = egui::vec2(10.0, 6.0);
    let size = galley.size() + 2.0 * pad;
    let plate = egui::Rect::from_min_size(
        egui::pos2(
            screen.center().x - size.x / 2.0,
            screen.top() + TOOLBAR_ZONE,
        ),
        size,
    );
    painter.rect_filled(plate, 4.0, pal.plate);
    painter.galley(plate.min + pad, galley, pal.text);
}

/// Лише основний модифікатор: Command на macOS, Control на інших ОС.
fn primary_chord(m: ModifiersState) -> bool {
    if cfg!(target_os = "macos") {
        m == ModifiersState::SUPER
    } else {
        m == ModifiersState::CONTROL
    }
}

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
/// Зсув курсора з натиснутою кнопкою, після якого починається перетягування плитки,
/// логічні пікселі: менший зсув — звичайний клік.
const DRAG_START: f64 = 4.0;
/// Як часто перевіряти, чи завершилися потоки зупинених воркерів.
const REAP: Duration = Duration::from_millis(100);
/// Як часто оновлювати накладку без нових кадрів (зворотний відлік, «немає сигналу»).
const TICK: Duration = Duration::from_millis(500);

/// Другий клік протягом [`DOUBLE_CLICK`] після `last`. `tile` — `Some(плитка)`: лише
/// по тій самій плитці; `None` — будь-де (архів: подвійний клік — пуск/пауза).
fn is_double(
    last: Option<(Instant, Option<usize>)>,
    now: Instant,
    tile: Option<Option<usize>>,
) -> bool {
    last.is_some_and(|(t, prev)| {
        now.saturating_duration_since(t) <= DOUBLE_CLICK && tile.is_none_or(|h| h == prev)
    })
}

/// Дія, вибрана кнопкою чи кліком у накладці `egui`; виконується після кадру.
#[derive(Debug, Clone, Copy, PartialEq)]
enum UiAction {
    /// Архів: доба назад (-1) чи вперед (+1).
    Day(i64),
    /// Архів: сьогоднішня доба.
    Today,
    /// Архів: масштаб смуги.
    Zoom,
    /// Архів: перемотка на час (мс).
    Seek(i64),
    /// Архів: перемотка відносно позиції (мс; від'ємне — назад).
    Jump(i64),
    /// Архів: швидкість.
    ArchiveSpeed(Speed),
    /// Архів: назад до живого відео.
    ExitArchive,
    /// Архів: попередня (-1) чи наступна (+1) камера з тим самим часом.
    ArchiveCamera(i64),
    /// Архів: перейти до часу доби (мс від початку доби).
    GotoTime(i64),
    /// Архів: показати чи сховати список записів за добу.
    ToggleRecords,
    /// Показати чи сховати список камер.
    ToggleList,
    /// Показати чи сховати панель подій.
    ToggleEvents,
    /// Архів камери плитки з моменту події (за 5 с до початку).
    EventArchive(usize, RecTime),
    /// Розкладка сітки («Розмістити» — `Layout::Auto`).
    SetLayout(Layout),
    /// Галка камери в списку: показувати (і запускати потік) чи ні.
    SetOn(usize, bool),
    /// Сторінка сітки назад (-1) чи вперед (+1).
    Page(i64),
    Select(usize),
    Maximize(usize),
    ToggleMaximize,
    /// Архів камери плитки.
    Archive(usize),
    ToggleInfo,
    Fullscreen,
    /// Розгорнута камера: попередня (-1) чи наступна (+1).
    Step(i64),
    /// Назад до списку пристроїв.
    Devices,
    /// Стоп-кадр вибраної камери.
    Snapshot,
    /// Архів: пауза і продовження.
    ArchivePause,
    /// Архів: крок на паузі.
    ArchiveStep(Step),
    /// Архів: зберегти фрагмент відео навколо позиції.
    SaveClip,
    /// Скасувати збереження відео.
    CancelClip,
    /// «Меню».
    Menu(menu::MenuAction),
    /// Закрито вікно «Про HikView».
    CloseAbout,
    /// Вибір у вікні «Оновлення» (14.U.5).
    Update(update::WindowAction),
    /// Закрито контекстне меню плитки.
    CloseContext,
}

/// Скільки повідомлення («Стоп-кадр збережено…») лишається поверх вікна.
const NOTICE: Duration = Duration::from_secs(5);

/// Скільки верхня панель лишається після останнього руху миші.
const TOOLBAR_HIDE: Duration = Duration::from_secs(3);
/// Відступ списку камер від верху вікна (точки): під верхньою панеллю.
const TOOLBAR_ZONE: f32 = 52.0;

/// Події з потоків джерел у головний цикл.
enum UserEvent {
    /// У слоті потоку плитки новий кадр.
    Frame(usize, Kind),
    /// Подія воркера потоку плитки з номером його запуску.
    Source(usize, Kind, u64, SourceEvent),
    /// Новий кадр архіву.
    ArchiveFrame,
    /// Подія воркера архіву з номером його запуску.
    Archive(u64, SourceEvent),
    /// Результат пошуку відрізків з номером пошуку.
    Search(u64, SearchResult),
    /// Результат фонової дії екрана пристроїв.
    Devices(DevEvent),
    /// Повідомлення поверх вікна (збережено стоп-кадр, помилка збереження).
    Notice(String),
    /// Збереження відео просунулося (перемалювати панель архіву).
    ClipProgress,
    /// Збереження відео закінчилося: повідомлення.
    ClipDone(String),
    /// Системна тема Linux (з GNOME): `true` — темна.
    SystemTheme(bool),
    /// Потік подій реєстратора з номером його запуску (Фаза 9).
    Events(u64, events::Message),
    /// Система прокинулася після сну такої тривалості (Фаза 12.4).
    Woke(Duration),
    /// Драйвер втратив пристрій GPU (Фаза 12.5).
    GpuLost(String),
    /// Час записати показники процесу (Фаза 12.7).
    Stats,
    /// Перевірка оновлень закінчилася (`true` — запущена з меню), 14.U.4.
    Update(bool, update::Outcome),
    /// Завантаження оновлення просунулося (перемалювати вікно).
    UpdateProgress,
    /// Завантаження і встановлення оновлення закінчилося (14.U.5).
    UpdateInstalled(Result<install::Done, String>),
}

/// Фонове збереження фрагмента архіву.
struct ClipJob {
    cancel: Arc<AtomicBool>,
    /// Завантажено байтів відрізка.
    bytes: Arc<AtomicU64>,
    /// Завантаження скінчилося, іде перепакування в MP4.
    remuxing: Arc<AtomicBool>,
}

/// Результати фонових дій екрана пристроїв (мережа, сховище паролів).
enum DevEvent {
    /// Перевірка підключення з форми.
    Checked {
        token: u64,
        id: Option<String>,
        result: Result<String, String>,
    },
    /// Пристрій опитано: можна відкривати перегляд.
    Opened {
        id: String,
        args: Box<Args>,
        password: String,
        remember: Remember,
        /// Опис пристрою або помилка ISAPI (не фатальна).
        info: Result<String, String>,
    },
    /// Потрібен пароль: його немає, сховище недоступне або він невірний.
    NeedPassword { id: String, reason: String },
    /// Пристрій не відповідає: перегляд не відкрито.
    Unreachable { id: String, message: String },
    /// Пристрій відкрито через ретранслятор Hik-Connect (Фаза 11.9.4).
    OpenedRelay {
        id: String,
        view: Box<relay_source::RelayView>,
        channels: Vec<hikview_hikconnect::relay::RelayChannel>,
        /// Нова сесія акаунта для сховища (акаунт, секрет).
        session: Option<(String, String)>,
    },
    /// Через ретранслятор не відкрито; `address` — чому не вдалося за адресою, якщо пробували.
    RelayFailed {
        id: String,
        message: String,
        address: Option<String>,
        session: Option<(String, String)>,
    },
    /// Результат перевірки через Hik-Connect; `session` — нова сесія акаунта (секрет для
    /// сховища), якщо її оновлено.
    RelayChecked {
        token: u64,
        result: Result<String, String>,
        /// Акаунт, для якого отримано сесію, і сесія.
        session: Option<(String, String)>,
    },
    /// Пароль збережено (або лише на час роботи).
    SecretSaved {
        /// «Пароль» або «Код перевірки».
        what: &'static str,
        name: String,
        saved: secrets::Saved,
    },
    /// Пароль видалено зі сховища (або ні).
    SecretRemoved {
        name: String,
        result: Result<(), String>,
    },
    /// Вхід в акаунт Hik-Connect і список його пристроїв.
    HikConnect(Box<HcEvent>),
}

/// Результат входу в Hik-Connect (фоновий потік).
enum HcEvent {
    Synced {
        token: u64,
        account: String,
        feature_code: String,
        session: hikview_hikconnect::Session,
        devices: Vec<hikview_hikconnect::Device>,
        /// Пароль, введений у вікні (не зі сховища), і чи зберігати його.
        typed_password: Option<(String, bool)>,
    },
    Failed(u64, hikconnect_ui::HcFailure),
}

/// Запит входу в Hik-Connect: дані форми і збережені сесія та пароль.
struct HcRequest {
    token: u64,
    account: String,
    feature_code: String,
    api: Option<String>,
    password: Option<String>,
    code: Option<String>,
    remember: bool,
    stored_session: Option<hikview_hikconnect::Session>,
    stored_password: Option<String>,
    /// Сховище секретів недоступне: чому немає збережених сесії і пароля.
    store_error: Option<String>,
}

/// Увійти і отримати пристрої акаунта: введений пароль, інакше збережена сесія (з
/// оновленням), інакше збережений пароль.
fn hikconnect_sync(req: HcRequest) -> HcEvent {
    use hikconnect_ui::HcFailure;
    use hikview_hikconnect::{Client, Config, HikConnectError as E};
    let mut cfg = Config::new(req.feature_code.clone());
    if let Some(api) = &req.api {
        // Недовірену адресу з файлу не беремо: вхід піде на типовий сервер.
        let _ = cfg.set_saved_api(api);
    }
    let token = req.token;
    let client = match Client::new(cfg) {
        Ok(c) => c,
        Err(e) => return HcEvent::Failed(token, HcFailure::Other(e.to_string())),
    };
    let fail = |e: E, typed: bool| {
        HcEvent::Failed(
            token,
            match e {
                E::VerificationRequired => HcFailure::NeedCode(
                    tr(
                        "Hik-Connect надіслав код підтвердження (SMS або e-mail): введіть його і \
                 натисніть «Увійти».",
                        "Hik-Connect sent a confirmation code (SMS or e-mail): enter it and \
                 press “Sign in”.",
                    )
                    .into(),
                ),
                E::WrongCredentials if !typed => HcFailure::NeedPassword(
                    tr(
                        "Збережений пароль акаунта не підходить: введіть пароль.",
                        "The saved account password does not work: enter the password.",
                    )
                    .into(),
                ),
                E::WrongCredentials => HcFailure::NeedPassword(e.to_string()),
                e => HcFailure::Other(e.to_string()),
            },
        )
    };
    let synced = |session, devices, typed_password| HcEvent::Synced {
        token,
        account: req.account.clone(),
        feature_code: req.feature_code.clone(),
        session,
        devices,
        typed_password,
    };
    if let Some(p) = &req.password {
        let session = match client.login(&req.account, p, req.code.as_deref()) {
            Ok(s) => s,
            Err(e) => return fail(e, true),
        };
        return match client.devices(&session) {
            Ok(d) => synced(session, d, Some((p.clone(), req.remember))),
            Err(e) => fail(e, true),
        };
    }
    if let Some(mut session) = req.stored_session {
        match client.devices(&session) {
            Ok(d) => return synced(session, d, None),
            Err(E::SessionExpired) => {
                if client.refresh(&mut session).is_ok()
                    && let Ok(d) = client.devices(&session)
                {
                    return synced(session, d, None);
                }
            }
            Err(e) => return fail(e, false),
        }
    }
    let Some(p) = req.stored_password else {
        let text = match req.store_error {
            Some(e) => trf!("Сховище паролів недоступне ({e}): введіть пароль акаунта.", "The password store is unavailable ({e}): enter the account password."),
            None => tr("Сесія закінчилась, пароль акаунта не збережено: введіть пароль.", "The session has expired and the account password is not saved: enter the password.").into(),
        };
        return HcEvent::Failed(token, HcFailure::NeedPassword(text));
    };
    match client.login(&req.account, &p, req.code.as_deref()) {
        Ok(session) => match client.devices(&session) {
            Ok(d) => synced(session, d, None),
            Err(e) => fail(e, false),
        },
        Err(e) => fail(e, false),
    }
}

/// Що робити з паролем, введеним у запиті, після вдалого відкриття.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Remember {
    /// Пароль зі сховища: нічого.
    Stored,
    /// Зберегти в сховищі.
    Save,
    /// Лише до кінця роботи.
    Session,
}

struct App {
    args: Args,
    proxy: EventLoopProxy<UserEvent>,
    tiles: Vec<Tile>,
    gpu: Option<Gpu>,
    egui: egui::Context,
    /// Ввід winit для `egui` (миша, клавіатура, курсор); є, коли є вікно.
    egui_input: Option<egui_winit::State>,
    /// Коли `egui` просить наступний кадр (анімація наведення, підказки).
    egui_wake: Option<Instant>,
    selected: usize,
    /// Плитка, розгорнута на все вікно.
    maximized: Option<usize>,
    /// Розкладка сітки.
    layout: Layout,
    /// Порядок показу плиток і камери без галки.
    view: grid::View,
    /// Натиснута ліва кнопка над плиткою: де і над якою (початок можливого перетягування).
    press: Option<(f64, f64, usize)>,
    /// Плитка, яку перетягують на іншу.
    drag: Option<usize>,
    /// Обміни плиток для скасування (Cmd/Ctrl+Z); очищається зі зміною пристрою.
    swaps: grid::SwapHistory,
    /// Вигляд пристрою, з яким його відкрито: канали, яких зараз немає (ISAPI тимчасово
    /// недоступний), при записі не губляться.
    saved_view: DeviceView,
    /// Поточна сторінка сітки.
    page: usize,
    /// Відкритий список камер.
    list_open: bool,
    /// Останній рух миші: від нього рахується автоприховування верхньої панелі.
    last_motion: Instant,
    /// Чи панель є в останньому намальованому кадрі.
    toolbar_drawn: std::cell::Cell<bool>,
    /// Межі панелі в останньому кадрі (точки): поки курсор над нею, вона не ховається.
    toolbar_rect: std::cell::Cell<Option<egui::Rect>>,
    /// Межі кнопок плитки під курсором в останньому кадрі (точки) і чия це плитка.
    buttons_rect: std::cell::Cell<Option<egui::Rect>>,
    buttons_tile: std::cell::Cell<Option<usize>>,
    /// Черга поступового запуску і час наступного запуску.
    start_queue: VecDeque<usize>,
    next_start: Instant,
    /// Вікно приховане (згорнуте) з цього моменту.
    hidden_since: Option<Instant>,
    paused: bool,
    cursor: (f64, f64),
    modifiers: ModifiersState,
    last_click: Option<(Instant, Option<usize>)>,
    /// Контекстне меню плитки (правий клік, 8.10): точка в логічних пікселях і плитка.
    context: Option<(egui::Pos2, usize)>,
    close_at: Option<Instant>,
    title_at: Instant,
    next_tick: Instant,
    /// Тривалість перерисовки і очікування буфера поверхні в ній.
    redraw_time: Timing,
    surface_wait: Timing,
    /// Технічна інформація на плитках (клавіша I).
    info_overlay: bool,
    /// Архів розгорнутої камери.
    archive: Option<ArchiveView>,
    /// Воркери архіву попередніх переглядів: завершуються у фоні, лічильники — в підсумок.
    archive_old: Vec<Feed>,
    /// Потоки плиток попереднього пристрою, що ще завершуються (див. `stop_view`).
    retired_feeds: Vec<Feed>,
    /// Номер останнього запущеного пошуку: результати старих пошуків відкидаються.
    search_generation: u64,
    /// Останній номер запуску воркера архіву: новий перегляд продовжує нумерацію, щоб
    /// події воркера попереднього перегляду не пройшли перевірку.
    archive_generation: u64,
    password: Option<String>,
    /// Потік подій відкритого реєстратора (Фаза 9), номер його запуску, журнал і стан
    /// з'єднання.
    events: Option<events::Listener>,
    events_generation: u64,
    journal: events::Journal,
    event_link: Option<events::Link>,
    /// Відкрита панель подій.
    events_open: bool,
    /// Скільки подій тривало під час останньої перевірки (перемалювати, коли зміниться).
    events_active: usize,
    /// Пристрій відкрито через ретранслятор Hik-Connect: плитки беруть кадри з нього.
    relay: Option<relay_source::RelayView>,
    error: Option<String>,
    /// Екран пристроїв, коли він показаний (тоді плиток немає).
    devices: Option<devices_ui::Screen>,
    /// Застосунок запущено зі списком пристроїв: на панелі є кнопка «Пристрої».
    devices_mode: bool,
    /// Екран пристроїв на час перегляду пристрою (зберігає стан і опис пристроїв).
    devices_hidden: Option<devices_ui::Screen>,
    /// Паролі пристроїв.
    passwords: Arc<secrets::Passwords>,
    /// Файл пристроїв (для повернення до списку).
    devices_path: Option<std::path::PathBuf>,
    /// Черга дій зі сховищем паролів (див. `secret_job`).
    secret_jobs: std::sync::mpsc::Sender<SecretJob>,
    /// Стан вікна між запусками (лише зі списком пристроїв).
    ui_state: UiState,
    ui_state_path: Option<std::path::PathBuf>,
    /// Графічний рушій цього запуску (13.D.1): вибір у меню діє з наступного.
    graphics: ui_state::Graphics,
    /// Пристрій, чия сітка зараз показана.
    current_device: Option<String>,
    /// Назва відкритого пристрою (для назв збережених файлів).
    current_name: Option<String>,
    /// Повідомлення поверх вікна і коли воно з'явилося.
    notice: Option<(String, Instant)>,
    /// Збереження фрагмента архіву, що йде у фоні.
    clip: Option<ClipJob>,
    /// Вікно «Про HikView» відкрите.
    about_open: bool,
    /// Іконка для «Про HikView» (за темою; створюється, коли вікно відкривають).
    about_icon: Option<egui::TextureHandle>,
    /// Новіша версія для вікна «Оновлення» і її завантаження (14.U.4, 14.U.5).
    update: Option<update::Offer>,
    /// Після виходу запустити цей файл (нова версія, 14.U.5).
    restart: Option<std::path::PathBuf>,
    /// Перевірка оновлень іде у фоні: `Some(true)` — результат чекають з меню.
    update_checking: Option<bool>,
    /// Тема, за якою вже поставлено іконку вікна і Dock (`true` — темна).
    icon_dark: Option<bool>,
    /// Тема, вже задана рамці вікна (`Some(None)` — як у системі), 8.7.7.
    window_theme: Option<Option<winit::window::Theme>>,
    /// Системна тема Linux з GNOME (`true` — темна); на інших ОС її дає winit.
    linux_dark: Option<bool>,
    /// Пристрій, що відкривається автоматично після створення вікна.
    auto_open: Option<String>,
}

type SecretJob = Box<dyn FnOnce() + Send>;

/// Потік, що виконує дії зі сховищем паролів по черзі. Запускається при першій дії.
fn secret_queue() -> std::sync::mpsc::Sender<SecretJob> {
    let (tx, rx) = std::sync::mpsc::channel::<SecretJob>();
    let _ = std::thread::Builder::new()
        .name("secrets".into())
        .spawn(move || {
            for job in rx {
                // Паніка в одній дії не зупиняє чергу: інакше жодна наступна дія зі
                // сховищем (паролі, сесії) не виконалась би.
                let _ = hikview_core::panic::catch(job);
            }
        });
    tx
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

    /// Стовпці і рядки сітки.
    fn dims(&self) -> (u32, u32) {
        let (w, h) = self.gpu.as_ref().map_or((0, 0), Gpu::size);
        grid::dims(self.layout, self.view.shown().len(), w as f64, h as f64)
    }

    /// Стовпців сітки.
    fn cols(&self) -> usize {
        self.dims().0 as usize
    }

    /// Плиток на сторінці сітки.
    fn per_page(&self) -> usize {
        match self.layout {
            Layout::Grid { cols, rows } => (cols * rows) as usize,
            Layout::Auto => self.view.shown().len(),
        }
        .max(1)
    }

    fn pages(&self) -> usize {
        grid::pages(self.view.shown().len(), self.per_page())
    }

    /// Плитки поточної сторінки в порядку показу.
    fn page_tiles(&self) -> Vec<usize> {
        let shown = self.view.shown();
        let r = grid::page_range(self.page, shown.len(), self.per_page());
        shown[r].to_vec()
    }

    /// Сторінка, на якій показана плитка `i` (не показана — перша).
    fn page_of_tile(&self, i: usize) -> usize {
        self.view
            .position(i)
            .map_or(0, |p| grid::page_of(p, self.per_page()))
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
        let (cols, rows) = self.dims();
        let gap = (GAP * gpu.window.scale_factor()).round() as u32;
        let grid = grid_cells(cols, rows, w, h, gap);
        let mut cells = vec![
            Rect {
                x: 0,
                y: 0,
                w: 0,
                h: 0
            };
            self.tiles.len()
        ];
        for (i, cell) in self.page_tiles().into_iter().zip(grid) {
            cells[i] = cell;
        }
        cells
    }

    fn visible(&self, i: usize) -> bool {
        match self.maximized {
            Some(m) => m == i,
            None => self.page_tiles().contains(&i),
        }
    }

    /// Позначити субпотоки невидимих плиток: їхні кадри відкидаються без показу.
    fn update_hidden(&mut self) {
        let archive_tile = self.archive.as_ref().map(|a| a.tile);
        for i in 0..self.tiles.len() {
            let hidden = !self.visible(i) || archive_tile == Some(i);
            self.tiles[i].sub.set_hidden(hidden);
        }
    }

    /// Перейти на сторінку сітки `page` (у межах).
    fn set_page(&mut self, page: usize) {
        let page = page.min(self.pages() - 1);
        if page != self.page {
            self.page = page;
            let tiles = self.page_tiles();
            if !tiles.contains(&self.selected)
                && let Some(&first) = tiles.first()
            {
                self.selected = first;
            }
            self.update_hidden();
            self.update_title();
            self.redraw_window();
        }
    }

    /// Розкладка сітки.
    fn set_layout(&mut self, layout: Layout) {
        if self.maximized.is_some() {
            self.set_maximized(None);
        }
        self.layout = layout;
        self.page = self.page_of_tile(self.selected);
        self.update_hidden();
        self.update_title();
        self.view_changed();
    }

    /// Порядок, галки чи розкладка змінилися: перемалювати і зберегти вигляд пристрою.
    fn view_changed(&mut self) {
        self.remember_view();
        self.save_ui_state();
        self.redraw_window();
    }

    /// Галка камери: без неї камера зникає з сітки і її потік зупиняється.
    fn set_on(&mut self, i: usize, on: bool) {
        if i >= self.tiles.len() || self.view.is_on(i) == on {
            return;
        }
        if !on && self.maximized == Some(i) {
            self.set_maximized(None);
        }
        self.view.set_on(i, on);
        let t = &mut self.tiles[i];
        if on {
            // Знову з галкою — новий запуск, і після помилки без повторів теж.
            t.sub.state = if self.paused {
                State::Paused
            } else {
                State::Queued
            };
            if !self.paused {
                self.start_queue.push_back(i);
            }
        } else {
            self.start_queue.retain(|&q| q != i);
            t.sub.stop_detached();
            t.sub.state = State::Idle;
            let _ = t.sub.slot.take();
            t.last_frame = None;
            t.image = None;
            if let Some(gpu) = self.gpu.as_mut() {
                gpu.clear(i);
            }
        }
        self.fix_selection();
        self.update_hidden();
        self.update_title();
        self.view_changed();
    }

    /// Вибрана плитка має бути показаною і на поточній сторінці: інакше — перша плитка
    /// сторінки (сторінку спершу обмежено кількістю сторінок).
    fn fix_selection(&mut self) {
        self.page = self.page.min(self.pages() - 1);
        let tiles = self.page_tiles();
        if !tiles.contains(&self.selected)
            && let Some(&first) = tiles.first()
        {
            self.selected = first;
        }
    }

    /// Плитку `from` перетягнули на `to`: поміняти їх місцями.
    fn swap_tiles(&mut self, from: usize, to: usize) {
        if from == to {
            return;
        }
        self.view.swap(from, to);
        self.swaps.push(from, to);
        self.selected = from;
        self.update_hidden();
        self.view_changed();
    }

    /// Скасувати останній обмін плиток; вибір — на плитці, яку тоді переносили,
    /// і показується її сторінка, щоб скасування було видно.
    fn undo_swap(&mut self) {
        let Some((from, to)) = self.swaps.pop() else {
            return;
        };
        self.view.swap(from, to);
        self.selected = from;
        if self.view.is_on(from) {
            self.page = self.page_of_tile(from);
        }
        self.fix_selection();
        self.update_hidden();
        self.update_title();
        self.view_changed();
    }

    /// Поміняти вибрану плитку з сусідньою в напрямку `dir` на поточній сторінці.
    fn move_selected(&mut self, dir: Dir) {
        let tiles = self.page_tiles();
        let Some(local) = tiles.iter().position(|&t| t == self.selected) else {
            return;
        };
        let next = grid::step(local, tiles.len(), self.cols(), dir);
        if next != local {
            self.swap_tiles(self.selected, tiles[next]);
        }
    }

    /// Поставити в чергу запуску плитки, які можна запускати.
    fn queue_all(&mut self) {
        let archive_tile = self.archive.as_ref().map(|a| a.tile);
        self.start_queue = self
            .view
            .order()
            .iter()
            .copied()
            .filter(|&i| {
                self.view.is_on(i) && self.tiles[i].sub.restartable() && archive_tile != Some(i)
            })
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

    /// Налаштування воркера для потоку плитки. Пристрій, відкритий через ретранслятор:
    /// джерело — канал `channel` через Hik-Connect.
    fn config(&self, url: &str, kind: Kind, channel: Option<u32>) -> SourceConfig {
        let mut cfg = match (&self.relay, channel) {
            (Some(r), Some(channel)) => {
                SourceConfig::nal(NalInput(Arc::new(relay_source::RelayOpener {
                    relay: Arc::clone(&r.relay),
                    serial: r.serial.clone(),
                    channel,
                    stream: match kind {
                        Kind::Sub => hikview_hikconnect::relay::STREAM_SUB,
                        Kind::Main => hikview_hikconnect::relay::STREAM_MAIN,
                    },
                    code: r.code.clone(),
                    timeout: self.args.timeout,
                })))
            }
            _ => SourceConfig::new(url.to_string()),
        };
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
        // Код перевірки пристрою вже не підійшов: тим самим кодом не відкривати.
        if let Some(e) = self.relay.as_ref().and_then(|r| r.key_error.clone())
            && let Some(feed) = self.tiles[i].feed_mut(kind)
        {
            feed.state = State::Failed(e);
            self.redraw_window();
            return;
        }
        let cfg = self.config(&url, kind, self.tiles[i].spec.channel);
        let proxy = self.proxy.clone();
        if let Some(feed) = self.tiles[i].feed_mut(kind) {
            feed.start(cfg, move |generation, e| {
                let _ = proxy.send_event(UserEvent::Source(i, kind, generation, e));
            });
        }
    }

    fn stop_all(&mut self) {
        if let Some(a) = self.archive.as_mut() {
            a.feed.stop();
        }
        for f in &mut self.archive_old {
            f.stop();
        }
        for f in &mut self.retired_feeds {
            f.stop();
        }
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
        // В архіві основний потік не потрібен: одна RTSP-сесія на камеру.
        if self.archive.is_some() {
            return;
        }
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
        tracing::info!("{}: запит основного потоку", self.tiles[i].spec.label);
        // Потік воркера не запустився: подій від нього не буде.
        if let Some(State::Failed(e)) = self.tiles[i].main.as_ref().map(|m| m.state.clone()) {
            self.tiles[i].main_notice = Some(trf!(
                "Основний потік недоступний: {e}",
                "Main stream unavailable: {e}"
            ));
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
                    tr(
                        "Основний потік недоступний: реєстратор відмовив: немає вільних сесій",
                        "Main stream unavailable: the recorder refused: no free sessions",
                    )
                    .into(),
                );
                self.main_action(i, MainAction::GiveUp);
            }
            MainAction::ReleaseSub => {
                // Субпотік, що ще чекає в черзі запуску, теж не запускаємо.
                self.start_queue.retain(|&q| q != i);
                let t = &mut self.tiles[i];
                tracing::info!(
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
                tracing::info!(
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
                    tracing::info!("{}: {n}", self.tiles[i].spec.label);
                }
            }
        }
    }

    fn pause(&mut self) {
        if self.paused {
            return;
        }
        tracing::info!(
            "вікно приховане довше {} с: потоки зупинено",
            HIDE_PAUSE.as_secs()
        );
        self.suspend_streams();
    }

    /// Зупинити всі потоки так, щоб [`Self::restart_streams`] відкрив їх знову (архів — з
    /// тієї самої позиції).
    fn suspend_streams(&mut self) {
        self.paused = true;
        self.start_queue.clear();
        // Архів продовжиться з позиції, лише якщо відтворення йшло; кінець запису, помилку
        // і очікування списку відрізків лишаємо як є.
        if let Some(a) = self.archive.as_mut()
            && matches!(
                a.feed.state,
                State::Running | State::Opened | State::Connecting { .. } | State::Retrying { .. }
            )
        {
            a.resume_at = a.position().or(a.resume_at);
            a.pending_pause = a.paused || a.pending_pause;
            a.seek = None;
            a.feed.stop_detached();
            let _ = a.feed.slot.take();
            a.feed.state = State::Paused;
        }
        self.stop_all();
        for (i, t) in self.tiles.iter_mut().enumerate() {
            // Помилку без повторів і кінець файлу лишаємо як є: після паузи їх не запускаємо.
            // Камера без галки не запускалась і після паузи теж не запускається.
            if t.sub.restartable() && self.view.is_on(i) {
                t.sub.state = State::Paused;
            }
            if let Some(main) = t.main.as_mut() {
                main.state = State::Idle;
                let _ = main.slot.take();
            }
            t.main_live = false;
            t.sub_released = false;
            t.main_requested = None;
            t.last_frame = None;
            t.image = None;
            let _ = t.sub.slot.take();
            if let Some(gpu) = self.gpu.as_mut() {
                gpu.clear(i);
            }
        }
        self.update_hidden();
    }

    fn resume(&mut self) {
        self.hidden_since = None;
        if !self.paused {
            return;
        }
        tracing::info!("вікно знову видно: потоки запускаються");
        self.restart_streams();
    }

    fn restart_streams(&mut self) {
        self.paused = false;
        self.queue_all();
        if let Some(at) = self.archive.as_mut().and_then(|a| a.resume_at.take()) {
            let (pause, fallback) = self
                .archive
                .as_mut()
                .map(|a| (a.pending_pause, std::mem::take(&mut a.fallback)))
                .unwrap_or_default();
            self.archive_play(at);
            if let Some(a) = self.archive.as_mut() {
                a.pending_pause = pause;
                a.fallback = fallback;
            }
        } else if self.archive.is_some() {
            // Архів не відтворювався (кінець, помилка, пошук): живий потік не потрібен.
        } else if let Some(i) = self.maximized {
            self.begin_main(i);
        }
        self.redraw_window();
    }

    /// Пробудження після сну: з'єднання, відкриті до сну, найімовірніше, мертві — відкрити
    /// всі потоки і потік подій знову, не чекаючи таймаутів (Фаза 12.4).
    fn woke(&mut self, gap: Duration) {
        tracing::info!(
            "пробудження після сну ({} хв): потоки перепідключаються",
            gap.as_secs().div_ceil(60)
        );
        // Приховане вікно на паузі: потоки запустяться, коли вікно знову видно.
        if !self.paused && !self.tiles.is_empty() {
            self.suspend_streams();
            self.restart_streams();
        }
        if self.events.take().is_some() {
            // Журнал лишається; новий слухач запуститься в `about_to_wait`.
            self.events_generation += 1;
            self.event_link = None;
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
            if self.maximized.is_none() && self.view.is_on(i) && !self.page_tiles().contains(&i) {
                self.page = self.page_of_tile(i);
                self.update_hidden();
            }
            self.update_title();
            self.redraw_window();
        }
    }

    /// Розгорнута камера: попередня (-1) чи наступна (+1) у порядку показу.
    fn step_maximized(&mut self, d: i64) {
        let Some(m) = self.maximized else { return };
        let shown = self.view.shown();
        if let Some(next) = shown
            .iter()
            .position(|&t| t == m)
            .and_then(|p| p.checked_add_signed(d as isize))
            .and_then(|p| shown.get(p).copied())
        {
            self.select(next);
            self.set_maximized(Some(next));
        }
    }

    fn toggle_maximized(&mut self) {
        let next = match self.maximized {
            Some(_) => None,
            None if self.view.is_on(self.selected) => Some(self.selected),
            None => return,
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
        // Після згортання — сторінка вибраної (щойно розгорнутої) камери.
        if maximized.is_none() && previous.is_some() {
            self.page = self.page_of_tile(self.selected);
        }
        self.update_hidden();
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
        if self.devices.is_some() || self.tiles.is_empty() {
            gpu.window
                .set_title(tr("HikView — пристрої", "HikView — devices"));
            return;
        }
        if let Some(a) = &self.archive {
            let pos = a.position().map(clock).unwrap_or_default();
            gpu.window.set_title(&trf!(
                "HikView — архів · {} · {} {pos}",
                "HikView — archive · {} · {} {pos}",
                self.tiles[a.tile].spec.label,
                a.day_time().isapi().get(..10).unwrap_or_default()
            ));
            return;
        }
        let t = &self.tiles[self.selected];
        let mut parts = Vec::new();
        if self.tiles.len() > 1 {
            parts.push(trf!("{} плиток", "{} tiles", self.tiles.len()));
        }
        parts.push(t.spec.label.clone());
        let feed = t.shown_feed();
        if t.shown_kind() == Kind::Main {
            parts.push(tr("основний потік", "main stream").into());
        }
        if let Some(i) = &feed.info {
            parts.push(format!("{}x{} {}", i.width, i.height, i.codec));
            parts.push(trf!("декодування {}", "decoding {}", feed.decode_mode()));
            parts.push(trf!("{:.1} к/с", "{:.1} fps", t.fps));
        }
        gpu.window
            .set_title(&format!("HikView — {}", parts.join(" · ")));
    }

    /// Накладка: підписи, стан плиток, рамка вибраної.
    /// Накладка `egui` над відео і дії, вибрані в ній за цей кадр.
    fn overlay(
        &self,
        cells: &[Rect],
        input: egui::RawInput,
    ) -> (Overlay, egui::FullOutput, Vec<UiAction>) {
        let gpu = self.gpu.as_ref().expect("накладка малюється лише з вікном");
        let ppp = gpu.window.scale_factor() as f32;
        let now = Instant::now();
        let many = self.tiles.len() > 1;
        // Перетягування: плитка під курсором стане на місце перетягнутої.
        let drop_on = self
            .drag
            .filter(|_| !self.egui.is_pointer_over_egui())
            .and_then(|_| grid::hit(cells, self.tiles.len(), self.cursor.0, self.cursor.1))
            .filter(|&t| Some(t) != self.drag);
        let mut actions = Vec::new();
        // Над відео — та сама тема, що й скрізь (8.7.7); кольори панелей — `palette`.
        self.egui.set_theme(self.egui_theme());
        let mut output = self.egui.run_ui(input, |ui| {
            let pal = palette::of_ctx(ui.ctx());
            if self.about_open
                && let Some(icon) = &self.about_icon
                && !menu::about_window(ui.ctx(), icon)
            {
                actions.push(UiAction::CloseAbout);
            }
            if let Some(offer) = &self.update
                && let Some(a) = update::window(ui.ctx(), offer)
            {
                actions.push(UiAction::Update(a));
            }
            if let Some((pos, i)) = self.context.filter(|&(_, i)| i < self.tiles.len()) {
                let state = self.context_state(i);
                let (chosen, close) = context_menu::show(ui.ctx(), pos, &state, self.menu_choice());
                // Закрити до виконання дії: дія може відкрити інше меню чи вікно.
                if close {
                    actions.push(UiAction::CloseContext);
                }
                actions.extend(chosen);
            }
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
                if let Some(a) = self.archive.as_ref().filter(|a| a.tile == i) {
                    if let Some(text) = a.status_text() {
                        painter.rect_filled(r, 0.0, pal.veil);
                        let pad = egui::vec2(6.0, 3.0);
                        let mut job = egui::text::LayoutJob::simple(
                            text,
                            font,
                            pal.text,
                            (r.width() - 2.0 * (LABEL_MARGIN + pad.x)).max(1.0),
                        );
                        job.halign = egui::Align::Center;
                        let galley = painter.layout_job(job);
                        let pos = r.center() - galley.rect.center().to_vec2();
                        let plate = galley.rect.translate(pos.to_vec2()).expand2(pad);
                        painter.rect_filled(plate, 3.0, pal.plate);
                        painter.galley(pos, galley, pal.text);
                    }
                    self.archive_panel(ui.ctx(), a, r, &mut actions);
                    // Список камер і в архіві (`C`): вибір камери — її архів з того
                    // самого часу.
                    if self.list_open {
                        let screen = ui.ctx().viewport_rect();
                        self.camera_list(ui.ctx(), screen, now, &mut actions);
                    }
                    continue;
                }
                let status = tile.status_text(now);
                if status.is_some() {
                    // Застиглий або порожній кадр затемнено, щоб його не сприйняли за живе відео.
                    painter.rect_filled(r, 0.0, pal.veil);
                }
                // Підпис у лівому нижньому куті; довгий обрізається з «…».
                let pad = egui::vec2(6.0, 3.0);
                let mut job = egui::text::LayoutJob::simple_singleline(
                    tile.spec.label.clone(),
                    font.clone(),
                    pal.text,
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
                painter.rect_filled(label, 3.0, pal.plate);
                painter.galley(label.min + pad, galley, pal.text);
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
                        pal.text,
                        (r.width() - 2.0 * (LABEL_MARGIN + pad.x)).max(1.0),
                    );
                    let galley = painter.layout_job(job);
                    let plate = egui::Rect::from_min_size(
                        r.min + egui::vec2(LABEL_MARGIN, LABEL_MARGIN),
                        galley.size() + 2.0 * pad,
                    );
                    painter.rect_filled(plate, 3.0, pal.plate);
                    painter.galley(plate.min + pad, galley, pal.text);
                }
                // Стан по центру на тій самій підкладці; довгий текст переноситься.
                if let Some(text) = status {
                    let mut job = egui::text::LayoutJob::simple(
                        text,
                        font,
                        pal.text,
                        (r.width() - 2.0 * (LABEL_MARGIN + pad.x)).max(1.0),
                    );
                    job.halign = egui::Align::Center;
                    let galley = painter.layout_job(job);
                    let pos = r.center() - galley.rect.center().to_vec2();
                    let plate = galley.rect.translate(pos.to_vec2()).expand2(pad);
                    painter.rect_filled(plate, 3.0, pal.plate);
                    painter.galley(pos, galley, pal.text);
                }
                if self.drag == Some(i) {
                    painter.rect_filled(r, 0.0, pal.veil);
                }
                if drop_on == Some(i) {
                    painter.rect_stroke(
                        r,
                        0.0,
                        egui::Stroke::new(6.0, pal.under),
                        egui::StrokeKind::Inside,
                    );
                    painter.rect_stroke(
                        r,
                        0.0,
                        egui::Stroke::new(4.0, pal.accent),
                        egui::StrokeKind::Inside,
                    );
                }
                // Подія на камері зараз: рамка всередині рамки вибору.
                if self.tiles[i]
                    .spec
                    .channel
                    .is_some_and(|c| self.journal.active_on(c, now))
                {
                    let inner = r.shrink(4.0);
                    painter.rect_stroke(
                        inner,
                        0.0,
                        egui::Stroke::new(5.0, pal.under),
                        egui::StrokeKind::Inside,
                    );
                    painter.rect_stroke(
                        inner,
                        0.0,
                        egui::Stroke::new(3.0, pal.alarm),
                        egui::StrokeKind::Inside,
                    );
                }
                if drop_on != Some(i) && many && i == self.selected && self.maximized.is_none() {
                    // Темна смуга під синьою рамкою: рамку видно і на світлому кадрі.
                    painter.rect_stroke(
                        r,
                        0.0,
                        egui::Stroke::new(4.0, pal.under),
                        egui::StrokeKind::Inside,
                    );
                    painter.rect_stroke(
                        r,
                        0.0,
                        egui::Stroke::new(2.0, pal.accent),
                        egui::StrokeKind::Inside,
                    );
                }
            }
            // Повідомлення (збереження стоп-кадру чи відео) — угорі посередині, поверх усього.
            if let Some((text, _)) = &self.notice {
                draw_notice(ui.ctx(), text);
            }
            // Під курсором — назва перетягуваної камери, поверх панелей.
            if let Some(t) = self.drag.and_then(|i| self.tiles.get(i)) {
                let painter = ui.ctx().layer_painter(egui::LayerId::new(
                    egui::Order::Tooltip,
                    egui::Id::unique("drag"),
                ));
                let galley = painter.layout_no_wrap(
                    t.spec.label.clone(),
                    egui::FontId::proportional(13.0),
                    pal.text,
                );
                let at = egui::pos2(self.cursor.0 as f32 / ppp, self.cursor.1 as f32 / ppp)
                    + egui::vec2(12.0, 12.0);
                let pad = egui::vec2(6.0, 3.0);
                let plate = egui::Rect::from_min_size(at, galley.size() + 2.0 * pad);
                painter.rect_filled(plate, 3.0, pal.plate);
                painter.rect_stroke(
                    plate,
                    3.0,
                    egui::Stroke::new(1.0, pal.accent),
                    egui::StrokeKind::Inside,
                );
                painter.galley(plate.min + pad, galley, pal.text);
            }
            // Верхня панель і список камер — у живому перегляді; в архіві своя панель.
            if self.archive.is_none() {
                let screen = ui.ctx().viewport_rect();
                let shown = self.toolbar_visible(ppp);
                self.toolbar_drawn.set(shown);
                self.toolbar_rect
                    .set(shown.then(|| self.toolbar(ui.ctx(), &mut actions)));
                let list = self
                    .list_open
                    .then(|| self.camera_list(ui.ctx(), screen, now, &mut actions));
                let panel = (self.events_open && self.has_events())
                    .then(|| self.events_panel(ui.ctx(), screen, now, &mut actions));
                let cursor = egui::pos2(self.cursor.0 as f32 / ppp, self.cursor.1 as f32 / ppp);
                // Кнопки плитки під курсором — разом із верхньою панеллю.
                // Курсор над кнопками минулого кадру — та сама плитка, навіть якщо кнопки
                // ширші за неї і заходять на сусідню; над списком камер — кнопок немає.
                let sticky = self
                    .buttons_rect
                    .get()
                    .filter(|r| r.contains(cursor))
                    .and(self.buttons_tile.get());
                let over_list = list.is_some_and(|r| r.contains(cursor))
                    || panel.is_some_and(|r| r.contains(cursor));
                let hovered = sticky
                    .or_else(|| grid::hit(cells, self.tiles.len(), self.cursor.0, self.cursor.1));
                let mut buttons = None;
                self.buttons_tile.set(None);
                if shown
                    && !over_list
                    && let Some(i) = hovered.filter(|&i| cells[i].w > 0)
                {
                    self.buttons_tile.set(Some(i));
                    let c = cells[i];
                    let r = egui::Rect::from_min_size(
                        egui::pos2(c.x as f32 / ppp, c.y as f32 / ppp),
                        egui::vec2(c.w as f32 / ppp, c.h as f32 / ppp),
                    );
                    buttons = Some(self.tile_buttons(ui.ctx(), i, r, &mut actions));
                }
                self.buttons_rect.set(buttons);
            } else {
                self.toolbar_drawn.set(false);
                self.buttons_rect.set(None);
            }
        });
        let overlay = Overlay {
            primitives: self
                .egui
                .tessellate(std::mem::take(&mut output.shapes), output.pixels_per_point),
            textures: std::mem::take(&mut output.textures_delta),
            pixels_per_point: output.pixels_per_point,
        };
        (overlay, output, actions)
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
            if let Some(a) = self.archive.as_mut().filter(|a| a.tile == i) {
                let Some(stamped) = a.feed.slot.take() else {
                    continue;
                };
                let gpu = self.gpu.as_mut().expect("перевірено вище");
                match gpu.upload(i, &stamped.frame) {
                    Ok(()) => {
                        a.feed.shown += 1;
                        self.tiles[i].shown_since += 1;
                        self.tiles[i].last_frame = Some(started);
                        self.tiles[i].image = Some(stamped);
                    }
                    Err(e) => tracing::info!("архів: кадр відкинуто: {e}"),
                }
                continue;
            }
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
                        tracing::info!(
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
                    t.image = Some(stamped);
                }
                Err(e) => tracing::info!("{}: кадр відкинуто: {e}", self.tiles[i].spec.label),
            }
        }
        let cells = self.cells();
        let window = self.gpu.as_ref().expect("перевірено вище").window.clone();
        let input = self
            .egui_input
            .as_mut()
            .expect("стан вводу створюється разом з вікном")
            .take_egui_input(&window);
        let mut device_actions = Vec::new();
        let (overlay, output, actions) = if self.devices.is_some() {
            let (overlay, output, a) = self.devices_overlay(input);
            device_actions = a;
            (overlay, output, Vec::new())
        } else {
            self.overlay(&cells, input)
        };
        // Клавіатуру `egui` бере лише для поля вводу. Фокус кнопки (після Tab) знімаємо,
        // інакше пробіл натискав би кнопку, а стрілки водили б фокусом замість перемотки.
        if !self.egui.text_edit_focused()
            && let Some(id) = self.egui.memory(|m| m.focused())
        {
            self.egui.memory_mut(|m| m.surrender_focus(id));
        }
        let gap = palette::of(self.theme_dark()).gap;
        let gpu = self.gpu.as_mut().expect("перевірено вище");
        gpu.set_gap([gap.r(), gap.g(), gap.b()]);
        if let Some(waited) = gpu.draw(&cells, overlay) {
            self.surface_wait.add(waited);
            self.redraw_time.add(started.elapsed());
        }
        let mut platform = output.platform_output;
        menu::take_os_commands(&mut platform.commands);
        if let Some(input) = self.egui_input.as_mut() {
            input.handle_platform_output(&window, platform);
        }
        // Наступний кадр, якого просить `egui`: одразу (зміна стану) чи згодом (підказка).
        self.egui_wake = output
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .map(|v| v.repaint_delay)
            .filter(|d| *d < Duration::from_secs(10))
            .map(|d| Instant::now() + d);
        for action in actions {
            self.ui_action(action);
        }
        for action in device_actions {
            self.device_action(action);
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

    /// Лічильники всіх потоків камер і архіву за весь час роботи (для рядка стану).
    fn feed_stats(&self) -> stats::Feeds {
        let mut c = tile::Counters::default();
        for t in &self.tiles {
            c = c + t.sub.counters();
            if let Some(m) = &t.main {
                c = c + m.counters();
            }
        }
        for f in self
            .archive_old
            .iter()
            .chain(self.archive.as_ref().map(|a| &a.feed))
        {
            c = c + f.counters();
        }
        stats::Feeds {
            running: self
                .tiles
                .iter()
                .enumerate()
                .filter(|(i, t)| {
                    t.sub.state == State::Running
                        || t.main.as_ref().is_some_and(|m| m.state == State::Running)
                        || self
                            .archive
                            .as_ref()
                            .is_some_and(|a| a.tile == *i && a.feed.state == State::Running)
                })
                .count(),
            total: self
                .tiles
                .iter()
                .enumerate()
                .filter(|(i, _)| self.view.is_on(*i))
                .count(),
            reconnects: c.reconnects,
            frames: c.frames,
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
        let feeds: Vec<&Feed> = self
            .archive_old
            .iter()
            .chain(self.archive.as_ref().map(|a| &a.feed))
            .collect();
        if !feeds.is_empty() {
            let c = feeds
                .iter()
                .fold(tile::Counters::default(), |c, f| c + f.counters());
            lines.push(format!(
                "  архів: переглядів {}, декодовано {}, показано {}, повторних спроб {}, декодування {}",
                feeds.len(),
                c.frames,
                feeds.iter().map(|f| f.shown).sum::<u64>(),
                c.reconnects,
                feeds.last().map(|f| f.decode_mode()).unwrap_or_default()
            ));
        }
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
        // Відкрите контекстне меню закриває будь-яка клавіша (вибір, розкладка чи
        // камера могли змінитися); Esc — лише закриває.
        if self.context.take().is_some() {
            self.redraw_window();
            if logical == Key::Named(NamedKey::Escape) {
                return;
            }
        }
        if self.archive.is_some() && self.archive_key(&logical, physical) {
            return;
        }
        // A — архів розгорнутої або вибраної камери реєстратора.
        if physical == PhysicalKey::Code(KeyCode::KeyA) && self.modifiers.is_empty() {
            let i = self.maximized.unwrap_or(self.selected);
            self.enter_archive(i, None, None);
            return;
        }
        // Cmd+Z (macOS) / Ctrl+Z — скасувати останній обмін плиток.
        if physical == PhysicalKey::Code(KeyCode::KeyZ) && primary_chord(self.modifiers) {
            if self.maximized.is_none() && self.archive.is_none() {
                self.undo_swap();
            }
            return;
        }
        if physical == PhysicalKey::Code(KeyCode::KeyS) && self.modifiers.is_empty() {
            self.snapshot();
            return;
        }
        if physical == PhysicalKey::Code(KeyCode::KeyE)
            && self.modifiers.is_empty()
            && self.archive.is_none()
            && self.has_events()
        {
            self.events_open = !self.events_open;
            self.redraw_window();
            return;
        }
        if physical == PhysicalKey::Code(KeyCode::KeyC) && self.modifiers.is_empty() {
            self.list_open = !self.list_open;
            self.redraw_window();
            return;
        }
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
            Key::Named(NamedKey::PageUp) if self.maximized.is_none() => {
                self.set_page(self.page.saturating_sub(1))
            }
            Key::Named(NamedKey::PageDown) if self.maximized.is_none() => {
                self.set_page(self.page + 1)
            }
            Key::Named(n) => {
                let dir = match n {
                    NamedKey::ArrowLeft => Dir::Left,
                    NamedKey::ArrowRight => Dir::Right,
                    NamedKey::ArrowUp => Dir::Up,
                    NamedKey::ArrowDown => Dir::Down,
                    _ => return,
                };
                // Cmd/Ctrl+стрілка — перенести вибрану плитку на місце сусідньої.
                if primary_chord(self.modifiers) {
                    if self.maximized.is_none() && self.archive.is_none() {
                        self.move_selected(dir);
                    }
                    return;
                }
                // У розгорнутому режимі стрілки перемикають камеру по черзі.
                if self.maximized.is_some() {
                    let d = match dir {
                        Dir::Left | Dir::Up => -1,
                        Dir::Right | Dir::Down => 1,
                    };
                    self.step_maximized(d);
                    return;
                }
                let tiles = self.page_tiles();
                let Some(local) = tiles.iter().position(|&t| t == self.selected) else {
                    if let Some(&first) = tiles.first() {
                        self.select(first);
                    }
                    return;
                };
                let next = grid::step(local, tiles.len(), self.cols(), dir);
                self.select(tiles[next]);
            }
            _ => {
                // У розгорнутому режимі цифра перемикає розгорнуту плитку.
                if let Some(d) = digit.filter(|&d| d < self.tiles.len() && self.view.is_on(d)) {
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
        // В архіві подвійний клік по відео — пуск/пауза (8.10); решта — панеллю `egui`.
        if self.archive.is_some() {
            let double = is_double(self.last_click, now, None);
            if double {
                self.last_click = None;
                self.archive_toggle_pause();
            } else {
                self.last_click = Some((now, None));
            }
            return;
        }
        let cells = self.cells();
        let hit = grid::hit(&cells, self.tiles.len(), self.cursor.0, self.cursor.1);
        let double = is_double(self.last_click, now, Some(hit));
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
                // Можливий початок перетягування: у сітці з кількох плиток.
                if self.maximized.is_none() && self.view.shown().len() > 1 {
                    self.press = Some((self.cursor.0, self.cursor.1, i));
                }
            }
        }
    }

    /// Правий клік по відео: вибрати плитку під курсором і відкрити її меню (8.10).
    fn context_click(&mut self) {
        let tile = match self.archive.as_ref() {
            Some(a) => Some(a.tile),
            None => {
                let cells = self.cells();
                grid::hit(&cells, self.tiles.len(), self.cursor.0, self.cursor.1)
            }
        };
        let Some(i) = tile else {
            self.context = None;
            self.redraw_window();
            return;
        };
        // Правий клік посеред перетягування лівою — перетягування скасовано.
        self.press = None;
        self.drag = None;
        self.select(i);
        // Курсор — у фізичних пікселях, меню — у логічних.
        let scale = self.gpu.as_ref().map_or(1.0, |g| g.window.scale_factor());
        let pos = egui::pos2(
            (self.cursor.0 / scale) as f32,
            (self.cursor.1 / scale) as f32,
        );
        self.context = Some((pos, i));
        self.last_click = None;
        self.redraw_window();
    }

    /// Стан плитки для пунктів контекстного меню.
    fn context_state(&self, i: usize) -> context_menu::State {
        let mut s = context_menu::State {
            tile: i,
            can_maximize: self.tiles.len() > 1 || self.tiles[i].main.is_some(),
            maximized: self.maximized == Some(i),
            has_archive: self.tiles[i].spec.channel.is_some(),
            clip_busy: self.clip.is_some(),
            ..Default::default()
        };
        if let Some(a) = self.archive.as_ref().filter(|a| a.tile == i) {
            let playing = a.feed.state == State::Running && a.seek.is_none();
            s.archive = true;
            s.paused = a.paused || a.pending_pause;
            s.stepping = a.stepping_now();
            s.steps = playing && !a.relay && !s.stepping;
            s.relay = a.relay;
            s.records_open = a.list_open;
        }
        s
    }

    /// Рух миші з натиснутою кнопкою: після зсуву на [`DRAG_START`] — перетягування плитки.
    fn drag_motion(&mut self) {
        if self.drag.is_some() {
            self.redraw_window();
            return;
        }
        let Some((x, y, i)) = self.press else { return };
        // Плитку розгорнули (Enter) до початку перетягування.
        if self.maximized.is_some() {
            self.press = None;
            return;
        }
        let scale = self.gpu.as_ref().map_or(1.0, |g| g.window.scale_factor());
        if (self.cursor.0 - x).hypot(self.cursor.1 - y) >= DRAG_START * scale {
            self.drag = Some(i);
            // Відпускання після перетягування — не другий клік.
            self.last_click = None;
            self.redraw_window();
        }
    }

    /// Кнопку відпущено: перетягнуту плитку поставити на місце плитки під курсором.
    /// `over_ui` — кнопку відпущено над панеллю чи списком камер: обміну немає.
    fn release(&mut self, over_ui: bool) {
        self.press = None;
        let Some(from) = self.drag.take() else { return };
        let cells = self.cells();
        match grid::hit(&cells, self.tiles.len(), self.cursor.0, self.cursor.1) {
            Some(to)
                if to != from && !over_ui && self.archive.is_none() && self.maximized.is_none() =>
            {
                self.swap_tiles(from, to)
            }
            _ => self.redraw_window(),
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
        if self.hidden_since.is_none()
            && let Some(at) = self.egui_wake
        {
            earliest(at);
        }
        if let Some((_, since)) = &self.notice {
            earliest(*since + NOTICE);
        }
        // Сховати верхню панель після бездіяльності миші.
        if self.hidden_since.is_none() && self.last_motion.elapsed() < TOOLBAR_HIDE {
            earliest(self.last_motion + TOOLBAR_HIDE + Duration::from_millis(20));
        }
        // Подія закінчується сама (рамка на плитці), а в панелі йде її тривалість.
        if self.hidden_since.is_none() {
            let now = Instant::now();
            if let Some(t) = self.journal.next_change(now) {
                earliest(t);
                if self.events_open {
                    earliest(self.next_tick);
                }
            }
        }
        // Стан архіву (буферизація, перепідключення) і позиція в заголовку.
        if self.hidden_since.is_none() && self.archive.is_some() {
            earliest(self.next_tick);
        }
        if self.archive.as_ref().is_some_and(|a| a.feed.retiring())
            || self.archive_old.iter().any(Feed::retiring)
            || !self.retired_feeds.is_empty()
        {
            earliest(Instant::now() + REAP);
        }
        // Зупинені воркери завершуються у фоні: перевіряти, чи їх можна прибрати.
        let retiring = |t: &Tile| t.sub.retiring() || t.main.as_ref().is_some_and(Feed::retiring);
        if self.tiles.iter().any(retiring) {
            earliest(Instant::now() + REAP);
        }
        at
    }
}

/// Архів розгорнутої камери (Фаза 7.2).
impl App {
    /// Чи є архів: камери реєстратора (RTSP) чи пристрою через Hik-Connect.
    fn has_archive(&self) -> bool {
        self.args.recorder.is_some() || self.relay.is_some()
    }

    /// Налаштування ISAPI для пошуку відрізків; `None` — без пароля чи з `--no-isapi`.
    fn isapi_config(&self) -> Option<hikview_isapi::Config> {
        let rec = self.args.recorder.as_ref().filter(|r| r.isapi)?;
        let mut cfg =
            hikview_isapi::Config::new(rec.host.clone(), rec.user.clone()?, self.password.clone()?);
        cfg.port = rec.isapi_port;
        cfg.https = rec.https;
        cfg.accept_invalid_certs = rec.insecure_tls;
        cfg.timeout = self.args.timeout;
        Some(cfg)
    }

    /// Відкрити архів камери плитки `i`: доба `date` (без неї — сьогодні), час `at`
    /// (секунд від початку доби; без нього — 2 хв тому для сьогодні, інакше перший запис).
    fn enter_archive(&mut self, i: usize, date: Option<RecTime>, at: Option<i64>) {
        // Меню і клік живого перегляду в архіві не діють.
        self.context = None;
        self.last_click = None;
        // Камера без галки не запускається: і в архіві теж (після виходу з архіву
        // її потік запустився б невидимо).
        if self.archive.is_some() || !self.view.is_on(i) {
            return;
        }
        let Some(channel) = self.tiles[i].spec.channel else {
            tracing::info!(
                "{}: архів є лише для камер реєстратора чи Hik-Connect",
                self.tiles[i].spec.label
            );
            return;
        };
        // Через Hik-Connect адреса не потрібна: потік відкриває ретранслятор.
        let url = match (&self.relay, self.args.recorder.as_ref()) {
            (Some(_), _) => format!("hikconnect:{channel}/archive"),
            (None, Some(rec)) => {
                let template =
                    rtsp::playback_template(&rec.host, rec.rtsp_port, rec.user.as_deref(), channel);
                match &self.password {
                    Some(p) => rtsp::with_password(&template, p),
                    None => template,
                }
            }
            (None, None) => {
                tracing::info!(
                    "{}: архів є лише для камер реєстратора чи Hik-Connect",
                    self.tiles[i].spec.label
                );
                return;
            }
        };
        let slot = {
            let proxy = self.proxy.clone();
            Arc::new(FrameSlot::with_notify(move || {
                let _ = proxy.send_event(UserEvent::ArchiveFrame);
            }))
        };
        let mut feed = Feed::new(url, slot, State::Idle);
        feed.generation = self.archive_generation;
        // В архіві одна сесія на камеру: основний потік і субпотік плитки зупиняються.
        if self.maximized == Some(i) {
            self.end_main(i);
        }
        let today = archive::local_now().day_start();
        let day = match date {
            Some(d) if d.seconds() > today.seconds() => {
                tracing::info!(
                    "архів: доба {} ще не настала, показується сьогодні",
                    &d.isapi()[..10]
                );
                today
            }
            Some(d) => d,
            None => today,
        };
        let mut view = ArchiveView::new(i, channel, day.seconds() * 1000, feed);
        view.relay = self.relay.is_some();
        self.archive = Some(view);
        self.select(i);
        self.set_maximized(Some(i));
        self.start_queue.retain(|&q| q != i);
        let t = &mut self.tiles[i];
        t.sub.stop_detached();
        t.sub.state = State::Idle;
        t.sub.set_hidden(true);
        let _ = t.sub.slot.take();
        tracing::info!("{}: архів", self.tiles[i].spec.label);
        self.archive_open_day(day, at);
    }

    /// Назад до живого відео розгорнутої камери.
    fn exit_archive(&mut self) {
        self.close_archive(true);
    }

    /// Закрити архів; `live` — запустити основний потік розгорнутої камери (при
    /// перемиканні камери архіву він одразу зупинився б).
    fn close_archive(&mut self, live: bool) {
        let Some(mut a) = self.archive.take() else {
            return;
        };
        // Меню архіву після його закриття не має сенсу; клік до виходу — не перший
        // клік подвійного.
        self.context = None;
        self.last_click = None;
        a.feed.stop_detached();
        let _ = a.feed.slot.take();
        self.archive_generation = a.feed.generation;
        self.archive_old.push(a.feed);
        let i = a.tile;
        self.tiles[i].sub.set_hidden(false);
        if let Some(gpu) = self.gpu.as_mut() {
            gpu.clear(i);
        }
        tracing::info!("{}: архів закрито, живе відео", self.tiles[i].spec.label);
        if !self.paused {
            self.start_feed(i, Kind::Sub);
            if live && self.maximized == Some(i) {
                self.begin_main(i);
            }
        }
        self.update_title();
        self.redraw_window();
    }

    /// Показати добу `day`: новий пошук відрізків і старт з `at` (див. `enter_archive`).
    fn archive_open_day(&mut self, day: RecTime, at: Option<i64>) {
        let now = archive::local_now();
        let today = now.day_start();
        let day = day.day_start();
        if day.seconds() > today.seconds() {
            return;
        }
        let Some(a) = self.archive.as_mut() else {
            return;
        };
        a.feed.stop_detached();
        let _ = a.feed.slot.take();
        a.feed.state = State::Idle;
        a.day = day.seconds() * 1000;
        a.today = day == today;
        a.records.clear();
        a.unavailable.clear();
        a.seek = None;
        a.resume_at = None;
        a.paused = false;
        a.pending_pause = false;
        a.waiting = None;
        a.fallback.clear();
        let tile = a.tile;
        if let Some(gpu) = self.gpu.as_mut() {
            gpu.clear(tile);
        }
        tracing::info!("архів: доба {}", &day.isapi()[..10]);
        let start = match at {
            Some(s) => Start::At((day.seconds() + s) * 1000),
            None if day == today => Start::Recent((now.seconds() - archive::TODAY_LAG_S) * 1000),
            None => Start::First,
        };
        // Старт чекає на список відрізків (~0,6 с), щоб не почати в прогалині;
        // без ISAPI — одразу.
        if let Some(a) = self.archive.as_mut() {
            a.waiting = Some(start);
        }
        if !self.start_search() {
            if let Some(a) = self.archive.as_mut() {
                a.waiting = None;
            }
            self.archive_start(start);
        }
        self.update_title();
        self.redraw_window();
    }

    /// Запустити пошук відрізків доби; `false` — пошуку не буде (без ISAPI чи потоку).
    fn start_search(&mut self) -> bool {
        self.search_generation += 1;
        let generation = self.search_generation;
        let cfg = self.isapi_config();
        let relay = self
            .relay
            .as_ref()
            .map(|r| (Arc::clone(&r.relay), r.serial.clone()));
        let Some(a) = self.archive.as_mut() else {
            return false;
        };
        a.search_generation = generation;
        if let Some((relay, serial)) = relay {
            a.search = Search::Running;
            let proxy = self.proxy.clone();
            let started =
                archive::spawn_relay_search(relay, serial, a.channel, a.day_time(), move |r| {
                    let _ = proxy.send_event(UserEvent::Search(generation, r));
                });
            if !started {
                a.search = Search::Failed(
                    tr(
                        "потік пошуку не запустився",
                        "the search thread did not start",
                    )
                    .into(),
                );
            }
            return started;
        }
        let Some(cfg) = cfg else {
            a.search = Search::Unavailable;
            return false;
        };
        a.search = Search::Running;
        let proxy = self.proxy.clone();
        let started = archive::spawn_search(cfg, a.channel, a.day_time(), move |r| {
            let _ = proxy.send_event(UserEvent::Search(generation, r));
        });
        if !started {
            a.search = Search::Failed(
                tr(
                    "потік пошуку не запустився",
                    "the search thread did not start",
                )
                .into(),
            );
        }
        started
    }

    /// Запустити воркер архіву з часу `t` (мс).
    fn archive_play(&mut self, t: i64) {
        let Some(a) = self.archive.as_ref() else {
            return;
        };
        let day = a.day_time();
        // Через Hik-Connect — джерело ретранслятора з каналом (архів — лише основний потік).
        let channel = a.relay.then_some(a.channel);
        let mut cfg = self.config(a.feed.url(), Kind::Main, channel);
        cfg.live = false;
        cfg.repeat = false;
        // Через Hik-Connect — один запис за раз: ретранслятор не перескакує прогалини, а
        // кінець запису одразу дає `Ended` і перехід до наступного.
        let (t, end) = if a.relay {
            archive::relay_range(&a.records, t, day.next_day().seconds() * 1000)
        } else {
            (t, day.next_day().seconds() * 1000)
        };
        cfg.archive = Some(Archive {
            start: day,
            end: RecTime::from_seconds(end.div_euclid(1000)),
        });
        cfg.archive_from = Some(RecTime::from_seconds(t.div_euclid(1000)));
        let proxy = self.proxy.clone();
        let paused = self.paused;
        let a = self.archive.as_mut().expect("перевірено вище");
        a.waiting = None;
        a.fallback.clear();
        a.paused = false;
        a.pending_pause = false;
        // Вікно приховане: почати, коли його знову буде видно.
        if paused {
            a.resume_at = Some(t);
            a.feed.state = State::Paused;
            return;
        }
        a.seek = Some((t, Instant::now()));
        a.resume_at = None;
        a.feed.stop_detached();
        let _ = a.feed.slot.take();
        a.feed.start(cfg, move |generation, e| {
            let _ = proxy.send_event(UserEvent::Archive(generation, e));
        });
        if a.speed != Speed::Normal
            && let Some(s) = a.feed.source()
        {
            s.send(Control::Speed(a.speed));
        }
        tracing::info!("архів: відтворення з {}", clock(t));
        self.redraw_window();
    }

    /// Перейти до часу `t` (мс) з урахуванням прогалин.
    fn archive_seek(&mut self, t: i64, forward: bool) {
        let Some(a) = self.archive.as_mut() else {
            return;
        };
        let Some(t) = a.snap(t, forward) else {
            tracing::info!(
                "архів: {} запису за цю добу немає",
                if forward { "далі" } else { "раніше" }
            );
            return;
        };
        // Через Hik-Connect перемотка — нове відтворення з межами запису.
        let live = !a.relay
            && matches!(
                a.feed.state,
                State::Running | State::Opened | State::Connecting { .. } | State::Retrying { .. }
            );
        match a.feed.source() {
            Some(source) if live => {
                source.send(Control::Seek(RecTime::from_seconds(t.div_euclid(1000))));
                a.seek = Some((t, Instant::now()));
                a.fallback.clear();
                a.paused = false;
                tracing::info!("архів: перемотка на {}", clock(t));
                self.redraw_window();
            }
            // Воркер завершився (кінець запису, немає запису): запустити заново.
            _ => self.archive_play(t),
        }
    }

    /// Повідомлення поверх вікна на [`NOTICE`].
    fn notify(&mut self, text: String) {
        self.notice = Some((text, Instant::now()));
        self.redraw_window();
    }

    /// Стоп-кадр: останній показаний кадр камери архіву, розгорнутої чи вибраної плитки —
    /// JPEG у фоні в теці зображень. Час у назві — час кадру архіву або поточний.
    fn snapshot(&mut self) {
        let i = match &self.archive {
            Some(a) => a.tile,
            None => self.maximized.unwrap_or(self.selected),
        };
        let Some(t) = self.tiles.get(i) else {
            return;
        };
        let Some(image) = t.image.clone() else {
            self.notify(
                tr(
                    "Стоп-кадр: камера ще не показала кадру",
                    "Snapshot: the camera has not shown a frame yet",
                )
                .into(),
            );
            return;
        };
        let Some(dir) = capture::dir(capture::Kind::Picture) else {
            self.notify(
                tr(
                    "Стоп-кадр не збережено: не знайдено домашньої теки",
                    "Snapshot not saved: home folder not found",
                )
                .into(),
            );
            return;
        };
        let at = image
            .frame
            .time_ms
            .map(|ms| RecTime::from_seconds(ms.div_euclid(1000)))
            .unwrap_or_else(archive::local_now);
        let name = capture::file_name(self.current_name.as_deref(), &t.spec.label, at, "jpg");
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let saved = hikview_core::panic::catch(|| {
                hikview_stream::jpeg::encode(&image.frame).and_then(|jpeg| {
                    std::fs::create_dir_all(&dir)
                        .map_err(|e| trf!("тека {}: {e}", "folder {}: {e}", dir.display()))?;
                    let (path, mut file) = capture::create_free(&dir, &name)
                        .map_err(|e| format!("{}: {e}", dir.join(&name).display()))?;
                    if let Err(e) = std::io::Write::write_all(&mut file, &jpeg) {
                        let _ = std::fs::remove_file(&path);
                        return Err(format!("{}: {e}", path.display()));
                    }
                    Ok(path)
                })
            })
            .unwrap_or_else(|p| Err(trf!("внутрішня помилка: {p}", "internal error: {p}")));
            let text = match saved {
                Ok(p) => trf!("Стоп-кадр збережено: {}", "Snapshot saved: {}", p.display()),
                Err(e) => trf!("Стоп-кадр не збережено: {e}", "Snapshot not saved: {e}"),
            };
            tracing::info!("{text}");
            let _ = proxy.send_event(UserEvent::Notice(text));
        });
    }

    /// Зберегти фрагмент архіву навколо позиції (до 3 хв) у MP4: файл запису реєстратора
    /// завантажується у фоні (ISAPI download) і перепаковується без перекодування.
    fn save_clip(&mut self) {
        if self.clip.is_some() {
            return;
        }
        let Some(a) = &self.archive else {
            return;
        };
        if a.relay {
            self.notify(
                tr(
                    "Через Hik-Connect збереження відео поки немає",
                    "Saving video through Hik-Connect is not available yet",
                )
                .into(),
            );
            return;
        }
        let Some(pos) = a.position() else {
            self.notify(
                tr(
                    "Відео не збережено: позиція відтворення ще невідома",
                    "Video not saved: the playback position is not known yet",
                )
                .into(),
            );
            return;
        };
        let Search::Done(found) = &a.search else {
            self.notify(
                tr(
                    "Відео не збережено: список записів ще не отримано",
                    "Video not saved: the recording list has not been received yet",
                )
                .into(),
            );
            return;
        };
        let Some((file, from, to)) = capture::clip_range(&found.records, &found.files, pos) else {
            self.notify(
                tr(
                    "Відео не збережено: у цій точці немає файла запису",
                    "Video not saved: there is no recording file at this point",
                )
                .into(),
            );
            return;
        };
        let (uri, file_start) = (file.uri.clone(), file.start);
        let label = self.tiles[a.tile].spec.label.clone();
        let Some(cfg) = self.isapi_config() else {
            self.notify(
                tr(
                    "Відео не збережено: немає доступу до ISAPI реєстратора",
                    "Video not saved: no access to the recorder’s ISAPI",
                )
                .into(),
            );
            return;
        };
        let Some(dir) = capture::dir(capture::Kind::Video) else {
            self.notify(
                tr(
                    "Відео не збережено: не знайдено домашньої теки",
                    "Video not saved: home folder not found",
                )
                .into(),
            );
            return;
        };
        let name = capture::file_name(
            self.current_name.as_deref(),
            &label,
            RecTime::from_seconds((file_start + from).div_euclid(1000)),
            "mp4",
        );
        let job = ClipJob {
            cancel: Arc::new(AtomicBool::new(false)),
            bytes: Arc::new(AtomicU64::new(0)),
            remuxing: Arc::new(AtomicBool::new(false)),
        };
        let (cancel, bytes, remuxing) = (
            Arc::clone(&job.cancel),
            Arc::clone(&job.bytes),
            Arc::clone(&job.remuxing),
        );
        let proxy = self.proxy.clone();
        tracing::info!(
            "відео: {} — {} з файла {}",
            clock(file_start + from),
            clock(file_start + to),
            uri
        );
        let spawned = std::thread::Builder::new()
            .name("hikview-clip".into())
            .spawn(move || {
                use std::sync::atomic::Ordering::Relaxed;
                let part = dir.join(format!(".{name}.download"));
                let tmp = dir.join(format!(".{name}.part.mp4"));
                capture::remove_stale_parts(&dir);
                let saved = hikview_core::panic::catch(
                    || -> Result<(std::path::PathBuf, hikview_stream::clip::ClipInfo), String> {
                        std::fs::create_dir_all(&dir)
                            .map_err(|e| trf!("тека {}: {e}", "folder {}: {e}", dir.display()))?;
                        let client = hikview_isapi::Client::new(cfg).map_err(|e| e.to_string())?;
                        let file = std::fs::File::create(&part)
                            .map_err(|e| format!("{}: {e}", part.display()))?;
                        let mut out = std::io::BufWriter::new(file);
                        let mut next = 0;
                        client
                            .download(&uri, &mut out, Duration::from_secs(600), |b| {
                                bytes.store(b, Relaxed);
                                if b >= next {
                                    next = b + (1 << 20);
                                    let _ = proxy.send_event(UserEvent::ClipProgress);
                                }
                                !cancel.load(Relaxed)
                            })
                            .map_err(|e| trf!("завантаження: {e}", "download: {e}"))?;
                        std::io::Write::flush(&mut out)
                            .map_err(|e| format!("{}: {e}", part.display()))?;
                        drop(out);
                        if cancel.load(Relaxed) {
                            return Err(tr("скасовано", "cancelled").into());
                        }
                        remuxing.store(true, Relaxed);
                        let _ = proxy.send_event(UserEvent::ClipProgress);
                        let info = hikview_stream::clip::remux(&part, &tmp, from, to, &cancel)?;
                        // Назва займається атомарно, потім файл ставиться на її місце.
                        let (path, _) = capture::create_free(&dir, &name)
                            .map_err(|e| format!("{}: {e}", dir.join(&name).display()))?;
                        std::fs::rename(&tmp, &path).map_err(|e| {
                            let _ = std::fs::remove_file(&path);
                            format!("{}: {e}", path.display())
                        })?;
                        Ok((path, info))
                    },
                )
                .unwrap_or_else(|p| Err(trf!("внутрішня помилка: {p}", "internal error: {p}")));
                let _ = std::fs::remove_file(&part);
                let text = match saved {
                    Ok((path, info)) => trf!(
                        "Відео збережено ({} с): {}",
                        "Video saved ({} s): {}",
                        info.duration_ms / 1000,
                        path.display()
                    ),
                    Err(e) => {
                        let _ = std::fs::remove_file(&tmp);
                        trf!("Відео не збережено: {e}", "Video not saved: {e}")
                    }
                };
                tracing::info!("{text}");
                let _ = proxy.send_event(UserEvent::ClipDone(text));
            });
        match spawned {
            Ok(_) => {
                self.clip = Some(job);
                self.redraw_window();
            }
            Err(e) => self.notify(trf!("Відео не збережено: {e}", "Video not saved: {e}")),
        }
    }

    /// Крок архіву на паузі; під час відтворення спершу ставить паузу.
    fn archive_step(&mut self, step: Step) {
        // Назад — перемотка на 1 с чи 10 с з паузою на першому кадрі (рішення користувача:
        // крок назад через RTSP ненадійний); вперед — точний крок.
        match step {
            Step::FrameBack => return self.archive_back(1_000),
            Step::KeyBack => return self.archive_back(10_000),
            Step::FrameForward | Step::KeyForward => {}
        }
        let Some(a) = self.archive.as_mut() else {
            return;
        };
        if a.relay {
            self.notify(
                tr(
                    "Через Hik-Connect покрокового перегляду немає",
                    "Frame stepping is not available through Hik-Connect",
                )
                .into(),
            );
            return;
        }
        let Some(source) = a.feed.source() else {
            return;
        };
        if a.feed.state != State::Running || a.seek.is_some() {
            return;
        }
        // Попередній крок ще йде: нові команди не накопичуються.
        if a.stepping_now() {
            return;
        }
        if !a.paused {
            a.paused = true;
            source.send(Control::Pause);
        }
        let stats = source.stats();
        a.stepping = Some((
            stats.frames.load(std::sync::atomic::Ordering::Relaxed),
            stats.steps.load(std::sync::atomic::Ordering::Relaxed),
            Instant::now(),
        ));
        source.send(Control::Step(step));
        self.redraw_window();
    }

    /// Перемотка назад на `ms` від показаного кадру з паузою на першому кадрі.
    fn archive_back(&mut self, ms: i64) {
        let Some(a) = self.archive.as_ref() else {
            return;
        };
        if a.feed.state != State::Running || a.seek.is_some() || a.stepping_now() {
            return;
        }
        let Some(p) = a.position() else {
            return;
        };
        self.archive_seek(p - ms, false);
        if let Some(a) = self.archive.as_mut()
            && a.seek.is_some()
        {
            a.pending_pause = true;
        }
    }

    fn archive_toggle_pause(&mut self) {
        let Some(a) = self.archive.as_mut() else {
            return;
        };
        // Поки крок виконується, пауза й продовження не накопичуються.
        if a.stepping_now() {
            return;
        }
        match (&a.feed.state, a.feed.source()) {
            (State::Running, Some(s)) if a.seek.is_none() => {
                a.paused = !a.paused;
                let at = a.position().map(clock).unwrap_or_else(|| "—".into());
                tracing::info!(
                    "архів: {} на {at}",
                    if a.paused {
                        "пауза"
                    } else {
                        "продовження"
                    }
                );
                s.send(if a.paused {
                    Control::Pause
                } else {
                    Control::Resume
                });
            }
            // Після кінця запису чи помилки пробіл запускає відтворення знову.
            (State::Ended | State::Failed(_), _) => {
                if let Some(t) = a.position() {
                    self.archive_play(t);
                }
                return;
            }
            // Перевідкриття джерелом (крок назад за кеш, продовження після кроку): воно
            // стане на паузу після першого кадру, тож пробіл тут — продовження.
            (_, Some(s)) if a.paused => {
                a.paused = false;
                a.pending_pause = false;
                tracing::info!("архів: продовження під час перевідкриття");
                s.send(Control::Resume);
            }
            // Буферизація: пауза поставиться з першим кадром.
            _ => a.pending_pause = !a.pending_pause,
        }
        self.redraw_window();
    }

    fn archive_speed(&mut self, speed: Speed) {
        let Some(a) = self.archive.as_mut() else {
            return;
        };
        if a.relay && speed != Speed::Normal {
            tracing::info!(
                "архів через Hik-Connect: лише швидкість x1 (ретранслятор віддає запис у реальному часі)"
            );
            return;
        }
        a.speed = speed;
        if let Some(s) = a.feed.source() {
            s.send(Control::Speed(speed));
        }
        self.redraw_window();
    }

    /// Клавіші архіву; `false` — клавішу обробляє звичайний режим (F, F11, I).
    fn archive_key(&mut self, logical: &Key, physical: PhysicalKey) -> bool {
        let PhysicalKey::Code(code) = physical else {
            return true;
        };
        let shift = self.modifiers.shift_key();
        let plain = self.modifiers.is_empty() || self.modifiers == ModifiersState::SHIFT;
        let step = if shift { 60_000 } else { 10_000 };
        let position = self.archive.as_ref().and_then(|a| a.position());
        let day = self.archive.as_ref().map_or(0, |a| a.day);
        match code {
            KeyCode::KeyF | KeyCode::KeyI | KeyCode::F11 => return false,
            KeyCode::Escape | KeyCode::KeyA if plain => self.exit_archive(),
            KeyCode::Space => self.archive_toggle_pause(),
            KeyCode::ArrowLeft => self.archive_seek(position.unwrap_or(day) - step, false),
            KeyCode::ArrowRight => self.archive_seek(position.unwrap_or(day) + step, true),
            KeyCode::BracketLeft => self.archive_speed(Speed::Half),
            KeyCode::BracketRight => self.archive_speed(Speed::Normal),
            KeyCode::PageUp => self.archive_shift_day(-1),
            KeyCode::PageDown => self.archive_shift_day(1),
            KeyCode::Home => self.archive_today(),
            KeyCode::KeyZ if plain => self.archive_zoom(),
            KeyCode::KeyL if plain => self.archive_toggle_records(),
            KeyCode::KeyC if self.modifiers.is_empty() => {
                self.list_open = !self.list_open;
                self.redraw_window();
            }
            c if self.modifiers.is_empty() && digit(c).is_some() => {
                if let Some(d) = digit(c).filter(|&d| d < self.tiles.len()) {
                    self.archive_switch(d);
                }
            }
            KeyCode::KeyS if self.modifiers.is_empty() => self.snapshot(),
            // `,` — назад на 1 с (з Shift — на 10 с); `.` — кадр вперед (з Shift — ключовий).
            KeyCode::Comma if plain => self.archive_step(if shift {
                Step::KeyBack
            } else {
                Step::FrameBack
            }),
            KeyCode::Period if plain => self.archive_step(if shift {
                Step::KeyForward
            } else {
                Step::FrameForward
            }),
            _ => {}
        }
        // Escape без розпізнаної фізичної клавіші (рідкісні розкладки) — за логічною.
        if *logical == Key::Named(NamedKey::Escape) && self.archive.is_some() {
            self.exit_archive();
        }
        true
    }

    fn archive_shift_day(&mut self, days: i64) {
        if let Some(a) = self.archive.as_ref() {
            let day = a.day_time().add_seconds(days * 86_400);
            self.archive_open_day(day, None);
        }
    }

    fn archive_today(&mut self) {
        self.archive_open_day(archive::local_now().day_start(), None);
    }

    /// Перемотати на `delta` мс від поточної позиції (кнопки −1 хв … +1 хв).
    fn archive_jump(&mut self, delta: i64) {
        let Some(a) = self.archive.as_ref() else {
            return;
        };
        let from = a.position().unwrap_or(a.day);
        self.archive_seek(from + delta, delta > 0);
    }

    /// Архів іншої камери з того самого моменту: доба і позиція зберігаються, у
    /// прогалині відтворення почнеться з наступного запису.
    fn archive_switch(&mut self, i: usize) {
        let Some(a) = self.archive.as_ref() else {
            return;
        };
        if a.tile == i || !self.view.is_on(i) || self.tiles[i].spec.channel.is_none() {
            return;
        }
        let day = a.day_time();
        let at = a.target().map(|p| p.div_euclid(1000) - day.seconds());
        self.close_archive(false);
        self.enter_archive(i, Some(day), at);
    }

    /// Сусідня камера з архівом (по черзі показу) — її архів з того самого часу.
    fn archive_step_camera(&mut self, d: i64) {
        let Some(tile) = self.archive.as_ref().map(|a| a.tile) else {
            return;
        };
        let order: Vec<usize> = self
            .view
            .shown()
            .into_iter()
            .filter(|&t| self.tiles[t].spec.channel.is_some())
            .collect();
        if let Some(next) = archive::neighbour(&order, tile, d) {
            self.archive_switch(next);
        }
    }

    fn archive_toggle_records(&mut self) {
        if let Some(a) = self.archive.as_mut() {
            a.list_open = !a.list_open;
        }
        self.redraw_window();
    }

    fn archive_zoom(&mut self) {
        if let Some(a) = self.archive.as_mut() {
            a.zoom = a.zoom.toggle();
            self.redraw_window();
        }
    }

    /// Чи показувати верхню панель і кнопки плитки: список камер відкрито, миша рухалася
    /// нещодавно або курсор над панеллю чи кнопками.
    fn toolbar_visible(&self, ppp: f32) -> bool {
        let cursor = egui::pos2(self.cursor.0 as f32 / ppp, self.cursor.1 as f32 / ppp);
        let over = |r: Option<egui::Rect>| r.is_some_and(|r| r.expand(8.0).contains(cursor));
        self.list_open
            || self.last_motion.elapsed() < TOOLBAR_HIDE
            || over(self.toolbar_rect.get())
            || over(self.buttons_rect.get())
    }

    /// Вибір розкладки і кнопка «Розмістити» (верхня панель).
    fn layout_menu(&self, ui: &mut egui::Ui, actions: &mut Vec<UiAction>) {
        let (cols, rows) = self.dims();
        // Значок і поточна сітка (стан, тому текстом).
        let current = egui::RichText::new(format!("{} {cols}×{rows}", icons::ph::GRID_NINE))
            .color(icons::Tone::Nav.color(ui.visuals().dark_mode));
        egui::ComboBox::from_id_salt("layout")
            .selected_text(current)
            .show_ui(ui, |ui| {
                if ui
                    .selectable_label(
                        self.layout == Layout::Auto,
                        tr("Авто: усі відмічені", "Auto: all ticked"),
                    )
                    .clicked()
                {
                    actions.push(UiAction::SetLayout(Layout::Auto));
                }
                for (n, cols, rows) in grid::PRESETS {
                    let l = Layout::Grid { cols, rows };
                    if ui
                        .selectable_label(self.layout == l, format!("{n} ({cols}×{rows})"))
                        .clicked()
                    {
                        actions.push(UiAction::SetLayout(l));
                    }
                }
            })
            .response
            .on_hover_text(tr(
                "Розкладка сітки; камер більше, ніж клітинок, — сторінки",
                "Grid layout; with more cameras than cells — pages",
            ));
        if icons::button(
            ui,
            icons::ph::MAGIC_WAND,
            icons::Tone::Nav,
            tr(
                "Розмістити: усі відмічені камери на одному екрані з найбільшою площею відео",
                "Arrange: all ticked cameras on one screen with the largest video area",
            ),
        )
        .clicked()
        {
            actions.push(UiAction::SetLayout(Layout::Auto));
        }
    }

    /// Верхня панель: список камер, сітка, сторінки, розгортання, архів, інформація,
    /// повний екран.
    fn toolbar(&self, ctx: &egui::Context, actions: &mut Vec<UiAction>) -> egui::Rect {
        let pal = palette::of_ctx(ctx);
        let fullscreen = self
            .gpu
            .as_ref()
            .is_some_and(|g| g.window.fullscreen().is_some());
        let target = self.maximized.unwrap_or(self.selected);
        let can_archive = self.has_archive()
            && self
                .tiles
                .get(target)
                .is_some_and(|t| t.spec.channel.is_some());
        let pages = self.pages();
        egui::Area::new(egui::Id::unique("toolbar"))
            .order(egui::Order::Foreground)
            .fixed_pos(egui::pos2(8.0, 8.0))
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(pal.plate)
                    .corner_radius(4.0)
                    .inner_margin(6.0)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            if self.devices_mode
                                && icons::button(
                                    ui,
                                    icons::ph::HARD_DRIVES,
                                    icons::Tone::Nav,
                                    tr("Пристрої: назад до списку", "Devices: back to the list"),
                                )
                                .clicked()
                            {
                                actions.push(UiAction::Devices);
                            }
                            if icons::toggle(
                                ui,
                                self.list_open,
                                icons::ph::VIDEO_CAMERA,
                                icons::Tone::Nav,
                                tr("Список камер (C)", "Camera list (C)"),
                            )
                            .clicked()
                            {
                                actions.push(UiAction::ToggleList);
                            }
                            if self.has_events() {
                                let active =
                                    self.journal.next_change(Instant::now()).is_some();
                                if icons::toggle(
                                    ui,
                                    self.events_open,
                                    if active {
                                        icons::ph::BELL_RINGING
                                    } else {
                                        icons::ph::BELL
                                    },
                                    if active {
                                        icons::Tone::Danger
                                    } else {
                                        icons::Tone::Nav
                                    },
                                    tr("Події (E)", "Events (E)"),
                                )
                                .clicked()
                                {
                                    actions.push(UiAction::ToggleEvents);
                                }
                            }
                            ui.separator();
                            self.layout_menu(ui, actions);
                            if pages > 1 && self.maximized.is_none() {
                                if icons::button_enabled(
                                    ui,
                                    self.page > 0,
                                    icons::ph::CARET_LEFT,
                                    icons::Tone::Nav,
                                    tr("Попередня сторінка (PageUp)", "Previous page (PageUp)"),
                                    tr("Це перша сторінка", "This is the first page"),
                                )
                                .clicked()
                                {
                                    actions.push(UiAction::Page(-1));
                                }
                                ui.label(format!("{}/{}", self.page + 1, pages));
                                if icons::button_enabled(
                                    ui,
                                    self.page + 1 < pages,
                                    icons::ph::CARET_RIGHT,
                                    icons::Tone::Nav,
                                    tr("Наступна сторінка (PageDown)", "Next page (PageDown)"),
                                    tr("Це остання сторінка", "This is the last page"),
                                )
                                .clicked()
                                {
                                    actions.push(UiAction::Page(1));
                                }
                            }
                            ui.separator();
                            if self.tiles.len() > 1
                                && icons::toggle(
                                    ui,
                                    self.maximized.is_some(),
                                    icons::ph::CORNERS_OUT,
                                    icons::Tone::Nav,
                                    tr("Розгорнути вибрану камеру на все вікно (Enter, подвійний клік)", "Expand the selected camera to the whole window (Enter, double-click)"),
                                )
                                .clicked()
                            {
                                actions.push(UiAction::ToggleMaximize);
                            }
                            if icons::button_enabled(
                                ui,
                                can_archive,
                                icons::ph::CLOCK_COUNTER_CLOCKWISE,
                                icons::Tone::Media,
                                tr("Архів: запис вибраної камери (A)", "Archive: recordings of the selected camera (A)"),
                                tr("Архів є лише для камер реєстратора чи Hik-Connect", "Archive is only available for recorder or Hik-Connect cameras"),
                            )
                            .clicked()
                            {
                                actions.push(UiAction::Archive(target));
                            }
                            if icons::button(
                                ui,
                                icons::ph::CAMERA,
                                icons::Tone::Media,
                                tr("Знімок: стоп-кадр вибраної камери в JPEG (S)", "Snapshot: a JPEG still of the selected camera (S)"),
                            )
                            .clicked()
                            {
                                actions.push(UiAction::Snapshot);
                            }
                            if let Some(a) = menu::menu_button(ui, self.menu_choice()) {
                                actions.push(UiAction::Menu(a));
                            }
                            if icons::toggle(
                                ui,
                                self.info_overlay,
                                icons::ph::INFO,
                                icons::Tone::Nav,
                                tr("Технічна інформація на плитках (I)", "Technical info on tiles (I)"),
                            )
                            .clicked()
                            {
                                actions.push(UiAction::ToggleInfo);
                            }
                            if icons::toggle(
                                ui,
                                fullscreen,
                                icons::ph::ARROWS_OUT,
                                icons::Tone::Nav,
                                tr("Повний екран (F, F11)", "Full screen (F, F11)"),
                            )
                            .clicked()
                            {
                                actions.push(UiAction::Fullscreen);
                            }
                        });
                    });
            })
            .response
            .rect
    }

    /// Кнопки в правому нижньому куті плитки `i` (прямокутник `r`, точки): розгорнути або
    /// повернутися до сітки, сусідні камери, архів, інформація.
    fn tile_buttons(
        &self,
        ctx: &egui::Context,
        i: usize,
        r: egui::Rect,
        actions: &mut Vec<UiAction>,
    ) -> egui::Rect {
        let pal = palette::of_ctx(ctx);
        let maximized = self.maximized == Some(i);
        let can_archive = self.has_archive() && self.tiles[i].spec.channel.is_some();
        let many = self.tiles.len() > 1;
        let id = egui::Id::unique(("tile_buttons", i));
        let before = ctx.memory(|m| m.area_rect(id)).map(|r| r.size());
        let response = egui::Area::new(id)
            .order(egui::Order::Foreground)
            .pivot(egui::Align2::RIGHT_BOTTOM)
            .fixed_pos(r.right_bottom() - egui::vec2(LABEL_MARGIN + 2.0, LABEL_MARGIN + 2.0))
            .constrain(true)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(pal.plate)
                    .corner_radius(3.0)
                    .inner_margin(3.0)
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            if maximized && many {
                                let shown = self.view.shown();
                                let pos = shown.iter().position(|&t| t == i);
                                let has_prev = pos.is_some_and(|p| p > 0);
                                let has_next = pos.is_some_and(|p| p + 1 < shown.len());
                                if icons::button_enabled(
                                    ui,
                                    has_prev,
                                    icons::ph::CARET_LEFT,
                                    icons::Tone::Nav,
                                    tr("Попередня камера (←)", "Previous camera (←)"),
                                    tr("Це перша камера", "This is the first camera"),
                                )
                                .clicked()
                                {
                                    actions.push(UiAction::Step(-1));
                                }
                                if icons::button_enabled(
                                    ui,
                                    has_next,
                                    icons::ph::CARET_RIGHT,
                                    icons::Tone::Nav,
                                    tr("Наступна камера (→)", "Next camera (→)"),
                                    tr("Це остання камера", "This is the last camera"),
                                )
                                .clicked()
                                {
                                    actions.push(UiAction::Step(1));
                                }
                                if icons::button(
                                    ui,
                                    icons::ph::CORNERS_IN,
                                    icons::Tone::Nav,
                                    tr("До сітки (Esc)", "Back to grid (Esc)"),
                                )
                                .clicked()
                                {
                                    actions.push(UiAction::ToggleMaximize);
                                }
                            } else if many
                                && icons::button(
                                    ui,
                                    icons::ph::CORNERS_OUT,
                                    icons::Tone::Nav,
                                    tr(
                                        "Розгорнути на все вікно (Enter, подвійний клік)",
                                        "Expand to the whole window (Enter, double-click)",
                                    ),
                                )
                                .clicked()
                            {
                                actions.push(UiAction::Maximize(i));
                            }
                            if can_archive
                                && icons::button(
                                    ui,
                                    icons::ph::CLOCK_COUNTER_CLOCKWISE,
                                    icons::Tone::Media,
                                    tr(
                                        "Архів: запис цієї камери (A)",
                                        "Archive: recordings of this camera (A)",
                                    ),
                                )
                                .clicked()
                            {
                                actions.push(UiAction::Archive(i));
                            }
                            if icons::toggle(
                                ui,
                                self.info_overlay,
                                icons::ph::INFO,
                                icons::Tone::Nav,
                                tr("Технічна інформація (I)", "Technical info (I)"),
                            )
                            .clicked()
                            {
                                actions.push(UiAction::ToggleInfo);
                            }
                        });
                    });
            })
            .response;
        // Розмір з'являється після кадру: якщо набір кнопок змінився, наступний кадр
        // поставить їх на місце.
        if before != Some(response.rect.size()) {
            ctx.request_repaint();
        }
        response.rect
    }

    /// Список камер зліва: стан, вибір, розгортання, архів.
    fn camera_list(
        &self,
        ctx: &egui::Context,
        screen: egui::Rect,
        now: Instant,
        actions: &mut Vec<UiAction>,
    ) -> egui::Rect {
        let pal = palette::of_ctx(ctx);
        let can_archive = self.has_archive();
        egui::Area::new(egui::Id::unique("camera_list"))
            .order(egui::Order::Foreground)
            .fixed_pos(egui::pos2(8.0, TOOLBAR_ZONE))
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(pal.plate)
                    .corner_radius(4.0)
                    .inner_margin(6.0)
                    .show(ui, |ui| {
                        ui.set_width(280.0);
                        // В архіві сітку не змінюють: розкладка й галки — після виходу.
                        let in_archive = self.archive.is_some();
                        ui.horizontal(|ui| {
                            if icons::button_enabled(
                                ui,
                                !in_archive,
                                icons::ph::MAGIC_WAND,
                                icons::Tone::Nav,
                                tr("Розмістити: усі відмічені камери на одному екрані з найбільшою площею відео", "Arrange: all ticked cameras on one screen with the largest video area"),
                                tr("В архіві сітка не змінюється", "The grid does not change in the archive"),
                            )
                            .clicked()
                            {
                                actions.push(UiAction::SetLayout(Layout::Auto));
                            }
                            ui.label(
                                egui::RichText::new(trf!(
                                    "показано {} з {}", "{} of {} shown",
                                    self.view.shown().len(),
                                    self.tiles.len()
                                ))
                                .color(pal.muted),
                            );
                        });
                        ui.add_space(2.0);
                        egui::ScrollArea::vertical()
                            .max_height((screen.height() - TOOLBAR_ZONE - 56.0).max(60.0))
                            .show(ui, |ui| {
                                for &i in self.view.order() {
                                    let t = &self.tiles[i];
                                    ui.horizontal(|ui| {
                                        let mut on = self.view.is_on(i);
                                        if ui
                                            .add_enabled(!in_archive, egui::Checkbox::without_text(&mut on))
                                            .on_hover_text(
                                                tr("Показувати камеру; без галки потік не запускається", "Show the camera; unticked, its stream does not start"),
                                            )
                                            .on_disabled_hover_text(tr("В архіві галки не змінюються", "Ticks do not change in the archive"))
                                            .changed()
                                        {
                                            actions.push(UiAction::SetOn(i, on));
                                        }
                                        let name = ui
                                            .selectable_label(
                                                i == self.selected,
                                                format!("{}. {}", i + 1, t.spec.label),
                                            )
                                            .on_hover_text(
                                                tr("Клік — вибрати, подвійний клік — розгорнути", "Click — select, double-click — expand"),
                                            );
                                        if name.double_clicked() {
                                            actions.push(UiAction::Maximize(i));
                                        } else if name.clicked() {
                                            actions.push(UiAction::Select(i));
                                        }
                                        let (state, warn) =
                                            t.short_state(now, self.visible(i));
                                        ui.label(
                                            egui::RichText::new(state)
                                                .size(STATE_SIZE)
                                                .color(if warn {
                                                    pal.warn
                                                } else {
                                                    pal.muted
                                                }),
                                        );
                                        if can_archive
                                            && t.spec.channel.is_some()
                                            && self.view.is_on(i)
                                            && icons::button(
                                                ui,
                                                icons::ph::CLOCK_COUNTER_CLOCKWISE,
                                                icons::Tone::Media,
                                                tr("Архів: запис цієї камери", "Archive: recordings of this camera"),
                                            )
                                            .clicked()
                                        {
                                            actions.push(UiAction::Archive(i));
                                        }
                                    });
                                }
                            });
                    });
            })
            .response
            .rect
    }

    /// Список записів за добу праворуч над панеллю архіву (до `bottom`).
    fn records_list(
        ctx: &egui::Context,
        a: &ArchiveView,
        r: egui::Rect,
        bottom: f32,
        actions: &mut Vec<UiAction>,
    ) {
        const WIDTH: f32 = 290.0;
        let pal = palette::of_ctx(ctx);
        let rows = match &a.search {
            Search::Done(f) => archive::day_rows(f),
            _ => Vec::new(),
        };
        let current = a.position().and_then(|p| archive::current_row(&rows, p));
        // Прокрутити до поточного рядка лише тоді, коли він змінився: інакше список не
        // прокрутити вручну.
        let scrolled_id = egui::Id::unique("records_list_scrolled");
        let scrolled: Option<(u64, Option<usize>)> = ctx.data(|d| d.get_temp(scrolled_id));
        let scroll_to = scrolled != Some((a.search_generation, current));
        let top = r.top() + 8.0;
        egui::Area::new(egui::Id::unique("records_list"))
            .order(egui::Order::Foreground)
            .fixed_pos(egui::pos2((r.right() - 8.0 - WIDTH).max(r.left()), top))
            .constrain(false)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(pal.plate)
                    .corner_radius(4.0)
                    .inner_margin(6.0)
                    .show(ui, |ui| {
                        ui.set_width(WIDTH - 12.0);
                        let records: Vec<_> = rows
                            .iter()
                            .filter(|r| r.kind == archive::RowKind::Record)
                            .collect();
                        let header = match &a.search {
                            Search::Running => {
                                tr("Пошук записів…", "Searching recordings…").to_string()
                            }
                            Search::Done(_) if rows.is_empty() => {
                                tr("Записів за добу немає", "No recordings for the day").into()
                            }
                            Search::Done(_) => {
                                let total: i64 = records.iter().map(|r| r.span.len()).sum();
                                trf!(
                                    "Записів: {} · {} год {:02} хв",
                                    "Recordings: {} · {} h {:02} min",
                                    records.len(),
                                    total / 3_600_000,
                                    total / 60_000 % 60
                                )
                            }
                            Search::Failed(_) => tr("Пошук не вдався", "Search failed").into(),
                            Search::Unavailable => tr(
                                "Список недоступний (без ISAPI)",
                                "List unavailable (no ISAPI)",
                            )
                            .into(),
                        };
                        ui.label(egui::RichText::new(header).strong().color(pal.text));
                        ui.add_space(2.0);
                        egui::ScrollArea::vertical()
                            .max_height((bottom - top - 40.0).max(60.0))
                            .show(ui, |ui| {
                                for (i, row) in rows.iter().enumerate() {
                                    let mut text = egui::RichText::new(row.text()).monospace();
                                    if row.kind != archive::RowKind::Record {
                                        text = text.color(pal.muted);
                                    }
                                    let resp = ui
                                        .selectable_label(current == Some(i), text)
                                        .on_hover_text(tr(
                                            "Відтворити з початку",
                                            "Play from the start",
                                        ));
                                    if resp.clicked() {
                                        actions.push(UiAction::Seek(row.span.start));
                                    }
                                    if scroll_to && current == Some(i) {
                                        resp.scroll_to_me(Some(egui::Align::Center));
                                    }
                                }
                            });
                    });
            });
        if scroll_to {
            ctx.data_mut(|d| d.insert_temp(scrolled_id, (a.search_generation, current)));
        }
    }

    /// Виконати дію з накладки.
    fn ui_action(&mut self, action: UiAction) {
        match action {
            UiAction::Day(days) => self.archive_shift_day(days),
            UiAction::Today => self.archive_today(),
            UiAction::Zoom => self.archive_zoom(),
            UiAction::CloseContext => {
                self.context = None;
                self.redraw_window();
            }
            UiAction::Snapshot => self.snapshot(),
            UiAction::ArchivePause => self.archive_toggle_pause(),
            UiAction::ArchiveStep(s) => self.archive_step(s),
            UiAction::SaveClip => self.save_clip(),
            UiAction::Menu(a) => self.menu_action(a),
            UiAction::CloseAbout => self.about_open = false,
            UiAction::Update(a) => self.update_action(a),
            UiAction::CancelClip => {
                if let Some(c) = &self.clip {
                    c.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                }
            }
            UiAction::Seek(t) => self.archive_seek(t, true),
            UiAction::Jump(d) => self.archive_jump(d),
            UiAction::ArchiveSpeed(speed) => self.archive_speed(speed),
            UiAction::ExitArchive => self.exit_archive(),
            UiAction::ArchiveCamera(d) => self.archive_step_camera(d),
            UiAction::GotoTime(ms) => {
                if let Some(day) = self.archive.as_ref().map(|a| a.day) {
                    self.archive_seek(day + ms, true);
                }
            }
            // В архіві вибір іншої камери (список, «Архів» біля камери) — її архів з того
            // самого часу.
            UiAction::Select(i) | UiAction::Maximize(i) | UiAction::Archive(i)
                if self.archive.as_ref().is_some_and(|a| a.tile != i) =>
            {
                self.archive_switch(i)
            }
            UiAction::ToggleRecords => self.archive_toggle_records(),
            UiAction::ToggleList => self.list_open = !self.list_open,
            UiAction::ToggleEvents => self.events_open = !self.events_open,
            UiAction::EventArchive(i, start) => self.event_archive(i, start),
            UiAction::SetOn(..) | UiAction::SetLayout(_) | UiAction::Page(_)
                if self.archive.is_some() => {}
            UiAction::SetLayout(layout) => self.set_layout(layout),
            UiAction::SetOn(i, on) => self.set_on(i, on),
            UiAction::Page(d) => self.set_page(self.page.saturating_add_signed(d as isize)),
            // У розгорнутому режимі вибір камери в списку розгортає її.
            UiAction::Select(i) if self.maximized.is_some() && self.view.is_on(i) => {
                self.select(i);
                self.set_maximized(Some(i));
            }
            UiAction::Select(i) => self.select(i),
            UiAction::Maximize(i) if self.view.is_on(i) => {
                self.select(i);
                self.set_maximized(Some(i));
            }
            UiAction::Maximize(_) => {}
            UiAction::ToggleMaximize => self.toggle_maximized(),
            UiAction::Archive(i) => self.enter_archive(i, None, None),
            UiAction::ToggleInfo => self.info_overlay = !self.info_overlay,
            UiAction::Fullscreen => self.toggle_fullscreen(),
            UiAction::Devices => self.show_devices(),
            UiAction::Step(d) => self.step_maximized(d),
        }
        self.redraw_window();
    }

    /// Подія воркера архіву.
    fn archive_event(&mut self, generation: u64, event: SourceEvent) {
        let Some(a) = self.archive.as_mut() else {
            return;
        };
        if self.paused || !a.feed.running() || a.feed.generation != generation {
            return;
        }
        match &event {
            SourceEvent::Opened(info) => tracing::info!(
                "архів: відкрито {}x{} {}, апаратний пристрій: {}",
                info.width,
                info.height,
                info.codec,
                info.hw_device.as_deref().unwrap_or("немає")
            ),
            SourceEvent::Running => {
                // Старт вдався: запасні моменти більше не потрібні.
                a.fallback.clear();
                if a.pending_pause
                    && let Some(s) = a.feed.source()
                {
                    s.send(Control::Pause);
                    a.paused = true;
                    a.pending_pause = false;
                }
                if let Some((t, since)) = a.seek.take() {
                    tracing::info!(
                        "архів: перший кадр через {:.0} мс (ціль {})",
                        since.elapsed().as_secs_f64() * 1000.0,
                        clock(t)
                    );
                }
            }
            SourceEvent::Retrying {
                error,
                attempt,
                delay,
            } => tracing::warn!(
                "архів: {error}; спроба {attempt}, наступна через {:.1} с",
                delay.as_secs_f64()
            ),
            SourceEvent::Failed(StreamError::NoRecord) if !a.fallback.is_empty() => {
                let next = a.fallback.remove(0);
                let rest = std::mem::take(&mut a.fallback);
                let pause = a.pending_pause;
                tracing::warn!(
                    "архів: запис з {} ще недоступний, старт з {}",
                    a.position().map(clock).unwrap_or_else(|| "—".into()),
                    clock(next)
                );
                self.archive_play(next);
                if let Some(a) = self.archive.as_mut() {
                    a.fallback = rest;
                    a.pending_pause = pause;
                }
                return;
            }
            SourceEvent::Failed(e) => {
                a.seek = None;
                tracing::info!("архів: {e}");
            }
            SourceEvent::Ended => {
                a.seek = None;
                // Ретранслятор Hik-Connect не перескакує прогалини між записами (запис за
                // подією): далі — з початку наступного запису за списком.
                let next = a
                    .relay
                    .then(|| a.position())
                    .flatten()
                    .and_then(|p| archive::next_record(&a.records, p));
                tracing::info!(
                    "архів: кінець запису, позиція {}",
                    a.position().map(clock).unwrap_or_default()
                );
                if let Some(t) = next {
                    tracing::info!("архів: наступний запис з {}", clock(t));
                    self.archive_play(t);
                    return;
                }
                // Сьогодні список записів відстає від ретранслятора (хмара оновлює його із
                // запізненням): повторити пошук і продовжити, якщо запис подовжився.
                if a.relay
                    && a.today
                    && a.waiting.is_none()
                    && let Some(p) = a.position()
                {
                    tracing::info!("архів: оновлення списку записів після {}", clock(p));
                    a.waiting = Some(Start::Continue(p));
                    a.feed.apply(event);
                    self.start_search();
                    self.update_title();
                    self.redraw_window();
                    return;
                }
            }
            SourceEvent::Connecting { .. } => {}
        }
        a.feed.apply(event);
        self.update_title();
        self.redraw_window();
    }

    /// Результат пошуку відрізків.
    fn archive_search_done(&mut self, generation: u64, result: SearchResult) {
        let Some(a) = self.archive.as_mut() else {
            return;
        };
        if a.search_generation != generation {
            return;
        }
        match result {
            Ok(mut found) => {
                if a.today && !a.relay {
                    // Пошук іде до кінця доби: без майбутнього.
                    let now = (archive::local_now().seconds() * 1000).min(a.day + timeline::DAY_MS);
                    found.unavailable.retain(|s| s.start < now);
                    for s in &mut found.unavailable {
                        s.end = s.end.min(now);
                    }
                    // Неповний список — причина вже в рядку стану, «ще не перелічено» не
                    // додавати.
                    if found.incomplete.is_none() {
                        let known: Vec<timeline::Span> = found
                            .records
                            .iter()
                            .chain(&found.unavailable)
                            .copied()
                            .collect();
                        found.pending = archive::today_pending(&known, a.day, now);
                    }
                }
                tracing::info!(
                    "архів: пошук: відрізків {}, проміжків запису {}, за {} мс{}",
                    found.segments,
                    found.records.len(),
                    found.took.as_millis(),
                    found
                        .incomplete
                        .as_deref()
                        .map(|n| format!("; неповно: {n}"))
                        .unwrap_or_default()
                );
                if !found.unavailable.is_empty() {
                    tracing::info!(
                        "архів: реєстратор не віддав список за {} періоди(ів) (deviceError)",
                        found.unavailable.len()
                    );
                }
                a.records = timeline::merge(
                    found
                        .records
                        .iter()
                        .chain(&found.unavailable)
                        .chain(&found.pending)
                        .copied()
                        .collect(),
                    0,
                );
                a.unavailable = found
                    .unavailable
                    .iter()
                    .chain(&found.pending)
                    .copied()
                    .collect();
                a.search = Search::Done(found);
            }
            Err(e) => {
                tracing::info!("архів: пошук не вдався: {e}");
                a.search = Search::Failed(e);
            }
        }
        if let Some(start) = a.waiting.take() {
            self.archive_start(start);
        }
        self.redraw_window();
    }

    /// Почати відтворення доби за запитом `start` (див. [`ArchiveView::start_time`]).
    fn archive_start(&mut self, start: Start) {
        let Some(a) = self.archive.as_ref() else {
            return;
        };
        // Продовження лише з кінця запису: перемотка чи пауза за час пошуку важливіші.
        if matches!(start, Start::Continue(_)) && !matches!(a.feed.state, State::Ended) {
            return;
        }
        // `None` — записів за добу немає: нічого не відкривати.
        let Some(t) = a.start_time(start) else {
            if let Start::Continue(p) = start {
                tracing::info!("архів: нових записів після {} немає", clock(p));
            }
            return;
        };
        let day = a.day;
        self.archive_play(t);
        // Запасні моменти — для реєстратора, що віддає останні хвилини з запізненням.
        if matches!(start, Start::Recent(_))
            && let Some(a) = self.archive.as_mut()
            && !a.relay
        {
            a.fallback = archive::fallback_times(t, day);
        }
    }

    /// Панель архіву внизу плитки `r`: кнопки доби і масштабу, рядок стану, смуга часу.
    fn archive_panel(
        &self,
        ctx: &egui::Context,
        a: &ArchiveView,
        r: egui::Rect,
        actions: &mut Vec<UiAction>,
    ) {
        let pal = palette::of_ctx(ctx);
        let l = timeline::layout(r.width(), r.height());
        if a.list_open {
            Self::records_list(ctx, a, r, r.top() + l.panel.y, actions);
        }
        let at = |b: timeline::Area| {
            egui::Rect::from_min_size(r.min + egui::vec2(b.x, b.y), egui::vec2(b.w, b.h))
        };
        let panel = at(l.panel);
        // Окремий шар над відео: курсор над панеллю — кліки і колесо йдуть у `egui`.
        egui::Area::new(egui::Id::unique("archive_panel"))
            .order(egui::Order::Foreground)
            .fixed_pos(panel.min)
            .constrain(false)
            .show(ctx, |ui| {
                ui.set_min_size(panel.size());
                ui.set_clip_rect(panel);
                let painter = ui.painter().clone();
                let small = egui::FontId::proportional(11.0);
                let white = pal.text;
                let playhead = pal.playhead;
                painter.rect_filled(panel, 0.0, pal.plate);
                use icons::{Tone, ph};
                let mut button =
                    |area: timeline::Area, icon: &str, tone: Tone, hint: &str, enabled: bool| {
                        icons::put(ui, at(area), enabled, icon, tone, hint).clicked()
                    };
                if button(l.prev, ph::CARET_LEFT, Tone::Nav, tr("Доба назад (PageUp)", "Previous day (PageUp)"), true) {
                    actions.push(UiAction::Day(-1));
                }
                if button(l.next, ph::CARET_RIGHT, Tone::Nav, tr("Доба вперед (PageDown)", "Next day (PageDown)"), !a.today) {
                    actions.push(UiAction::Day(1));
                }
                if button(
                    l.today,
                    ph::CALENDAR_DOT,
                    Tone::Nav,
                    tr("Сьогодні (Home)", "Today (Home)"),
                    !a.today,
                ) {
                    actions.push(UiAction::Today);
                }
                let (zoom_icon, zoom_hint) = match a.zoom {
                    timeline::Zoom::Day => (ph::MAGNIFYING_GLASS_PLUS, tr("Масштаб: година (Z); зараз — доба", "Scale: hour (Z); now — day")),
                    timeline::Zoom::Hour => (ph::MAGNIFYING_GLASS_MINUS, tr("Масштаб: доба (Z); зараз — година", "Scale: day (Z); now — hour")),
                };
                if button(l.zoom, zoom_icon, Tone::Nav, zoom_hint, true) {
                    actions.push(UiAction::Zoom);
                }
                if l.live.w > 0.0 {
                    let many = self
                        .view
                        .shown()
                        .iter()
                        .filter(|&&t| self.tiles[t].spec.channel.is_some())
                        .count()
                        > 1;
                    if button(
                        l.cam_prev,
                        ph::ARROW_CIRCLE_LEFT,
                        Tone::Nav,
                        tr("Попередня камера, той самий час (цифри 1–9 — камера за номером)", "Previous camera, same time (digits 1–9 — camera by number)"),
                        many,
                    ) {
                        actions.push(UiAction::ArchiveCamera(-1));
                    }
                    if button(
                        l.cam_next,
                        ph::ARROW_CIRCLE_RIGHT,
                        Tone::Nav,
                        tr("Наступна камера, той самий час", "Next camera, same time"),
                        many,
                    ) {
                        actions.push(UiAction::ArchiveCamera(1));
                    }
                    if button(l.live, ph::BROADCAST, Tone::Nav, tr("Наживо: вийти з архіву (Esc)", "Live: leave the archive (Esc)"), true) {
                        actions.push(UiAction::ExitArchive);
                    }
                    // Перейти до часу: `ГГ:ХХ[:СС]` і Enter.
                    let id = egui::Id::unique("archive_goto");
                    let mut text: String = ui.ctx().data(|d| d.get_temp(id)).unwrap_or_default();
                    let bad = !text.trim().is_empty() && timeline::parse_clock(&text).is_none();
                    let edit = egui::TextEdit::singleline(&mut text)
                        .hint_text(tr("ГГ:ХХ", "HH:MM"))
                        .char_limit(8)
                        .text_color(if bad { pal.warn } else { pal.text });
                    let resp = ui
                        .put(at(l.goto).shrink2(egui::vec2(0.0, 2.0)), edit)
                        .on_hover_text(tr("Перейти до часу цієї доби: ГГ:ХХ або ГГ:ХХ:СС, Enter", "Go to a time of this day: HH:MM or HH:MM:SS, Enter"));
                    if resp.lost_focus()
                        && ui.input(|i| i.key_pressed(egui::Key::Enter))
                        && let Some(ms) = timeline::parse_clock(&text)
                    {
                        actions.push(UiAction::GotoTime(ms));
                        text.clear();
                    }
                    ui.ctx().data_mut(|d| d.insert_temp(id, text));
                }
                // Другий рядок: відтворення, покроковий перегляд, стоп-кадр.
                let playing = a.feed.state == State::Running && a.seek.is_none();
                // Поки крок виконується, кнопки кроку й паузи вимкнені, час затінений.
                let stepping = a.stepping_now();
                if stepping {
                    ui.ctx().request_repaint_after(Duration::from_millis(100));
                }
                let steps = playing && !a.relay && !stepping;
                ui.scope_builder(egui::UiBuilder::new().max_rect(at(l.controls)), |ui| {
                    ui.horizontal_centered(|ui| {
                        let jump = |ui: &mut egui::Ui, icon, hint, delta, actions: &mut Vec<UiAction>| {
                            if icons::button(ui, icon, Tone::Nav, hint).clicked() {
                                actions.push(UiAction::Jump(delta));
                            }
                        };
                        jump(ui, ph::CARET_DOUBLE_LEFT, tr("Назад на 1 хв (Shift+←)", "Back 1 min (Shift+←)"), -60_000, actions);
                        jump(ui, ph::CLOCK_COUNTER_CLOCKWISE, tr("Назад на 10 с (←)", "Back 10 s (←)"), -10_000, actions);
                        let paused = a.paused || a.pending_pause;
                        let (icon, tone, hint) = if paused {
                            (ph::PLAY, Tone::Go, tr("Відтворити (пробіл)", "Play (Space)"))
                        } else {
                            (ph::PAUSE, Tone::Hold, tr("Пауза (пробіл)", "Pause (Space)"))
                        };
                        if icons::button_enabled(
                            ui,
                            !stepping,
                            icon,
                            tone,
                            hint,
                            tr("Зачекайте: виконується крок", "Please wait: a step is running"),
                        )
                        .clicked()
                        {
                            actions.push(UiAction::ArchivePause);
                        }
                        jump(ui, ph::CLOCK_CLOCKWISE, tr("Вперед на 10 с (→)", "Forward 10 s (→)"), 10_000, actions);
                        jump(ui, ph::CARET_DOUBLE_RIGHT, tr("Вперед на 1 хв (Shift+→)", "Forward 1 min (Shift+→)"), 60_000, actions);
                        ui.add_space(8.0);
                        for (icon, hint, step) in [
                            (ph::REWIND, tr("Назад на 10 с, пауза (Shift+,)", "Back 10 s, pause (Shift+,)"), Step::KeyBack),
                            (ph::CARET_LINE_LEFT, tr("Назад на 1 с, пауза (,)", "Back 1 s, pause (,)"), Step::FrameBack),
                            (ph::CARET_LINE_RIGHT, tr("Кадр вперед (.)", "Next frame (.)"), Step::FrameForward),
                            (ph::SKIP_FORWARD, tr("Наступний ключовий кадр (Shift+.)", "Next keyframe (Shift+.)"), Step::KeyForward),
                        ] {
                            if icons::button_enabled(
                                ui,
                                steps,
                                icon,
                                Tone::Nav,
                                hint,
                                if a.relay {
                                    tr("Через Hik-Connect покрокового перегляду немає", "Frame stepping is not available through Hik-Connect")
                                } else if stepping {
                                    tr("Зачекайте: виконується крок", "Please wait: a step is running")
                                } else {
                                    tr("Доступно, коли йде відтворення чи пауза", "Available while playing or paused")
                                },
                            )
                            .clicked()
                            {
                                actions.push(UiAction::ArchiveStep(step));
                            }
                        }
                        let half = a.speed == Speed::Half;
                        if icons::toggle_enabled(
                            ui,
                            !a.relay,
                            half,
                            ph::GAUGE,
                            Tone::Nav,
                            if half {
                                tr("Швидкість x0,5; натисніть — x1 (])", "Speed x0.5; press for x1 (])")
                            } else {
                                tr("Повільно: x0,5 ([)", "Slow: x0.5 ([)")
                            },
                            tr("Через Hik-Connect — лише x1", "Through Hik-Connect — x1 only"),
                        )
                        .clicked()
                        {
                            actions.push(UiAction::ArchiveSpeed(if half {
                                Speed::Normal
                            } else {
                                Speed::Half
                            }));
                        }
                        ui.add_space(8.0);
                        if icons::toggle(
                            ui,
                            a.list_open,
                            ph::LIST_BULLETS,
                            Tone::Media,
                            tr("Записи за добу (L)", "Recordings for the day (L)"),
                        )
                        .clicked()
                        {
                            actions.push(UiAction::ToggleRecords);
                        }
                        if icons::button(ui, ph::CAMERA, Tone::Media, tr("Знімок: стоп-кадр у JPEG (S)", "Snapshot: a JPEG still (S)"))
                            .clicked()
                        {
                            actions.push(UiAction::Snapshot);
                        }
                        match &self.clip {
                            Some(job) => {
                                use std::sync::atomic::Ordering::Relaxed;
                                let text = if job.remuxing.load(Relaxed) {
                                    tr("Відео: запис MP4…", "Video: writing MP4…").to_string()
                                } else {
                                    trf!(
                                        "Відео: завантаження {:.1} МБ", "Video: downloading {:.1} MB",
                                        job.bytes.load(Relaxed) as f64 / 1_048_576.0
                                    )
                                };
                                ui.label(egui::RichText::new(text).color(pal.muted));
                                if icons::button(
                                    ui,
                                    ph::X,
                                    Tone::Nav,
                                    tr("Скасувати збереження відео", "Cancel saving the video"),
                                )
                                .clicked()
                                {
                                    actions.push(UiAction::CancelClip);
                                }
                            }
                            None => {
                                if icons::button_enabled(
                                    ui,
                                    !a.relay,
                                    ph::FILM_STRIP,
                                    Tone::Media,
                                    tr("Зберегти відео: фрагмент до 3 хв — цілком, довший — 3 хв навколо позиції", "Save video: a recording up to 3 min in full; for a longer one, 3 min around the position"),
                                    tr("Через Hik-Connect збереження відео поки немає", "Saving video through Hik-Connect is not available yet"),
                                )
                                .clicked()
                                {
                                    actions.push(UiAction::SaveClip);
                                }
                            }
                        }
                    });
                });
                painter.text(
                    at(l.date).center(),
                    egui::Align2::CENTER_CENTER,
                    a.day_time().isapi().get(..10).unwrap_or_default(),
                    egui::FontId::proportional(13.0),
                    white,
                );
                // Рядок стану: камера, позиція, швидкість, пауза, пошук.
                // На паузі — з мілісекундами: крок по кадрах видно в часі; поки крок
                // виконується, час затінений.
                let precise = a.paused || a.pending_pause;
                let time = a
                    .position()
                    .map(|p| if precise { clock_ms(p) } else { clock(p) })
                    .unwrap_or_else(|| "—".into());
                let mut parts = Vec::new();
                if a.speed == Speed::Half {
                    parts.push("x0.5".into());
                }
                if a.relay {
                    parts.push(tr("Hik-Connect, лише x1", "Hik-Connect, x1 only").into());
                }
                if a.paused || a.pending_pause {
                    parts.push(tr("пауза", "paused").into());
                }
                parts.push(a.search_text());
                let status = at(l.status);
                let font = egui::FontId::proportional(13.0);
                let format = |color| egui::TextFormat::simple(font.clone(), color);
                let mut job = egui::text::LayoutJob::default();
                job.append(
                    &format!("{} · ", self.tiles[a.tile].spec.label),
                    0.0,
                    format(white),
                );
                job.append(
                    &time,
                    0.0,
                    if stepping {
                        format(pal.dim)
                    } else {
                        format(white)
                    },
                );
                if stepping {
                    job.append(tr(" (крок…)", " (step…)"), 0.0, format(pal.muted));
                }
                job.append(&format!(" · {}", parts.join(" · ")), 0.0, format(white));
                job.wrap = egui::text::TextWrapping::truncate_at_width(status.width().max(1.0));
                let galley = painter.layout_job(job);
                painter.galley(
                    egui::pos2(status.left(), status.center().y - galley.size().y / 2.0),
                    galley,
                    white,
                );
                // Смуга: фон, відрізки запису, позиція; клік по смузі чи підписах — перемотка.
                let bar = at(l.bar);
                let labels = at(l.labels);
                let win = timeline::window(a.day, a.zoom, a.position());
                let x = |t: i64| timeline::x_at(t, bar.left(), bar.width(), win);
                let hit = ui.interact(
                    bar.union(labels),
                    egui::Id::unique("archive_bar"),
                    egui::Sense::click_and_drag(),
                );
                let time_at = |x: f32| timeline::time_at(x, bar.left(), bar.width(), win);
                // Клік — перемотка; перетягування показує час під курсором, перемотка —
                // коли кнопку відпущено.
                if (hit.clicked() || hit.drag_stopped())
                    && let Some(p) = hit.interact_pointer_pos()
                {
                    actions.push(UiAction::Seek(time_at(p.x)));
                }
                let dragging = hit.dragged();
                let pointer = if dragging {
                    hit.interact_pointer_pos()
                } else {
                    hit.hover_pos()
                };
                painter.rect_filled(bar, 2.0, pal.bar);
                let bar_painter = painter.with_clip_rect(bar);
                for s in a
                    .records
                    .iter()
                    .filter(|s| s.end > win.start && s.start < win.end)
                {
                    let (x0, x1) = (x(s.start.max(win.start)), x(s.end.min(win.end)));
                    bar_painter.rect_filled(
                        egui::Rect::from_min_max(
                            egui::pos2(x0, bar.top() + 3.0),
                            egui::pos2(x1.max(x0 + 1.0), bar.bottom() - 3.0),
                        ),
                        0.0,
                        pal.accent,
                    );
                }
                // Без списку (`deviceError`): штрихування — записи там можуть бути.
                for s in a
                    .unavailable
                    .iter()
                    .filter(|s| s.end > win.start && s.start < win.end)
                {
                    let (x0, x1) = (x(s.start.max(win.start)), x(s.end.min(win.end)));
                    let r = egui::Rect::from_min_max(
                        egui::pos2(x0, bar.top() + 3.0),
                        egui::pos2(x1.max(x0 + 1.0), bar.bottom() - 3.0),
                    );
                    bar_painter.rect_filled(r, 0.0, pal.unlisted);
                    let hatch = bar_painter.with_clip_rect(r.intersect(bar));
                    let mut hx = r.left() - r.height();
                    while hx < r.right() {
                        hatch.line_segment(
                            [
                                egui::pos2(hx, r.bottom()),
                                egui::pos2(hx + r.height(), r.top()),
                            ],
                            egui::Stroke::new(1.5, pal.accent),
                        );
                        hx += 6.0;
                    }
                }
                if let Some(p) = a.position().filter(|&p| win.contains(p)) {
                    let px = x(p);
                    bar_painter.rect_filled(
                        egui::Rect::from_min_max(
                            egui::pos2(px - 1.0, bar.top()),
                            egui::pos2(px + 1.0, bar.bottom()),
                        ),
                        0.0,
                        playhead,
                    );
                }
                if let Some(p) = pointer {
                    let px = p.x.clamp(bar.left(), bar.right());
                    if dragging {
                        bar_painter.rect_filled(
                            egui::Rect::from_min_max(
                                egui::pos2(px - 1.0, bar.top()),
                                egui::pos2(px + 1.0, bar.bottom()),
                            ),
                            0.0,
                            pal.warn,
                        );
                    }
                    let galley = painter.layout_no_wrap(
                        clock(time_at(px)),
                        egui::FontId::proportional(12.0),
                        pal.text,
                    );
                    let pad = egui::vec2(5.0, 2.0);
                    let w = galley.size().x + 2.0 * pad.x;
                    let left = (px - w / 2.0).min(panel.right() - w).max(panel.left());
                    let tip = egui::Rect::from_min_size(
                        egui::pos2(left, bar.top() - galley.size().y - 2.0 * pad.y - 2.0),
                        galley.size() + 2.0 * pad,
                    );
                    let tip_painter = ui.ctx().layer_painter(egui::LayerId::new(
                        egui::Order::Tooltip,
                        egui::Id::unique("archive_bar_time"),
                    ));
                    tip_painter.rect_filled(tip, 3.0, pal.under);
                    tip_painter.galley(tip.min + pad, galley, pal.text);
                }
                // Позначки і підписи під смугою.
                for (t, label) in timeline::ticks(win, a.day) {
                    let tx = x(t);
                    painter.line_segment(
                        [
                            egui::pos2(tx, bar.bottom()),
                            egui::pos2(tx, bar.bottom() + 3.0),
                        ],
                        egui::Stroke::new(1.0, pal.muted),
                    );
                    let align = if tx <= bar.left() + 1.0 {
                        egui::Align2::LEFT_TOP
                    } else if tx >= bar.right() - 1.0 {
                        egui::Align2::RIGHT_TOP
                    } else {
                        egui::Align2::CENTER_TOP
                    };
                    painter.text(
                        egui::pos2(tx, labels.top() + 2.0),
                        align,
                        label,
                        small.clone(),
                        pal.muted,
                    );
                }
                let hint = at(l.hint);
                let mut job = egui::text::LayoutJob::simple_singleline(
                    tr("Пробіл — пауза · , — назад 1 с (Shift — 10 с) · . — кадр (Shift — ключовий) · ←/→ — 10 с (Shift — 1 хв) · [ ] — швидкість · 1–9, C — камера · S — знімок · PageUp/PageDown — доба · Z — масштаб · L — записи · Esc — живе відео", "Space — pause · , — back 1 s (Shift — 10 s) · . — frame (Shift — keyframe) · ←/→ — 10 s (Shift — 1 min) · [ ] — speed · 1–9, C — camera · S — snapshot · PageUp/PageDown — day · Z — scale · L — recordings · Esc — live video").into(),
                    small,
                    pal.muted,
                );
                job.wrap = egui::text::TextWrapping::truncate_at_width(hint.width().max(1.0));
                let galley = painter.layout_job(job);
                painter.galley(egui::pos2(hint.left(), hint.top() + 2.0), galley, white);
            });
    }
}

/// Час доби `HH:MM:SS` для мс від 1970-01-01.
fn clock(ms: i64) -> String {
    let t = RecTime::from_seconds(ms.div_euclid(1000)).isapi();
    t.get(11..19).unwrap_or(&t).to_string()
}

/// Час доби `HH:MM:SS.mmm` для мс від 1970-01-01.
fn clock_ms(ms: i64) -> String {
    format!("{}.{:03}", clock(ms), ms.rem_euclid(1000))
}

/// Технічна інформація про показуваний потік плитки (клавіша I).
fn info_text(t: &Tile) -> String {
    let feed = t.shown_feed();
    let stream = match t.shown_kind() {
        Kind::Main => tr("основний потік", "main stream"),
        Kind::Sub if t.main.is_some() => tr("субпотік", "sub stream"),
        Kind::Sub => tr("потік", "stream"),
    };
    let format = feed.info.as_ref().map_or_else(
        || tr("формат невідомий", "format unknown").to_string(),
        |i| format!("{}x{} {}", i.width, i.height, i.codec),
    );
    trf!(
        "{stream}: {format}\n{:.1} к/с · {:.0} кбіт/с\nдекодування {}\nвідкинуто кадрів {}",
        "{stream}: {format}\n{:.1} fps · {:.0} kbit/s\ndecoding {}\ndropped frames {}",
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

/// Плитки для джерел `args`: пароль додається в URL лише тут, у пам'яті.
fn build_tiles(
    args: &Args,
    password: &Option<String>,
    proxy: &EventLoopProxy<UserEvent>,
) -> Vec<Tile> {
    args.sources
        .iter()
        .enumerate()
        .map(|(i, spec)| {
            let url = |source: &str| match password {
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
        .collect()
}

/// Екран пристроїв і перемикання між ним і переглядом пристрою (Фаза 8.3).
impl App {
    /// Накладка з екраном пристроїв замість плиток.
    fn devices_overlay(
        &mut self,
        input: egui::RawInput,
    ) -> (Overlay, egui::FullOutput, Vec<devices_ui::Action>) {
        let mut screen = self.devices.take().expect("перевірено викликачем");
        screen.menu = self.menu_choice();
        self.egui.set_theme(self.egui_theme());
        let mut actions = Vec::new();
        let mut closed = false;
        let mut update_action = None;
        let mut output = self.egui.run_ui(input, |ui| {
            actions = screen.draw(ui);
            if self.about_open
                && let Some(icon) = &self.about_icon
            {
                closed = !menu::about_window(ui.ctx(), icon);
            }
            if let Some(offer) = &self.update {
                update_action = update::window(ui.ctx(), offer);
            }
            if let Some((text, _)) = &self.notice {
                draw_notice(ui.ctx(), text);
            }
        });
        self.devices = Some(screen);
        if closed {
            self.about_open = false;
        }
        if let Some(a) = update_action {
            self.update_action(a);
        }
        let overlay = Overlay {
            primitives: self
                .egui
                .tessellate(std::mem::take(&mut output.shapes), output.pixels_per_point),
            textures: std::mem::take(&mut output.textures_delta),
            pixels_per_point: output.pixels_per_point,
        };
        (overlay, output, actions)
    }

    /// Дія зі сховищем паролів. Усі такі дії виконуються по черзі в одному потоці:
    /// пароль, збережений раніше, видно наступному читанню, а видалення не обжене запис.
    fn secret_job(
        &self,
        job: impl FnOnce(&secrets::Passwords, &EventLoopProxy<UserEvent>) + Send + 'static,
    ) {
        let passwords = Arc::clone(&self.passwords);
        let proxy = self.proxy.clone();
        let _ = self
            .secret_jobs
            .send(Box::new(move || job(&passwords, &proxy)));
    }

    fn device_action(&mut self, action: devices_ui::Action) {
        let Some(screen) = self.devices.as_mut() else {
            return;
        };
        match action {
            devices_ui::Action::Open(id) => self.open_device(id, None, Remember::Stored),
            devices_ui::Action::Menu(a) => self.menu_action(a),
            devices_ui::Action::Password {
                id,
                password,
                remember,
            } => {
                let remember = if remember {
                    Remember::Save
                } else {
                    Remember::Session
                };
                self.open_device(id, Some(password), remember);
            }
            devices_ui::Action::Save {
                device,
                is_new,
                password,
                verify,
            } => match screen.store(device, is_new) {
                Ok(d) => {
                    screen.saved();
                    screen.set_status(trf!("Збережено «{}»", "Saved “{}”", d.name), false);
                    if password.is_some() || verify != devices_ui::VerifyChange::Keep {
                        self.secret_job(move |passwords, proxy| {
                            if let Some(p) = password {
                                let saved = passwords.save(&d.id, &p);
                                let _ =
                                    proxy.send_event(UserEvent::Devices(DevEvent::SecretSaved {
                                        what: tr("Пароль", "Password"),
                                        saved,
                                        name: d.name.clone(),
                                    }));
                            }
                            let key = secrets::verify_code_key(&d.id);
                            match verify {
                                devices_ui::VerifyChange::Keep => {}
                                devices_ui::VerifyChange::Set(code) => {
                                    let saved = passwords.save(&key, &code);
                                    let _ = proxy.send_event(UserEvent::Devices(
                                        DevEvent::SecretSaved {
                                            saved,
                                            what: tr("Код перевірки", "Verification code"),
                                            name: d.name,
                                        },
                                    ));
                                }
                                devices_ui::VerifyChange::Remove => {
                                    let result = passwords.remove(&key).map_err(|e| e.to_string());
                                    let _ = proxy.send_event(UserEvent::Devices(
                                        DevEvent::SecretRemoved {
                                            result,
                                            name: trf!(
                                                "{}: код перевірки",
                                                "{}: verification code",
                                                d.name
                                            ),
                                        },
                                    ));
                                }
                            }
                        });
                    }
                }
                Err(m) => screen.save_failed(m),
            },
            devices_ui::Action::Delete(id) => match screen.remove(&id) {
                Ok(d) => {
                    let list = &screen.list;
                    self.ui_state.retain_devices(|id| list.get(id).is_some());
                    screen.set_status(trf!("Видалено «{}»", "Removed “{}”", d.name), false);
                    self.secret_job(move |passwords, proxy| {
                        let result =
                            secrets::remove_device(passwords, &d.id).map_err(|e| e.to_string());
                        let _ = proxy.send_event(UserEvent::Devices(DevEvent::SecretRemoved {
                            result,
                            name: d.name,
                        }));
                    });
                }
                Err(m) => screen.set_status(trf!("Не видалено: {m}", "Not removed: {m}"), true),
            },
            devices_ui::Action::HikConnect(a) => self.hikconnect_action(a),
            devices_ui::Action::Check {
                device,
                password,
                stored,
                by_address,
                relay,
                token,
            } => {
                if let Some(relay) = relay {
                    let account = screen.list.hikconnect.clone();
                    self.relay_check(token, relay, account);
                }
                if !by_address {
                    self.redraw_window();
                    return;
                }
                // Поруч із перевіркою через Hik-Connect адреса перевіряється коротше: для
                // реєстратора за NAT вона все одно не відповість.
                let timeout = if device.source == hikview_core::devices::Source::Hikconnect {
                    self.args.timeout.min(Duration::from_secs(3))
                } else {
                    self.args.timeout
                };
                self.secret_job(move |passwords, proxy| {
                    let password = password.or_else(|| {
                        stored.as_deref().and_then(|id| match passwords.lookup(id) {
                            secrets::Lookup::Found(p) => Some(p),
                            _ => None,
                        })
                    });
                    let proxy = proxy.clone();
                    // Мережа — окремим потоком, щоб не затримувати чергу сховища.
                    std::thread::spawn(move || {
                        let result = hikview_core::panic::catch(|| match password {
                            Some(p) => check_with_fallback(&device, &p, timeout),
                            None => Err(tr("введіть пароль", "enter the password").into()),
                        })
                        .unwrap_or_else(|p| {
                            Err(trf!("внутрішня помилка: {p}", "internal error: {p}"))
                        });
                        let _ = proxy.send_event(UserEvent::Devices(DevEvent::Checked {
                            token,
                            id: stored,
                            result,
                        }));
                    });
                });
            }
        }
        self.redraw_window();
    }

    /// Акаунт Hik-Connect у списку пристроїв.
    fn hc_account(&self) -> Option<String> {
        self.devices
            .as_ref()
            .or(self.devices_hidden.as_ref())
            .and_then(|s| s.list.hikconnect.as_ref())
            .map(|a| a.account.clone())
    }

    /// Зберегти сесію акаунта Hik-Connect, лише якщо акаунт за цей час не забули і не
    /// змінили: інакше вона перезапише сесію іншого акаунта чи поверне забутий.
    fn save_hc_session(&mut self, account: String, secret: String) {
        if self.hc_account().as_deref() == Some(account.as_str()) {
            self.secret_job(move |passwords, _| {
                let _ = passwords.save(secrets::HIKCONNECT_SESSION, &secret);
            });
        }
    }

    /// Відкрити пристрій з Hik-Connect через ретранслятор (Фаза 11.9.4). `address` — чому
    /// не вдалося за адресою, якщо пробували (для повідомлення про невдачу).
    fn open_relay(&mut self, id: String, address: Option<String>) {
        let Some(screen) = self.devices.as_mut() else {
            return;
        };
        let Some(device) = screen.list.get(&id).cloned() else {
            return;
        };
        let account = screen.list.hikconnect.clone();
        let (Some(account), Some(serial)) = (account, device.serial.clone()) else {
            screen.opening = None;
            let why = if screen.list.hikconnect.is_none() {
                tr(
                    "акаунт Hik-Connect не додано: увійдіть у вікні «Додати з Hik-Connect»",
                    "no Hik-Connect account added: sign in using the “Add devices from Hik-Connect” window",
                )
            } else {
                tr(
                    "немає серійного номера: додайте пристрій заново через «Додати з Hik-Connect»",
                    "no serial number: add the device again through “Add devices from Hik-Connect”",
                )
            };
            let text = match address {
                Some(a) => trf!(
                    "«{}» не відповідає за адресою: {a}; {why}",
                    "“{}” does not answer at its address: {a}; {why}",
                    device.name
                ),
                None => format!("«{}»: {why}", device.name),
            };
            screen.set_status(text, true);
            return;
        };
        screen.status = None;
        screen.opening = Some(id.clone());
        tracing::info!("{}: відкриття через Hik-Connect", device.name);
        let timeout = self.args.timeout;
        self.secret_job(move |passwords, proxy| {
            let mut store_error = None;
            let mut get = |k: &str| match passwords.lookup(k) {
                secrets::Lookup::Found(v) => Some(v),
                secrets::Lookup::Missing => None,
                secrets::Lookup::Unavailable(e) => {
                    store_error = Some(e.to_string());
                    None
                }
            };
            let session = get(secrets::HIKCONNECT_SESSION)
                .and_then(|s| hikview_hikconnect::Session::from_secret(&s, &account.account));
            let password = get(secrets::HIKCONNECT_PASSWORD);
            let code = get(&secrets::verify_code_key(&id));
            let name = account.account.clone();
            let req = hc_check::Request {
                account: account.account,
                feature_code: account.feature_code,
                api: account.api,
                serial: serial.clone(),
                code: None,
                session,
                password,
                store_error,
            };
            let proxy = proxy.clone();
            std::thread::spawn(move || {
                let secret = |s: hikview_hikconnect::Session| (name.clone(), s.to_secret(&name));
                let failed_id = id.clone();
                let event = hikview_core::panic::catch(|| match hc_check::connect(req, timeout) {
                    Ok(c) => DevEvent::OpenedRelay {
                        id,
                        session: c.session.map(secret),
                        channels: c.channels,
                        view: Box::new(relay_source::RelayView {
                            relay: Arc::new(c.relay),
                            serial,
                            code,
                            account: name.clone(),
                            key_error: None,
                        }),
                    },
                    Err(f) => DevEvent::RelayFailed {
                        id,
                        message: f.message,
                        address,
                        session: f.session.map(|s| secret(*s)),
                    },
                })
                .unwrap_or_else(|p| DevEvent::RelayFailed {
                    id: failed_id,
                    message: trf!("внутрішня помилка: {p}", "internal error: {p}"),
                    address: None,
                    session: None,
                });
                let _ = proxy.send_event(UserEvent::Devices(event));
            });
        });
    }

    /// Перевірка пристрою через ретранслятор Hik-Connect: сесія, пароль акаунта і код
    /// перевірки зі сховища — у черзі сховища, мережа — окремим потоком.
    fn relay_check(
        &mut self,
        token: u64,
        relay: devices_ui::RelayCheck,
        account: Option<hikview_core::devices::HikConnectAccount>,
    ) {
        let Some(account) = account else {
            let _ = self
                .proxy
                .send_event(UserEvent::Devices(DevEvent::RelayChecked {
                    token,
                    result: Err(tr(
                        "акаунт Hik-Connect не додано: увійдіть у вікні «Додати з \
                                 Hik-Connect»",
                        "no Hik-Connect account added: sign in using the “Add devices from \
                                 Hik-Connect” window",
                    )
                    .into()),
                    session: None,
                }));
            return;
        };
        let timeout = self.args.timeout;
        self.secret_job(move |passwords, proxy| {
            let mut store_error = None;
            let mut get = |k: &str| match passwords.lookup(k) {
                secrets::Lookup::Found(v) => Some(v),
                secrets::Lookup::Missing => None,
                secrets::Lookup::Unavailable(e) => {
                    store_error = Some(e.to_string());
                    None
                }
            };
            let session = get(secrets::HIKCONNECT_SESSION)
                .and_then(|s| hikview_hikconnect::Session::from_secret(&s, &account.account));
            let password = get(secrets::HIKCONNECT_PASSWORD);
            let code = relay.code.clone().or_else(|| {
                relay
                    .stored_code
                    .as_deref()
                    .and_then(|id| get(&secrets::verify_code_key(id)))
            });
            let name = account.account.clone();
            let req = hc_check::Request {
                account: account.account,
                feature_code: account.feature_code,
                api: account.api,
                serial: relay.serial,
                code,
                session,
                password,
                store_error,
            };
            let proxy = proxy.clone();
            std::thread::spawn(move || {
                let opts = hikview_hikconnect::relay::CheckOptions {
                    timeout,
                    ..Default::default()
                };
                let (result, session) =
                    match hikview_core::panic::catch(|| hc_check::run(req, opts)) {
                        Ok(out) => (
                            out.result,
                            out.session.map(|s| (name.clone(), s.to_secret(&name))),
                        ),
                        Err(p) => (
                            Err(trf!("внутрішня помилка: {p}", "internal error: {p}")),
                            None,
                        ),
                    };
                let _ = proxy.send_event(UserEvent::Devices(DevEvent::RelayChecked {
                    token,
                    result,
                    session,
                }));
            });
        });
    }

    fn hikconnect_action(&mut self, action: hikconnect_ui::HcAction) {
        use hikconnect_ui::{HcAction, HcFailure};
        let Some(screen) = self.devices.as_mut() else {
            return;
        };
        match action {
            HcAction::Sync {
                token,
                account,
                feature_code,
                api,
                password,
                code,
                remember,
            } => {
                // Збережені сесію і пароль беремо лише для того самого акаунта.
                let same = screen
                    .list
                    .hikconnect
                    .as_ref()
                    .is_some_and(|a| a.account.eq_ignore_ascii_case(&account));
                if password.is_none() && !same {
                    if let Some(w) = screen.hikconnect.as_mut().filter(|w| w.waits_for(token)) {
                        w.failed(HcFailure::NeedPassword(
                            tr("Введіть пароль акаунта.", "Enter the account password.").into(),
                        ));
                    }
                    return;
                }
                let api = if same { api } else { None };
                self.secret_job(move |passwords, proxy| {
                    let mut store_error = None;
                    let (stored_session, stored_password) = if same && password.is_none() {
                        let mut get = |k| match passwords.lookup(k) {
                            secrets::Lookup::Found(v) => Some(v),
                            secrets::Lookup::Missing => None,
                            secrets::Lookup::Unavailable(e) => {
                                store_error = Some(e.to_string());
                                None
                            }
                        };
                        let session = get(secrets::HIKCONNECT_SESSION)
                            .and_then(|s| hikview_hikconnect::Session::from_secret(&s, &account));
                        (session, get(secrets::HIKCONNECT_PASSWORD))
                    } else {
                        (None, None)
                    };
                    let req = HcRequest {
                        token,
                        account,
                        feature_code,
                        api,
                        password,
                        code,
                        remember,
                        stored_session,
                        stored_password,
                        store_error,
                    };
                    let proxy = proxy.clone();
                    std::thread::spawn(move || {
                        let event = hikview_core::panic::catch(|| hikconnect_sync(req))
                            .unwrap_or_else(|p| {
                                HcEvent::Failed(
                                    token,
                                    hikconnect_ui::HcFailure::Other(trf!(
                                        "внутрішня помилка: {p}",
                                        "internal error: {p}"
                                    )),
                                )
                            });
                        let _ = proxy
                            .send_event(UserEvent::Devices(DevEvent::HikConnect(Box::new(event))));
                    });
                });
            }
            HcAction::Add(chosen) => {
                let serials: Vec<String> = chosen.iter().map(|(s, _)| s.clone()).collect();
                let Some(cloud) = screen
                    .hikconnect
                    .as_ref()
                    .and_then(|w| w.cloud().map(<[_]>::to_vec))
                else {
                    return;
                };
                let refs: Vec<&str> = serials.iter().map(String::as_str).collect();
                let result =
                    screen.update_list(|l| hikview_hikconnect::sync::apply(l, &cloud, &refs));
                let note = match &result {
                    Ok(r) => (
                        hikconnect_ui::report_text(r, &screen.list).unwrap_or_else(|| {
                            tr("Нічого не додано.", "Nothing was added.").into()
                        }),
                        false,
                    ),
                    Err(m) => (trf!("Не додано: {m}", "Not added: {m}"), true),
                };
                // Коди перевірки — у сховище за ідентифікатором доданого пристрою.
                let codes: Vec<(String, String, String)> = chosen
                    .into_iter()
                    .filter_map(|(serial, code)| {
                        let d = hikview_hikconnect::sync::find(&screen.list, &serial)?;
                        Some((d.id.clone(), d.name.clone(), code?))
                    })
                    .collect();
                if let Some(w) = &mut screen.hikconnect {
                    w.set_note(note.0, note.1);
                }
                if result.is_ok() && !codes.is_empty() {
                    self.secret_job(move |passwords, proxy| {
                        for (id, name, code) in codes {
                            let saved = passwords.save(&secrets::verify_code_key(&id), &code);
                            let _ = proxy.send_event(UserEvent::Devices(DevEvent::SecretSaved {
                                what: tr("Код перевірки", "Verification code"),
                                name,
                                saved,
                            }));
                        }
                    });
                }
            }
            HcAction::Forget => {
                let result = screen.update_list(|l| l.hikconnect = None);
                self.secret_job(|passwords, _| {
                    let _ = passwords.remove(secrets::HIKCONNECT_SESSION);
                    let _ = passwords.remove(secrets::HIKCONNECT_PASSWORD);
                });
                let Some(screen) = self.devices.as_mut() else {
                    return;
                };
                let code = screen.hc_feature_code.clone();
                if let Some(w) = &mut screen.hikconnect {
                    w.forgotten(&code);
                    if let Err(m) = result {
                        w.set_note(
                            trf!(
                                "Акаунт не прибрано з файлу: {m}",
                                "The account was not removed from the file: {m}"
                            ),
                            true,
                        );
                    }
                }
            }
        }
    }

    /// Вхід у Hik-Connect завершено: записати акаунт, оновити адреси доданих пристроїв,
    /// показати список, зберегти сесію і пароль. Результат застосовується лише тоді, коли
    /// вікно, що його запросило, ще відкрите і чекає саме на нього: після закриття вікна,
    /// «Забути акаунт» чи нового запиту він відкидається разом із сесією і паролем.
    fn hikconnect_event(&mut self, event: HcEvent) {
        let Some(screen) = self.devices.as_mut().or(self.devices_hidden.as_mut()) else {
            return;
        };
        let token = match &event {
            HcEvent::Synced { token, .. } | HcEvent::Failed(token, _) => *token,
        };
        if !screen
            .hikconnect
            .as_ref()
            .is_some_and(|w| w.waits_for(token))
        {
            return;
        }
        match event {
            HcEvent::Failed(_, f) => {
                if let Some(w) = &mut screen.hikconnect {
                    w.failed(f);
                }
            }
            HcEvent::Synced {
                token: _,
                account,
                feature_code,
                session,
                devices,
                typed_password,
            } => {
                let api = session.base_url.clone();
                let record = hikview_core::devices::HikConnectAccount {
                    account: account.clone(),
                    api: Some(api.clone()),
                    feature_code,
                };
                let result = screen.update_list(|l| {
                    l.hikconnect = Some(record);
                    hikview_hikconnect::sync::apply(l, &devices, &[])
                });
                let (note, error) = match &result {
                    Ok(r) => (hikconnect_ui::report_text(r, &screen.list), None),
                    Err(m) => (
                        None,
                        Some(trf!(
                            "Акаунт не записано у файл: {m}",
                            "The account was not written to the file: {m}"
                        )),
                    ),
                };
                let written = error.is_none();
                if let Some(w) = &mut screen.hikconnect {
                    w.done(api, devices, note);
                    if let Some(e) = error {
                        w.set_note(e, true);
                    }
                }
                // Акаунт не записано у файл: сесію і пароль не зберігаємо, інакше вони
                // лишились би поруч із логіном іншого акаунта.
                if !written {
                    return;
                }
                let secret = session.to_secret(&account);
                self.secret_job(move |passwords, proxy| {
                    let _ = passwords.save(secrets::HIKCONNECT_SESSION, &secret);
                    match typed_password {
                        Some((p, true)) => {
                            let saved = passwords.save(secrets::HIKCONNECT_PASSWORD, &p);
                            let _ = proxy.send_event(UserEvent::Devices(DevEvent::SecretSaved {
                                what: tr("Пароль", "Password"),
                                saved,
                                name: tr("акаунт Hik-Connect", "Hik-Connect account").into(),
                            }));
                        }
                        Some((p, false)) => {
                            let _ = passwords.remove(secrets::HIKCONNECT_PASSWORD);
                            passwords.remember_for_session(secrets::HIKCONNECT_PASSWORD, &p);
                        }
                        None => {}
                    }
                });
            }
        }
    }

    /// Відкрити пристрій: пароль (переданий або зі сховища), опитування ISAPI у фоні.
    fn open_device(&mut self, id: String, password: Option<String>, remember: Remember) {
        let Some(screen) = self.devices.as_mut() else {
            return;
        };
        let Some(device) = screen.list.get(&id).cloned() else {
            return;
        };
        // Пристрій з Hik-Connect: «завжди через Hik-Connect» або адреси немає — одразу
        // ретранслятор (Фаза 11.9.4); інакше спершу адреса, ретранслятор — якщо не відповідає.
        if device.relay_first() {
            return self.open_relay(id, None);
        }
        // Без адреси в мережі — запасна (зовнішня).
        let device = match device.remote() {
            Some(d) if device.host.is_empty() => d,
            _ => device,
        };
        let args = match args::for_device(&device) {
            Ok(a) => a,
            Err(e) => {
                screen.set_status(format!("«{}»: {e}", device.name), true);
                return;
            }
        };
        // Запасна (зовнішня) адреса: якщо основна не відповідає.
        let fallback = device.remote().and_then(|d| args::for_device(&d).ok());
        screen.status = None;
        screen.opening = Some(id.clone());
        self.secret_job(move |passwords, proxy| {
            let send = |e| {
                let _ = proxy.send_event(UserEvent::Devices(e));
            };
            let password = match password {
                Some(p) => p,
                None => match passwords.lookup(&id) {
                    secrets::Lookup::Found(p) => p,
                    secrets::Lookup::Missing => {
                        return send(DevEvent::NeedPassword {
                            id,
                            reason: tr("Пароль ще не збережено.", "The password is not saved yet.")
                                .into(),
                        });
                    }
                    secrets::Lookup::Unavailable(e) => {
                        return send(DevEvent::NeedPassword {
                            id,
                            reason: trf!(
                                "{e}. Пароль діятиме до закриття застосунку.",
                                "{e}. The password will work until the program closes."
                            ),
                        });
                    }
                },
            };
            let proxy = proxy.clone();
            std::thread::spawn(move || {
                let failed_id = id.clone();
                let event = hikview_core::panic::catch(|| {
                    match query_device(id, args, password.clone(), remember) {
                        DevEvent::Unreachable { id, message } if fallback.is_some() => {
                            let args = fallback.expect("перевірено вище");
                            tracing::info!(
                                "основна адреса не відповідає ({message}); запасна адреса"
                            );
                            match query_device(id, args, password, remember) {
                                DevEvent::Unreachable { id, message: m2 } => {
                                    DevEvent::Unreachable {
                                        id,
                                        message: trf!(
                                            "{message}; запасна адреса: {m2}",
                                            "{message}; fallback address: {m2}"
                                        ),
                                    }
                                }
                                other => other,
                            }
                        }
                        other => other,
                    }
                })
                .unwrap_or_else(|p| DevEvent::Unreachable {
                    id: failed_id,
                    message: trf!("внутрішня помилка: {p}", "internal error: {p}"),
                });
                let _ = proxy.send_event(UserEvent::Devices(event));
            });
        });
    }
}

/// Опитати пристрій перед відкриттям перегляду (у фоновому потоці).
fn query_device(id: String, mut args: Args, password: String, remember: Remember) -> DevEvent {
    match recorder::query(&mut args, Some(&password)) {
        Err(hikview_isapi::IsapiError::Unauthorized) => DevEvent::NeedPassword {
            id,
            reason: tr("Невірний логін або пароль.", "Wrong login or password.").into(),
        },
        // Хост недоступний: сітка з каналом 1 нічого б не показала.
        Err(
            e @ (hikview_isapi::IsapiError::Timeout(_) | hikview_isapi::IsapiError::Network(_)),
        ) => DevEvent::Unreachable {
            id,
            message: e.to_string(),
        },
        result => DevEvent::Opened {
            id,
            args: Box::new(args),
            password,
            remember,
            info: result.map_err(|e| e.to_string()),
        },
    }
}

impl App {
    fn device_event(&mut self, event: DevEvent) {
        match event {
            DevEvent::Opened {
                id,
                args,
                password,
                remember,
                info,
            } => {
                // Користувач тим часом відкрив інший пристрій або закрив екран.
                let Some(screen) = self
                    .devices
                    .as_mut()
                    .filter(|s| s.opening.as_deref() == Some(id.as_str()))
                else {
                    return;
                };
                screen.opening = None;
                let name = screen
                    .list
                    .get(&id)
                    .map(|d| d.name.clone())
                    .unwrap_or_default();
                match &info {
                    Ok(text) if !text.is_empty() => screen.set_info(&id, text.clone()),
                    Ok(_) => {}
                    Err(e) => tracing::info!("{name}: ISAPI: {e}; відкрито з каналом 1"),
                }
                match remember {
                    Remember::Stored => {}
                    Remember::Session => self.passwords.remember_for_session(&id, &password),
                    Remember::Save => {
                        let (pid, pw, n) = (id.clone(), password.clone(), name.clone());
                        self.secret_job(move |passwords, proxy| {
                            let saved = passwords.save(&pid, &pw);
                            let _ = proxy.send_event(UserEvent::Devices(DevEvent::SecretSaved {
                                what: tr("Пароль", "Password"),
                                saved,
                                name: n,
                            }));
                        });
                    }
                }
                tracing::info!("{name}: відкрито");
                self.devices_hidden = self.devices.take();
                let saved = self.ui_state.view_of(&id);
                self.start_view(*args, Some(password), saved, None);
                self.ui_state.last_device = Some(id.clone());
                self.current_device = Some(id);
                self.current_name = Some(name.clone());
                self.save_ui_state();
            }
            DevEvent::NeedPassword { id, reason } => {
                let Some(screen) = self
                    .devices
                    .as_mut()
                    .filter(|s| s.opening.as_deref() == Some(id.as_str()))
                else {
                    return;
                };
                // Пристрій з Hik-Connect: пароля немає чи він не підійшов за адресою —
                // ретранслятор, якому пароль пристрою не потрібен. Пароль для перегляду за
                // адресою вводиться у формі «Змінити».
                if screen
                    .list
                    .get(&id)
                    .is_some_and(|d| d.source == hikview_core::devices::Source::Hikconnect)
                {
                    tracing::warn!("за адресою не відкрито ({reason}); через Hik-Connect");
                    return self.open_relay(id, Some(reason));
                }
                screen.ask_password(&id, reason);
            }
            DevEvent::Unreachable { id, message } => {
                let Some(screen) = self
                    .devices
                    .as_mut()
                    .filter(|s| s.opening.as_deref() == Some(id.as_str()))
                else {
                    return;
                };
                let device = screen.list.get(&id);
                // Пристрій з Hik-Connect, що не відповідає за адресою (за NAT), —
                // через ретранслятор.
                if device.is_some_and(|d| d.source == hikview_core::devices::Source::Hikconnect) {
                    tracing::info!("за адресою не відповідає ({message}); через Hik-Connect");
                    return self.open_relay(id, Some(message));
                }
                screen.opening = None;
                let name = device.map(|d| d.name.clone()).unwrap_or(id);
                screen.set_status(
                    trf!(
                        "«{name}» не відповідає: {message}",
                        "“{name}” does not answer: {message}"
                    ),
                    true,
                );
            }
            DevEvent::OpenedRelay {
                id,
                view,
                channels,
                session,
            } => {
                if let Some((name, secret)) = session {
                    self.save_hc_session(name, secret);
                }
                let Some(screen) = self
                    .devices
                    .as_mut()
                    .filter(|s| s.opening.as_deref() == Some(id.as_str()))
                else {
                    return;
                };
                screen.opening = None;
                let name = screen
                    .list
                    .get(&id)
                    .map(|d| d.name.clone())
                    .unwrap_or_default();
                if channels.is_empty() {
                    screen.set_status(
                        trf!(
                            "«{name}»: у Hik-Connect немає каналів цього пристрою",
                            "“{name}”: Hik-Connect has no channels for this device"
                        ),
                        true,
                    );
                    return;
                }
                let mut args = args::empty();
                if channels.len() > args::MAX_SOURCES {
                    tracing::info!(
                        "{name}: каналів {}, у сітці показано перші {}",
                        channels.len(),
                        args::MAX_SOURCES
                    );
                }
                args.sources = channels
                    .iter()
                    .take(args::MAX_SOURCES)
                    .map(|c| args::Spec {
                        source: format!("hikconnect:{}/sub", c.channel),
                        label: relay_source::label(c),
                        main: Some(format!("hikconnect:{}/main", c.channel)),
                        channel: Some(c.channel),
                    })
                    .collect();
                args.timeout = self.args.timeout;
                tracing::info!(
                    "{name}: відкрито через Hik-Connect, каналів {}",
                    channels.len()
                );
                self.devices_hidden = self.devices.take();
                let saved = self.ui_state.view_of(&id);
                self.start_view(args, None, saved, Some(*view));
                self.ui_state.last_device = Some(id.clone());
                self.current_device = Some(id);
                self.current_name = Some(name.clone());
                self.save_ui_state();
            }
            DevEvent::RelayFailed {
                id,
                message,
                address,
                session,
            } => {
                if let Some((name, secret)) = session {
                    self.save_hc_session(name, secret);
                }
                if let Some(screen) = self
                    .devices
                    .as_mut()
                    .filter(|s| s.opening.as_deref() == Some(id.as_str()))
                {
                    screen.opening = None;
                    let name = screen.list.get(&id).map(|d| d.name.clone()).unwrap_or(id);
                    let text = match address {
                        Some(a) => trf!(
                            "«{name}» не відкрито: за адресою — {a}; через Hik-Connect — {message}",
                            "“{name}” not opened: by address — {a}; through Hik-Connect — {message}"
                        ),
                        None => trf!(
                            "«{name}» не відкрито через Hik-Connect: {message}",
                            "“{name}” not opened through Hik-Connect: {message}"
                        ),
                    };
                    screen.set_status(text, true);
                }
            }
            DevEvent::HikConnect(e) => self.hikconnect_event(*e),
            DevEvent::Checked { token, id, result } => {
                if let Some(screen) = self.devices.as_mut().or(self.devices_hidden.as_mut()) {
                    screen.check_done(token, id.as_deref(), result);
                }
            }
            DevEvent::RelayChecked {
                token,
                result,
                session,
            } => {
                if let Some(screen) = self.devices.as_mut().or(self.devices_hidden.as_mut()) {
                    screen.relay_check_done(token, result);
                }
                if let Some((name, secret)) = session {
                    self.save_hc_session(name, secret);
                }
            }
            DevEvent::SecretSaved { what, name, saved } => {
                let text = match saved {
                    secrets::Saved::Stored => None,
                    secrets::Saved::SessionOnly(e) => Some(trf!(
                        "{what} «{name}» не збережено ({e}); він діятиме до закриття застосунку",
                        "{what} for “{name}” not saved ({e}); it will work until the program closes"
                    )),
                };
                if let Some(text) = text {
                    tracing::info!("{text}");
                    if let Some(s) = self.devices.as_mut().or(self.devices_hidden.as_mut()) {
                        s.set_status(text, true);
                    }
                }
            }
            DevEvent::SecretRemoved { name, result } => {
                if let Err(e) = result
                    && let Some(s) = self.devices.as_mut().or(self.devices_hidden.as_mut())
                {
                    s.set_status(
                        trf!(
                            "«{name}»: секрет лишився в сховищі: {e}",
                            "“{name}”: the secret stayed in the store: {e}"
                        ),
                        true,
                    );
                }
            }
        }
        self.redraw_window();
    }

    /// Показати плитки пристрою з параметрами `args`.
    /// `saved` — збережений вигляд пристрою: розкладка, порядок камер, камери без галки.
    fn start_view(
        &mut self,
        args: Args,
        password: Option<String>,
        saved: DeviceView,
        relay: Option<relay_source::RelayView>,
    ) {
        self.stop_view();
        self.relay = relay;
        self.tiles = build_tiles(&args, &password, &self.proxy);
        self.args = args;
        self.password = password;
        // Сітка до запуску потоків: облік прихованих плиток правильний з першого кадру,
        // камери без галки не стають у чергу.
        self.layout = saved.layout().unwrap_or_default();
        self.view = grid::View::from_saved(&self.channels(), &saved.order, &saved.off);
        self.saved_view = saved;
        self.fix_selection();
        self.update_hidden();
        self.queue_all();
        // Вікно приховане: потоки запустить `resume`.
        if !self.paused {
            self.start_due();
        }
        self.update_title();
        self.redraw_window();
    }

    /// Зупинити всі потоки поточного пристрою і прибрати його плитки.
    fn stop_view(&mut self) {
        // Ретранслятор міг оновити сесію акаунта: зберегти, поки акаунт той самий.
        if let Some(r) = self.relay.take()
            && let Some(s) = r.relay.take_updated_session()
        {
            self.save_hc_session(r.account.clone(), s.to_secret(&r.account));
        }
        if let Some(mut a) = self.archive.take() {
            a.feed.stop_detached();
            let _ = a.feed.slot.take();
            self.archive_generation = a.feed.generation;
            self.archive_old.push(a.feed);
        }
        // Результати пошуку записів попереднього пристрою відкидаються.
        self.search_generation += 1;
        self.stop_events();
        // Без очікування: FFmpeg може довго завершувати відкриття, вікно не має завмирати.
        // Потоки завершуються у фоні, `about_to_wait` прибирає їх.
        let old = self.tiles.len();
        for t in self.tiles.drain(..) {
            for mut f in std::iter::once(t.sub).chain(t.main) {
                f.stop_detached();
                if f.retiring() {
                    self.retired_feeds.push(f);
                }
            }
        }
        if let Some(gpu) = self.gpu.as_mut() {
            for i in 0..old {
                gpu.clear(i);
            }
        }
        // Стан накладки попереднього пристрою: індекси його плиток уже недійсні.
        self.buttons_rect.set(None);
        self.buttons_tile.set(None);
        self.toolbar_rect.set(None);
        self.toolbar_drawn.set(false);
        self.last_click = None;
        self.context = None;
        self.start_queue.clear();
        self.selected = 0;
        self.maximized = None;
        self.layout = Layout::Auto;
        self.view = grid::View::default();
        self.saved_view = DeviceView::default();
        self.press = None;
        self.drag = None;
        self.swaps.clear();
        self.page = 0;
        self.list_open = false;
    }

    /// Назад до списку пристроїв.
    fn show_devices(&mut self) {
        if !self.devices_mode {
            return;
        }
        self.remember_view();
        // Наступний запуск відкриває те, що було відкрито під час виходу: тут — список.
        self.current_device = None;
        self.current_name = None;
        self.ui_state.last_device = None;
        self.save_ui_state();
        self.stop_view();
        self.password = None;
        let mut screen = self
            .devices_hidden
            .take()
            .unwrap_or_else(|| devices_ui::Screen::load(self.devices_path.clone()));
        // Файл могли змінити вручну чи з іншого вікна: показати і змінювати актуальний.
        screen.reload();
        self.devices = Some(screen);
        self.update_title();
        self.redraw_window();
    }
}

/// Події відкритого реєстратора (Фаза 9).
impl App {
    /// Чи є в пристрою потік подій: прямий ISAPI з паролем (не ретранслятор).
    fn has_events(&self) -> bool {
        self.relay.is_none() && self.devices.is_none() && self.isapi_config().is_some()
    }

    /// Запустити потік подій показаного пристрою, якщо ще не запущено.
    fn ensure_events(&mut self) {
        if self.events.is_some() || self.tiles.is_empty() || !self.has_events() {
            return;
        }
        let Some(cfg) = self.isapi_config() else {
            return;
        };
        self.events_generation += 1;
        let generation = self.events_generation;
        let proxy = self.proxy.clone();
        self.events = Some(events::Listener::start(cfg, move |m| {
            proxy.send_event(UserEvent::Events(generation, m)).is_ok()
        }));
    }

    /// Зупинити потік подій і забути події (перехід до іншого пристрою).
    fn stop_events(&mut self) {
        self.events = None;
        self.events_generation += 1;
        self.journal = events::Journal::default();
        self.event_link = None;
    }

    fn events_message(&mut self, generation: u64, m: events::Message) {
        if generation != self.events_generation {
            return;
        }
        match m {
            events::Message::Link(l) => self.event_link = Some(l),
            events::Message::Alert(a) => {
                let added = self.journal.added;
                self.journal.push(&a, Instant::now(), archive::local_now());
                // Повтор події без відкритої панелі нічого на екрані не змінює.
                if self.journal.added == added && !self.events_open {
                    return;
                }
            }
        }
        self.redraw_window();
    }

    /// Архів камери плитки `i` за 5 с до початку події.
    fn event_archive(&mut self, i: usize, start: RecTime) {
        if !self.view.is_on(i) {
            return;
        }
        let at = start.add_seconds(-5);
        let day = at.day_start();
        self.select(i);
        self.enter_archive(i, Some(day), Some(at.seconds() - day.seconds()));
    }

    /// Панель подій праворуч: нові зверху, активні позначено; стан з'єднання.
    fn events_panel(
        &self,
        ctx: &egui::Context,
        screen: egui::Rect,
        now: Instant,
        actions: &mut Vec<UiAction>,
    ) -> egui::Rect {
        const WIDTH: f32 = 330.0;
        let pal = palette::of_ctx(ctx);
        let tile_of = |c: u32| self.tiles.iter().position(|t| t.spec.channel == Some(c));
        egui::Area::new(egui::Id::unique("events_panel"))
            .order(egui::Order::Foreground)
            .fixed_pos(egui::pos2(
                (screen.right() - 8.0 - WIDTH).max(screen.left()),
                TOOLBAR_ZONE,
            ))
            .constrain(false)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(pal.plate)
                    .corner_radius(4.0)
                    .inner_margin(6.0)
                    .show(ui, |ui| {
                        ui.set_width(WIDTH - 12.0);
                        let link = self
                            .event_link
                            .as_ref()
                            .map_or_else(|| events::Link::Connecting.text(), events::Link::text);
                        let ok = matches!(self.event_link, Some(events::Link::Connected));
                        ui.label(egui::RichText::new(link).color(if ok {
                            pal.muted
                        } else {
                            pal.warn
                        }));
                        if self.journal.episodes.is_empty() {
                            ui.label(
                                egui::RichText::new(tr(
                                    "Подій поки немає. Рух надходить, якщо в реєстраторі для \
                                     нього ввімкнено «Сповістити центр спостереження».",
                                    "No events yet. Motion arrives if the recorder has \
                                     “Notify Surveillance Center” enabled for it.",
                                ))
                                .color(pal.muted),
                            );
                            return;
                        }
                        ui.add_space(2.0);
                        egui::ScrollArea::vertical()
                            .max_height((screen.bottom() - TOOLBAR_ZONE - 60.0).max(80.0))
                            .show(ui, |ui| {
                                for e in &self.journal.episodes {
                                    let tile = e.channel.and_then(tile_of);
                                    let camera = match (tile, e.channel) {
                                        (Some(i), _) => self.tiles[i].spec.label.clone(),
                                        (None, Some(c)) => trf!("Канал {c}", "Channel {c}"),
                                        (None, None) => tr("Реєстратор", "Recorder").into(),
                                    };
                                    let active = e.active(now);
                                    let secs = e.duration().as_secs();
                                    let length = if secs >= 60 {
                                        trf!(
                                            "{} хв {:02} с",
                                            "{} min {:02} s",
                                            secs / 60,
                                            secs % 60
                                        )
                                    } else {
                                        trf!("{secs} с", "{secs} s")
                                    };
                                    let text = format!(
                                        "{}{:02}:{:02}:{:02}  {}  {}  {}",
                                        if active { "● " } else { "" },
                                        e.start.hour,
                                        e.start.minute,
                                        e.start.second,
                                        events::kind_label(&e.kind),
                                        camera,
                                        length
                                    );
                                    ui.horizontal(|ui| {
                                        let on = tile.filter(|&i| self.view.is_on(i));
                                        if let Some(i) = on
                                            && icons::button(
                                                ui,
                                                icons::ph::CORNERS_OUT,
                                                icons::Tone::Nav,
                                                tr(
                                                    "Камера наживо на все вікно",
                                                    "Live camera in the whole window",
                                                ),
                                            )
                                            .clicked()
                                        {
                                            actions.push(UiAction::Maximize(i));
                                        }
                                        let mut rich = egui::RichText::new(text);
                                        if active {
                                            rich = rich.strong().color(pal.warn);
                                        } else {
                                            rich = rich.color(pal.text);
                                        }
                                        let can = on.is_some() && self.has_archive();
                                        let resp = ui.add_enabled(
                                            can,
                                            egui::Button::selectable(false, rich),
                                        );
                                        let resp = if can {
                                            resp.on_hover_text(tr(
                                                "Архів камери з моменту події",
                                                "Camera archive from the event time",
                                            ))
                                        } else {
                                            resp
                                        };
                                        if resp.clicked()
                                            && let Some(i) = on
                                        {
                                            actions.push(UiAction::EventArchive(i, e.start));
                                        }
                                    });
                                }
                            });
                    });
            })
            .response
            .rect
    }
}

/// Стан вікна між запусками (Фаза 8.4).
impl App {
    /// Канал кожної плитки (джерела без каналу — `None`).
    fn channels(&self) -> Vec<Option<u32>> {
        self.tiles.iter().map(|t| t.spec.channel).collect()
    }

    /// Запам'ятати вигляд показаного пристрою: розкладку, порядок камер, камери без галки.
    fn remember_view(&mut self) {
        if let Some(id) = self.current_device.clone() {
            let (order, off) = self.view.saved(
                &self.channels(),
                &self.saved_view.order,
                &self.saved_view.off,
            );
            let view = DeviceView {
                layout: Some(self.layout.text()),
                order,
                off,
            };
            self.ui_state.set_view(&id, view);
        }
    }

    /// Запам'ятати розмір і положення вікна. У повноекранному режимі — без змін;
    /// у розгорнутому — лише позначка, розмір лишається від звичайного вікна.
    fn remember_window(&mut self) {
        let Some(gpu) = &self.gpu else { return };
        let w = &gpu.window;
        // Згорнуте вікно (на Windows — 0×0 у точці -32000) і повний екран нічого не кажуть
        // про звичайний розмір: лишається збережений раніше.
        if w.fullscreen().is_some()
            || w.is_minimized() == Some(true)
            || w.inner_size().width == 0
            || w.inner_size().height == 0
        {
            return;
        }
        let maximized = w.is_maximized();
        let mut state = self.ui_state.window.unwrap_or(ui_state::WindowState {
            width: 1280,
            height: 720,
            x: None,
            y: None,
            maximized: false,
        });
        state.maximized = maximized;
        if !maximized {
            let size = w.inner_size().to_logical::<f64>(w.scale_factor());
            state.width = size.width.round() as u32;
            state.height = size.height.round() as u32;
            let pos = w.outer_position().ok();
            state.x = pos.map(|p| p.x);
            state.y = pos.map(|p| p.y);
        }
        self.ui_state.window = Some(state.clamped());
    }

    /// Позначки в меню: тема, графіка в налаштуваннях і цього запуску.
    fn menu_choice(&self) -> menu::Choice {
        menu::Choice {
            theme: self.ui_state.theme,
            graphics: self.ui_state.graphics,
            graphics_running: self.graphics,
            // Галка — лише з екраном пристроїв: лише там зберігається `ui.toml` і йде
            // перевірка під час запуску.
            update_auto: self
                .devices_mode
                .then_some(self.ui_state.update_check == ui_state::UpdateCheck::Auto),
            // Як і галка оновлень — лише з екраном пристроїв: лише там зберігається `ui.toml`.
            language: self.devices_mode.then_some(self.ui_state.language),
            lang_running: hikview_core::lang::current(),
        }
    }

    /// Вибір у «Меню».
    fn menu_action(&mut self, action: menu::MenuAction) {
        match action {
            menu::MenuAction::SetTheme(theme) => {
                self.ui_state.theme = theme;
                self.save_ui_state();
                self.apply_theme_icons();
            }
            menu::MenuAction::SetGraphics(g) => {
                self.ui_state.graphics = g;
                self.save_ui_state();
                self.notify(if g == self.graphics {
                    tr("Графіка: як зараз", "Graphics: unchanged").into()
                } else {
                    trf!(
                        "Графіка «{}» — після перезапуску HikView",
                        "Graphics “{}” — after restarting HikView",
                        g.label()
                    )
                });
            }
            menu::MenuAction::SetLanguage(l) => {
                self.ui_state.language = l;
                self.save_ui_state();
                let next = l.resolve(locale::system_language().as_deref());
                self.notify(if next == hikview_core::lang::current() {
                    tr("Мова: як зараз", "Language: unchanged").into()
                } else {
                    // Повідомлення — мовою, яка буде після перезапуску.
                    match next {
                        hikview_core::lang::Lang::Uk => "Українська — після перезапуску HikView",
                        hikview_core::lang::Lang::En => "English — after restarting HikView",
                    }
                    .into()
                });
            }
            menu::MenuAction::Diagnose => {
                // `describe` починається з «GPU: » — у звіті назва вже є.
                let gpu = self.gpu.as_ref().map(|g| {
                    let d = g.describe();
                    d.strip_prefix("GPU: ").map_or(d.clone(), str::to_string)
                });
                let text = diagnose::text(gpu);
                tracing::info!("діагностика:\n{text}");
                self.egui.copy_text(text);
                self.notify(
                    tr(
                        "Діагностику скопійовано в буфер обміну",
                        "Diagnostics copied to the clipboard",
                    )
                    .into(),
                );
            }
            menu::MenuAction::CheckUpdates => self.check_updates(true),
            menu::MenuAction::SetUpdateAuto(on) => {
                self.ui_state.update_check = if on {
                    ui_state::UpdateCheck::Auto
                } else {
                    ui_state::UpdateCheck::Off
                };
                self.save_ui_state();
                self.notify(if on {
                    tr(
                        "Оновлення перевірятимуться раз на добу під час запуску",
                        "Updates will be checked once a day at startup",
                    )
                    .into()
                } else {
                    tr(
                        "Автоматичну перевірку оновлень вимкнено",
                        "Automatic update check is off",
                    )
                    .into()
                });
            }
            menu::MenuAction::About => {
                self.about_open = true;
                if self.about_icon.is_none() {
                    let dark = self.icon_dark.unwrap_or(true);
                    self.about_icon = Some(menu::icon_texture(&self.egui, dark));
                }
            }
        }
        self.redraw_window();
    }

    /// Чи темна тема зараз: вибрана, а для «Як у системі» — системна. На Linux системну
    /// дає GNOME (`linux_dark`): `Window::theme()` там після заданої вікну теми повертає
    /// задану.
    fn theme_dark(&self) -> bool {
        let system = self
            .linux_dark
            .map(|d| {
                if d {
                    winit::window::Theme::Dark
                } else {
                    winit::window::Theme::Light
                }
            })
            .or_else(|| self.gpu.as_ref().and_then(|g| g.window.theme()));
        menu::is_dark(self.ui_state.theme, system)
    }

    /// Тема `egui` за [`Self::theme_dark`] (явно, а не «як у системі»: системну тему egui
    /// бере з winit, а та на Linux її не знає).
    fn egui_theme(&self) -> egui::Theme {
        if self.theme_dark() {
            egui::Theme::Dark
        } else {
            egui::Theme::Light
        }
    }

    fn new_gpu(&self, window: Arc<Window>) -> Result<Gpu, String> {
        let proxy = self.proxy.clone();
        Gpu::new(window, self.graphics, move |m| {
            let _ = proxy.send_event(UserEvent::GpuLost(m));
        })
        .map_err(|e| e.to_string())
    }

    /// Підготувати накладку egui до нового [`Gpu`] і зберегти його.
    fn attach_gpu(&mut self, gpu: Gpu) {
        tracing::info!("{}", gpu.describe());
        // Позначка «цього запуску» в меню — за справжнім рушієм, якщо він інший, ніж у
        // налаштуваннях («Авто» тут збігається з будь-яким): `WGPU_BACKEND` чи запасний
        // «Авто» після невдачі вибраного.
        let actual = gpu::graphics_of(gpu.backend());
        let env = std::env::var_os("WGPU_BACKEND").is_some_and(|v| !v.is_empty());
        let auto = self.graphics == ui_state::Graphics::Auto;
        if (!auto && self.graphics != actual) || (auto && env) {
            self.graphics = actual;
        }
        // Масштаб накладки клавішами (Ctrl +/-) зсунув би її відносно відео:
        // комірки плиток переводяться в точки лише за масштабом екрана.
        self.egui.options_mut(|o| o.zoom_with_keyboard = false);
        self.egui_input = Some(egui_winit::State::new(
            self.egui.clone(),
            egui::ViewportId::ROOT,
            &*gpu.window,
            Some(gpu.window.scale_factor() as f32),
            // Системна тема на старті: інакше egui до першої зміни теми в системі
            // вважав би її темною.
            gpu.window.theme(),
            None,
        ));
        self.gpu = Some(gpu);
        menu::install_visuals(&self.egui);
        icons::install(&self.egui);
        self.apply_theme_icons();
    }

    /// Пристрій GPU втрачено (скидання чи оновлення драйвера, від'єднаний eGPU): створити
    /// рендер заново в тому самому вікні. Текстури накладки жили в старому пристрої, тож
    /// і контекст egui новий (стан полів накладки скидається); відео з'явиться з
    /// наступним кадром кожної камери. `false` — GPU не відновлено.
    fn gpu_lost(&mut self, message: &str) -> bool {
        let Some(old) = self.gpu.take() else {
            return true;
        };
        tracing::warn!("пристрій GPU втрачено ({message}): рендер створюється заново");
        let window = old.window.clone();
        // Стару поверхню звільнити до створення нової на тому самому вікні.
        drop(old);
        let had_about = self.about_icon.take().is_some();
        self.egui = egui::Context::default();
        self.icon_dark = None;
        match self.new_gpu(window) {
            Ok(gpu) => {
                self.attach_gpu(gpu);
                // Останні кадри — знову в текстури: плитка на паузі, з помилкою чи архів на
                // паузі нового кадру не отримає.
                if let Some(gpu) = self.gpu.as_mut() {
                    for (i, t) in self.tiles.iter().enumerate() {
                        if let Some(image) = &t.image
                            && let Err(e) = gpu.upload(i, &image.frame)
                        {
                            tracing::info!("{}: кадр не відновлено: {e}", t.spec.label);
                        }
                    }
                }
                if had_about {
                    self.about_icon = Some(menu::icon_texture(&self.egui, self.theme_dark()));
                }
                self.redraw_window();
                true
            }
            Err(e) => {
                tracing::error!("GPU не відновлено: {e}");
                self.error = Some(format!("GPU не відновлено після втрати пристрою: {e}"));
                false
            }
        }
    }

    /// Іконка вікна, панелі задач і Dock за вибраною темою (з системною — за системою).
    fn apply_theme_icons(&mut self) {
        let Some(gpu) = self.gpu.as_ref() else {
            return;
        };
        // Рамка й заголовок вікна — за вибраною темою; «Як у системі» — без примусу
        // (8.7.7). Ставиться лише при зміні: на macOS це породжує `ThemeChanged`.
        let wanted = match self.ui_state.theme {
            ui_state::Theme::System => None,
            ui_state::Theme::Light => Some(winit::window::Theme::Light),
            ui_state::Theme::Dark => Some(winit::window::Theme::Dark),
        };
        if self.window_theme != Some(wanted) {
            gpu.window.set_theme(wanted);
            self.window_theme = Some(wanted);
        }
        let gpu = self.gpu.as_ref().expect("перевірено вище");
        let dark = self.theme_dark();
        if self.icon_dark == Some(dark) {
            return;
        }
        self.icon_dark = Some(dark);
        gpu.window.set_window_icon(menu::window_icon(dark));
        menu::set_dock_icon(dark);
        if self.about_icon.is_some() {
            self.about_icon = Some(menu::icon_texture(&self.egui, dark));
        }
    }

    /// Перевірити оновлення у фоні (14.U.4). З меню (`manual`) — повідомлення про будь-який
    /// результат; під час запуску — лише вікно, коли є новіша версія.
    fn check_updates(&mut self, manual: bool) {
        if let Some(wanted) = &mut self.update_checking {
            // Перевірка під час запуску ще йде: її результат показати як для меню.
            if manual {
                *wanted = true;
                self.notify(
                    tr(
                        "Перевірка оновлень уже йде",
                        "An update check is already running",
                    )
                    .into(),
                );
            }
            return;
        }
        self.update_checking = Some(manual);
        self.ui_state.update_checked_at = Some(update::now_secs());
        self.save_ui_state();
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let outcome = hikview_core::panic::catch(update::check).unwrap_or_else(|p| {
                update::Outcome::Failed(trf!("внутрішня помилка: {p}", "internal error: {p}"))
            });
            let _ = proxy.send_event(UserEvent::Update(manual, outcome));
        });
        if manual {
            self.notify(tr("Перевірка оновлень…", "Checking for updates…").into());
        }
    }

    fn update_checked(&mut self, manual: bool, outcome: update::Outcome) {
        let manual = manual || self.update_checking.take() == Some(true);
        match outcome {
            update::Outcome::Newer(r) => {
                tracing::info!("оновлення: доступна версія {}", r.version);
                // Завантаження чи встановлення, що вже йде, не перериваємо.
                let idle = self.update.as_ref().is_none_or(|o| {
                    matches!(o.stage, update::Stage::Ready | update::Stage::Failed(_))
                });
                if idle {
                    self.update = Some(update::Offer {
                        release: r,
                        stage: update::Stage::Ready,
                    });
                }
                self.redraw_window();
            }
            update::Outcome::Current(v) => {
                tracing::info!("оновлення: встановлено останню версію {v}");
                if manual {
                    self.notify(trf!(
                        "Встановлено останню версію {v}",
                        "The latest version {v} is installed"
                    ));
                }
            }
            update::Outcome::Failed(e) => {
                tracing::warn!("оновлення не перевірено: {e}");
                if manual {
                    self.notify(trf!(
                        "Оновлення не перевірено: {e}",
                        "Update not checked: {e}"
                    ));
                }
            }
        }
    }

    /// Вибір у вікні «Оновлення».
    fn update_action(&mut self, action: update::WindowAction) {
        match action {
            update::WindowAction::Close => {
                if let Some(update::Stage::Downloading(p)) = self.update.as_ref().map(|o| &o.stage)
                {
                    p.cancel.store(true, Ordering::Relaxed);
                }
                self.update = None;
            }
            update::WindowAction::Cancel => {
                if let Some(update::Stage::Downloading(p)) = self.update.as_ref().map(|o| &o.stage)
                {
                    p.cancel.store(true, Ordering::Relaxed);
                }
            }
            update::WindowAction::Install => self.install_update(),
            update::WindowAction::Restart => {
                if let Some(update::Stage::Installed(exe)) = self.update.as_ref().map(|o| &o.stage)
                {
                    tracing::info!("перезапуск з новою версією: {}", exe.display());
                    self.restart = Some(exe.clone());
                    // Вихід через звичайний шлях: стан вікна зберігається до запуску нової версії.
                    self.close_at = Some(Instant::now());
                }
            }
        }
        self.redraw_window();
    }

    /// Завантажити й встановити пакет новішої версії у фоні (14.U.5).
    fn install_update(&mut self) {
        let Some(offer) = &mut self.update else {
            return;
        };
        if matches!(offer.stage, update::Stage::Downloading(_)) {
            return;
        }
        let progress = Arc::new(install::Progress::default());
        offer.stage = update::Stage::Downloading(progress.clone());
        let release = offer.release.clone();
        let proxy = self.proxy.clone();
        std::thread::spawn(move || {
            let tick = proxy.clone();
            let result = hikview_core::panic::catch(|| {
                install::run(&release, &progress, || {
                    let _ = tick.send_event(UserEvent::UpdateProgress);
                })
            })
            .unwrap_or_else(|p| Err(trf!("внутрішня помилка: {p}", "internal error: {p}")));
            let _ = proxy.send_event(UserEvent::UpdateInstalled(result));
        });
    }

    fn update_installed(&mut self, result: Result<install::Done, String>) {
        let stage = match result {
            Ok(install::Done::Restart(exe)) => update::Stage::Installed(exe),
            Ok(install::Done::Opened) => update::Stage::Opened,
            Err(e) if e == install::cancelled() => {
                self.notify(
                    tr(
                        "Завантаження оновлення скасовано",
                        "Update download cancelled",
                    )
                    .into(),
                );
                update::Stage::Ready
            }
            Err(e) => {
                tracing::warn!("оновлення не встановлено: {e}");
                update::Stage::Failed(e)
            }
        };
        if let Some(offer) = &mut self.update {
            offer.stage = stage;
        } else if let update::Stage::Installed(_) = stage {
            // Вікно закрили під час завантаження, а встановлення вже йшло.
            self.notify(
                tr(
                    "Оновлення встановлено: нова версія — з наступного запуску",
                    "Update installed: the new version starts with the next launch",
                )
                .into(),
            );
        }
        self.redraw_window();
    }

    fn save_ui_state(&self) {
        let Some(path) = self.ui_state_path.as_deref().filter(|_| self.devices_mode) else {
            return;
        };
        if let Err(e) = ui_state::save(path, &self.ui_state) {
            tracing::warn!("стан вікна не збережено: {e}");
        }
    }
}

/// Перевірка підключення з форми: deviceInfo і кількість каналів.
/// Перевірити за адресою, а якщо її немає або вона не відповідає — за запасною
/// (зовнішньою з Hik-Connect), як і відкриття пристрою.
fn check_with_fallback(
    device: &hikview_core::devices::Device,
    password: &str,
    timeout: Duration,
) -> Result<String, String> {
    let remote = device.remote();
    if device.host.is_empty() {
        return match remote {
            Some(r) => check_device(&r, password, timeout)
                .map(|t| trf!("{t} (зовнішня адреса)", "{t} (external address)")),
            None => Err(tr("адресу не вказано", "no address given").into()),
        };
    }
    match (check_device(device, password, timeout), remote) {
        (Ok(t), _) => Ok(t),
        (Err(e), None) => Err(e),
        (Err(e), Some(r)) => check_device(&r, password, timeout)
            .map(|t| {
                trf!(
                    "{t} (зовнішня адреса; основна: {e})",
                    "{t} (external address; main: {e})"
                )
            })
            .map_err(|e2| trf!("{e}; зовнішня адреса: {e2}", "{e}; external address: {e2}")),
    }
}

fn check_device(
    device: &hikview_core::devices::Device,
    password: &str,
    timeout: Duration,
) -> Result<String, String> {
    let mut cfg = hikview_isapi::Config::new(device.host.clone(), device.user.clone(), password);
    cfg.port = device.http_port;
    cfg.https = device.https;
    cfg.accept_invalid_certs = device.insecure_tls;
    cfg.timeout = timeout;
    let client = hikview_isapi::Client::new(cfg).map_err(|e| e.to_string())?;
    let info = client.device_info().map_err(|e| e.to_string())?;
    let mut text = recorder::describe(&info);
    if let Ok(found) = client.channels() {
        text.push_str(&trf!(", каналів {}", ", {} channels", found.channels.len()));
    }
    Ok(text)
}

impl ApplicationHandler<UserEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.gpu.is_some() {
            return;
        }
        let mut attrs = Window::default_attributes()
            .with_title("HikView")
            .with_inner_size(LogicalSize::new(1280.0, 720.0));
        // Linux: app_id (Wayland) і WM_CLASS (X11) — як `StartupWMClass` у hikview.desktop,
        // щоб панель знайшла іконку з файла .desktop.
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            use winit::platform::wayland::WindowAttributesExtWayland;
            use winit::platform::x11::WindowAttributesExtX11;
            attrs = WindowAttributesExtWayland::with_name(attrs, "hikview", "hikview");
            attrs = WindowAttributesExtX11::with_name(attrs, "hikview", "hikview");
        }
        if let Some(w) = self.ui_state.window.filter(|_| self.devices_mode) {
            attrs = attrs
                .with_inner_size(LogicalSize::new(w.width as f64, w.height as f64))
                .with_maximized(w.maximized);
            // Монітор могли від'єднати: положення лише тоді, коли кут вікна на якомусь екрані.
            if let (Some(x), Some(y)) = (w.x, w.y)
                && event_loop.available_monitors().any(|m| {
                    let (p, s) = (m.position(), m.size());
                    x >= p.x
                        && y >= p.y
                        && i64::from(x) < i64::from(p.x) + i64::from(s.width) - 50
                        && i64::from(y) < i64::from(p.y) + i64::from(s.height) - 50
                })
            {
                attrs = attrs.with_position(PhysicalPosition::new(x, y));
            }
        }
        if self.args.fullscreen {
            attrs = attrs.with_fullscreen(Some(Fullscreen::Borderless(None)));
        }
        let gpu = event_loop
            .create_window(attrs)
            .map_err(|e| e.to_string())
            .and_then(|w| self.new_gpu(Arc::new(w)));
        match gpu {
            Ok(gpu) => {
                // Linux: winit системної теми не знає — береться з GNOME. Визначається до
                // того, як вікну задано тему: потім `theme()` повертає задану.
                let no_system_theme = gpu.window.theme().is_none();
                self.attach_gpu(gpu);
                if no_system_theme {
                    let proxy = self.proxy.clone();
                    menu::watch_linux_theme(move |dark| {
                        let _ = proxy.send_event(UserEvent::SystemTheme(dark));
                    });
                }
                self.queue_all();
                self.start_due();
                if let Some(i) = self.args.maximized.filter(|&i| i < self.tiles.len()) {
                    self.select(i);
                    self.set_maximized(Some(i));
                }
                if let Some(start) = self.args.archive {
                    match self
                        .tiles
                        .iter()
                        .position(|t| t.spec.channel == Some(start.channel))
                    {
                        Some(i) => self.enter_archive(i, start.date, start.at),
                        None => {
                            tracing::info!("--archive: каналу {} немає серед плиток", start.channel)
                        }
                    }
                }
                self.update_title();
                self.redraw_window();
                if let Some(id) = self.auto_open.take() {
                    self.open_device(id, None, Remember::Stored);
                }
                // Під час запуску — лише з екраном пристроїв (там зберігається `ui.toml`).
                if self.devices_mode
                    && self.ui_state.update_check == ui_state::UpdateCheck::Auto
                    && update::due(self.ui_state.update_checked_at, update::now_secs())
                {
                    self.check_updates(false);
                }
            }
            Err(e) => {
                self.error = Some(format!("вікно або GPU: {e}"));
                event_loop.exit();
            }
        }
    }

    fn exiting(&mut self, _event_loop: &ActiveEventLoop) {
        // Сесію, оновлену ретранслятором під час перегляду, зберегти тут і зараз: черга
        // сховища після виходу вже не виконається.
        if let Some(r) = &self.relay
            && self.hc_account().as_deref() == Some(r.account.as_str())
            && let Some(s) = r.relay.take_updated_session()
        {
            let _ = self
                .passwords
                .save(secrets::HIKCONNECT_SESSION, &s.to_secret(&r.account));
        }
        if self.devices_mode {
            self.remember_view();
            // Наступний запуск відкриває те, що відкрито зараз; список — якщо пристрій
            // так і не відкрився (недоступний, скасовано запит пароля).
            self.ui_state.last_device = self.current_device.clone();
            self.remember_window();
            self.save_ui_state();
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: UserEvent) {
        match event {
            UserEvent::ArchiveFrame => {
                if self.archive.is_some() {
                    self.redraw_window();
                }
            }
            UserEvent::Archive(generation, e) => self.archive_event(generation, e),
            UserEvent::Search(generation, r) => self.archive_search_done(generation, r),
            // Події плиток попереднього пристрою після переходу до списку.
            UserEvent::Frame(i, _) | UserEvent::Source(i, ..) if i >= self.tiles.len() => {}
            UserEvent::Devices(e) => self.device_event(e),
            UserEvent::Notice(text) => self.notify(text),
            UserEvent::Update(manual, outcome) => self.update_checked(manual, outcome),
            UserEvent::UpdateProgress => {
                if self.update.is_some() {
                    self.redraw_window();
                }
            }
            UserEvent::UpdateInstalled(result) => self.update_installed(result),
            UserEvent::Woke(gap) => self.woke(gap),
            UserEvent::Stats => tracing::info!(
                "{}",
                stats::line(&stats::Process::read(), &self.feed_stats())
            ),
            UserEvent::GpuLost(m) => {
                if !self.gpu_lost(&m) {
                    event_loop.exit();
                }
            }
            UserEvent::ClipProgress => self.redraw_window(),
            UserEvent::Events(generation, m) => self.events_message(generation, m),
            UserEvent::SystemTheme(dark) => {
                self.linux_dark = Some(dark);
                if let Some(input) = self.egui_input.as_mut() {
                    input.egui_input_mut().system_theme = Some(if dark {
                        egui::Theme::Dark
                    } else {
                        egui::Theme::Light
                    });
                }
                self.apply_theme_icons();
                self.redraw_window();
            }
            UserEvent::ClipDone(text) => {
                self.clip = None;
                self.notify(text);
            }
            UserEvent::Frame(i, kind) => {
                let in_archive = self.archive.as_ref().is_some_and(|a| a.tile == i);
                let wanted = !in_archive
                    && match kind {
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
                    SourceEvent::Opened(info) => tracing::info!(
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
                    } => tracing::warn!(
                        "{label}: помилка джерела: {error}; спроба {attempt}, наступна через {:.1} с",
                        delay.as_secs_f64()
                    ),
                    SourceEvent::Failed(e) => tracing::warn!("{label}: помилка джерела: {e}"),
                    _ => {}
                }
                if let SourceEvent::Failed(e @ StreamError::Key(_)) = &event
                    && let Some(r) = self.relay.as_mut()
                {
                    r.key_error = Some(e.to_string());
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
        // Спершу подія йде в `egui`: клавіші й кліки, які він взяв (курсор над панеллю,
        // фокус у полі вводу), до відео не доходять.
        let consumed = match (self.egui_input.as_mut(), self.gpu.as_ref()) {
            (Some(input), Some(gpu)) => {
                let r = input.on_window_event(&gpu.window, &event);
                // На саму перерисовку egui теж відповідає «перемалювати»: без цієї
                // перевірки вікно перемальовується безперервно.
                if r.repaint && !matches!(event, WindowEvent::RedrawRequested) {
                    gpu.window.request_redraw();
                }
                r.consumed
            }
            _ => false,
        };
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            // egui-winit бере нову системну тему з цієї ж події; тут — іконка.
            WindowEvent::ThemeChanged(_) => {
                self.apply_theme_icons();
                self.redraw_window();
            }
            WindowEvent::Resized(size) => {
                // Розмір 0×0 — згорнуте вікно (Windows).
                self.set_hidden(size.width == 0 || size.height == 0);
                if let Some(gpu) = self.gpu.as_mut() {
                    gpu.resize(size.width, size.height);
                    gpu.window.request_redraw();
                }
            }
            WindowEvent::Occluded(hidden) => self.set_hidden(hidden),
            // Інший монітор чи змінений масштаб екрана (Фаза 12.5): накладка бере масштаб
            // з вікна на кожному кадрі, плитки — з фізичного розміру; розмір поверхні
            // оновить `Resized`, що йде слідом, а тут — перемалювати й записати в журнал.
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                tracing::info!("масштаб екрана: {scale_factor}");
                self.redraw_window();
            }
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
            } if !consumed && self.devices.is_none() => self.key(logical_key, physical_key),
            WindowEvent::CursorMoved { position, .. } => {
                self.cursor = (position.x, position.y);
                self.last_motion = Instant::now();
                self.drag_motion();
            }
            // Курсор поза вікном: не над жодною плиткою і не над панеллю.
            WindowEvent::CursorLeft { .. } => self.cursor = (f64::NAN, f64::NAN),
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Left,
                ..
            } if !consumed && self.devices.is_none() => {
                // Клік поза відкритим меню лише закриває його, як системні меню.
                if self.context.take().is_some() {
                    self.redraw_window();
                } else {
                    self.click();
                }
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: MouseButton::Right,
                ..
            } if !consumed && self.devices.is_none() => self.context_click(),
            // Відпускання — завжди: перетягування могло закінчитися над панеллю.
            WindowEvent::MouseInput {
                state: ElementState::Released,
                button: MouseButton::Left,
                ..
            } => self.release(consumed),
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let now = Instant::now();
        if self.close_at.is_some_and(|at| now >= at) {
            event_loop.exit();
            return;
        }
        if self.egui_wake.is_some_and(|at| now >= at) {
            self.egui_wake = None;
            self.redraw_window();
        }
        if self
            .notice
            .as_ref()
            .is_some_and(|(_, since)| now >= *since + NOTICE)
        {
            self.notice = None;
            self.redraw_window();
        }
        // Панель намальована, а показувати її вже не треба: перемалювати без неї.
        if self.toolbar_drawn.get() && self.gpu.is_some() {
            let ppp = self
                .gpu
                .as_ref()
                .map_or(1.0, |g| g.window.scale_factor() as f32);
            if !self.toolbar_visible(ppp) {
                self.redraw_window();
            }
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
        if let Some(a) = self.archive.as_mut() {
            a.feed.reap();
        }
        for f in &mut self.archive_old {
            f.reap();
        }
        for f in &mut self.retired_feeds {
            f.reap();
        }
        self.retired_feeds.retain(Feed::retiring);
        self.ensure_events();
        // Подія закінчилась сама (рамка, дзвіночок) чи в панелі йде тривалість.
        let active = self.journal.active_count(now);
        if self.hidden_since.is_none()
            && (active != self.events_active
                || (active > 0 && self.events_open && now >= self.next_tick))
        {
            self.redraw_window();
        }
        self.events_active = active;
        if now >= self.next_tick {
            self.next_tick = now + TICK;
            if self.hidden_since.is_none() && self.tiles.iter().any(Tile::animated) {
                self.redraw_window();
            }
            if self.hidden_since.is_none() && self.archive.is_some() {
                self.update_title();
                self.redraw_window();
            }
        }
        event_loop.set_control_flow(match self.next_wake() {
            Some(at) => ControlFlow::WaitUntil(at),
            None => ControlFlow::Wait,
        });
    }
}

/// Рядок версії застосунку з версією FFmpeg.
fn version_line() -> String {
    format!(
        "{}, FFmpeg {}",
        hikview_core::version::describe("HikView"),
        hikview_stream::ffmpeg_version()
    )
}

fn main() -> ExitCode {
    if matches!(std::env::args().nth(1).as_deref(), Some("--version" | "-V")) {
        println!("{}", version_line());
        return ExitCode::SUCCESS;
    }
    // Діагностика для звіту про помилку (Фаза 12.6).
    if std::env::args().nth(1).as_deref() == Some("--diagnose") {
        print!("{}", diagnose::text(None));
        return ExitCode::SUCCESS;
    }
    // Перевірка сховища паролів ОС (Фаза 8.2): запис, читання і видалення тестового запису.
    if std::env::args().nth(1).as_deref() == Some("--check-secrets") {
        return match secrets::self_check() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("помилка: {e}");
                ExitCode::from(1)
            }
        };
    }
    // Старі версії macOS передають застосунку з Finder аргумент `-psn_…`.
    let argv: Vec<String> = std::env::args()
        .skip(1)
        .filter(|a| !a.starts_with("-psn_"))
        .collect();
    if !argv.iter().any(|a| a == "-h" || a == "--help") {
        let file = log::init();
        tracing::info!("{}", version_line());
        tracing::info!("ОС: {}", diagnose::os());
        // Мова системи — уже до розбору аргументів і назв плиток режиму командного рядка;
        // вибір з `ui.toml` (режим пристроїв) ставиться в `run` (14.L).
        hikview_core::lang::set(
            hikview_core::lang::Language::System.resolve(locale::system_language().as_deref()),
        );
        if let Some(w) = diagnose::untested_os_warning() {
            tracing::warn!("{w}");
        }
        if let Some(f) = file {
            tracing::info!("журнал: {}", f.display());
        }
    }
    if let Some((path, seconds)) = args::devices_mode(&argv) {
        return run(args::empty(), None, Some(path), seconds);
    }
    let mut args = match args::parse(argv) {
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
        tracing::warn!(
            "увага: HIK_PASS задано, але користувача не вказано (--user або user@ в URL)"
        );
    }
    if password.is_none()
        && args
            .sources
            .iter()
            .any(|s| hikview_stream::source::is_rtsp(&s.source) && rtsp::has_user(&s.source))
    {
        tracing::warn!(
            "увага: HIK_PASS не задано, підключення без пароля; задайте його: read -rs HIK_PASS && export HIK_PASS"
        );
    }

    // Назви і список каналів з реєстратора — до відкриття вікна. Кілька запитів, кожен
    // з таймаутом --timeout-ms; недоступний хост зупиняє опитування на першому запиті.
    let _ = recorder::query(&mut args, password.as_deref());
    if let Err(e) = args::check_maximized(&args) {
        tracing::warn!("помилка: {e}");
        return ExitCode::from(1);
    }
    let seconds = args.seconds;
    run(args, password, None, seconds)
}

/// Вікно і цикл подій: з джерелами `args` або зі списком пристроїв (`devices` — шлях
/// до файлу пристроїв; усередині `None` — каталог налаштувань невідомий).
fn run(
    args: Args,
    password: Option<String>,
    devices: Option<Option<std::path::PathBuf>>,
    seconds: Option<u64>,
) -> ExitCode {
    // Після оновлення на Windows у теці програми лишаються `*.old` (14.U.5). Після
    // «Перезапустити» попередня версія ще кілька секунд працює з ними — тому ще двічі.
    #[cfg(windows)]
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(std::path::Path::to_path_buf))
    {
        std::thread::spawn(move || {
            for wait in [0, 3, 10] {
                std::thread::sleep(Duration::from_secs(wait));
                install::remove_old_files(&dir);
            }
        });
    }
    let event_loop = match EventLoop::<UserEvent>::with_user_event().build() {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!("помилка: не вдалося створити цикл подій: {e}");
            return ExitCode::from(1);
        }
    };
    // Перерисовка за подіями: нові кадри, зміна розміру, таймер накладки.
    event_loop.set_control_flow(ControlFlow::Wait);
    let proxy = event_loop.create_proxy();
    {
        let woke = proxy.clone();
        wake::spawn(move |gap| woke.send_event(UserEvent::Woke(gap)).is_ok());
        let tick = proxy.clone();
        stats::spawn(move || tick.send_event(UserEvent::Stats).is_ok());
    }
    let devices_path = devices.clone().flatten();
    let ui_state_path = devices_path.as_deref().map(ui_state::path_near);
    let ui_state = match &ui_state_path {
        Some(p) => {
            let (state, error) = ui_state::load(p);
            if let Some(e) = error {
                tracing::warn!("стан вікна не прочитано, типові значення: {e}");
            }
            state
        }
        None => UiState::default(),
    };
    // Мова інтерфейсу (14.L) — до назв плиток і першого кадру; далі лише читається.
    let system_lang = locale::system_language();
    let lang = ui_state.language.resolve(system_lang.as_deref());
    hikview_core::lang::set(lang);
    tracing::info!(
        "мова інтерфейсу: {lang:?} (вибір {:?}, мова системи {})",
        ui_state.language,
        system_lang.as_deref().unwrap_or("невідома")
    );
    let tiles = build_tiles(&args, &password, &proxy);
    let close_at = seconds.map(|s| Instant::now() + Duration::from_secs(s));
    let now = Instant::now();
    let n_tiles = tiles.len();
    let mut app = App {
        args,
        proxy,
        tiles,
        gpu: None,
        egui: egui::Context::default(),
        egui_input: None,
        egui_wake: None,
        selected: 0,
        maximized: None,
        layout: Layout::Auto,
        view: grid::View::new(n_tiles),
        swaps: grid::SwapHistory::default(),
        press: None,
        drag: None,
        saved_view: DeviceView::default(),
        page: 0,
        list_open: false,
        last_motion: now,
        toolbar_drawn: std::cell::Cell::new(false),
        toolbar_rect: std::cell::Cell::new(None),
        buttons_rect: std::cell::Cell::new(None),
        buttons_tile: std::cell::Cell::new(None),
        start_queue: VecDeque::new(),
        next_start: now,
        hidden_since: None,
        paused: false,
        cursor: (f64::NAN, f64::NAN),
        modifiers: ModifiersState::empty(),
        last_click: None,
        context: None,
        close_at,
        title_at: now,
        next_tick: now,
        redraw_time: Timing::default(),
        surface_wait: Timing::default(),
        info_overlay: false,
        archive: None,
        archive_old: Vec::new(),
        retired_feeds: Vec::new(),
        search_generation: 0,
        events: None,
        events_generation: 0,
        journal: events::Journal::default(),
        event_link: None,
        events_open: false,
        events_active: 0,
        archive_generation: 0,
        password,
        relay: None,
        error: None,
        devices_mode: devices.is_some(),
        devices: devices.map(devices_ui::Screen::load),
        devices_hidden: None,
        devices_path,
        passwords: Arc::new(secrets::Passwords::os()),
        secret_jobs: secret_queue(),
        graphics: ui_state.graphics,
        ui_state,
        ui_state_path,
        current_device: None,
        current_name: None,
        notice: None,
        clip: None,
        about_open: false,
        about_icon: None,
        update: None,
        restart: None,
        update_checking: None,
        icon_dark: None,
        window_theme: None,
        linux_dark: None,
        auto_open: None,
    };
    // Останній пристрій відкривається одразу; якщо його видалено — показується список.
    app.auto_open = app.ui_state.last_device.clone().filter(|id| {
        app.devices
            .as_ref()
            .is_some_and(|s| s.list.get(id).is_some())
    });
    if let Err(e) = event_loop.run_app(&mut app) {
        tracing::warn!("помилка циклу подій: {e}");
        return ExitCode::from(1);
    }
    app.stop_all();
    // Нова версія (14.U.5): з тими самими аргументами, після збереження стану.
    if let Some(exe) = app.restart.take() {
        let argv: Vec<String> = std::env::args()
            .skip(1)
            .filter(|a| !a.starts_with("-psn_"))
            .collect();
        if let Err(e) = std::process::Command::new(&exe).args(argv).spawn() {
            tracing::warn!("нова версія не запустилася ({}): {e}", exe.display());
        }
    }
    if let Some(e) = &app.error {
        tracing::warn!("помилка: {e}");
        return ExitCode::from(1);
    }
    println!("{}", app.summary());
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn double_click_in_archive_ignores_tile() {
        let t = Instant::now();
        let soon = t + Duration::from_millis(200);
        // Архів: будь-де у вікні.
        assert!(is_double(Some((t, None)), soon, None));
        assert!(is_double(Some((t, Some(2))), soon, None));
        // Живе відео: лише та сама плитка.
        assert!(is_double(Some((t, Some(2))), soon, Some(Some(2))));
        assert!(!is_double(Some((t, Some(2))), soon, Some(Some(3))));
        // Задовго або першого кліку не було.
        assert!(!is_double(
            Some((t, None)),
            t + DOUBLE_CLICK + Duration::from_millis(1),
            None
        ));
        assert!(!is_double(None, soon, None));
    }

    #[test]
    fn clock_with_milliseconds() {
        let t = RecTime::parse("2026-12-18T06:48:46").unwrap().seconds() * 1000 + 120;
        assert_eq!(clock(t), "06:48:46");
        assert_eq!(clock_ms(t), "06:48:46.120");
        assert_eq!(clock_ms(t + 880), "06:48:47.000");
    }

    /// Видалення пристрою (Фаза 8.6): файл без пристрою і без пароля, пароль прибрано
    /// зі сховища; дії зі сховищем виконуються в порядку надходження.
    #[test]
    fn delete_device_removes_password_in_order() {
        let dir = std::env::temp_dir().join(format!("hikview-delete-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("devices.toml");
        let mut screen = devices_ui::Screen::load(Some(path.clone()));
        let d = hikview_core::devices::Device::new("d1", "Офіс", "10.0.0.2", "admin");
        let saved = screen.store(d, true).unwrap();
        let passwords = Arc::new(secrets::Passwords::with_store(Box::new(
            secrets::MemoryStore::default(),
        )));
        let queue = secret_queue();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        // Збереження і одразу видалення: черга не дає видаленню обігнати запис.
        for remove in [false, true] {
            let (p, id, tx) = (Arc::clone(&passwords), saved.id.clone(), done_tx.clone());
            queue
                .send(Box::new(move || {
                    let code = secrets::verify_code_key(&id);
                    if remove {
                        secrets::remove_device(&p, &id).unwrap();
                    } else {
                        p.save(&id, "pa55-secret");
                        p.save(&code, "c0de-secret");
                    }
                    tx.send(()).unwrap();
                }))
                .unwrap();
        }
        done_rx.recv().unwrap();
        done_rx.recv().unwrap();
        assert!(matches!(
            passwords.lookup(&saved.id),
            secrets::Lookup::Missing
        ));
        assert!(matches!(
            passwords.lookup(&secrets::verify_code_key(&saved.id)),
            secrets::Lookup::Missing
        ));
        screen.remove(&saved.id).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("pa55-secret"));
        assert!(!text.contains("10.0.0.2"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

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
