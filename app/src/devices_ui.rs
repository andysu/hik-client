//! Екран пристроїв (Фаза 8.3): список, додавання, зміна, видалення, перевірка підключення.
//!
//! Екран лише малює і збирає дії ([`Action`]); мережа і сховище паролів працюють у
//! фонових потоках `main.rs`, а результати повертаються сюди методами `*_done`.

use std::collections::HashMap;
use std::path::PathBuf;

use hikview_core::devices::{self, DEFAULT_RTSP_PORT, Device, DeviceList};
use hikview_core::lang::tr;
use hikview_core::trf;

use crate::hikconnect_ui::{HcAction, HcWindow};

/// Дія користувача на екрані пристроїв.
pub enum Action {
    /// Відкрити перегляд пристрою.
    Open(String),
    /// Вибір у «Меню» (тема, «Про HikView»).
    Menu(crate::menu::MenuAction),
    /// Зберегти пристрій; `password` — новий пароль, якщо його введено.
    Save {
        device: Device,
        /// Новий пристрій: ідентифікатор видається під час збереження.
        is_new: bool,
        password: Option<String>,
        /// Код перевірки пристрою Hik-Connect.
        verify: VerifyChange,
    },
    /// Видалити пристрій (уже підтверджено).
    Delete(String),
    /// Перевірити підключення з даними форми.
    Check {
        device: Device,
        password: Option<String>,
        /// Пристрій, чий збережений пароль можна взяти, якщо поле пароля порожнє: лише
        /// коли адреса, порти, логін і HTTPS у формі ті самі, що й у збереженого пристрою.
        stored: Option<String>,
        /// Перевірка за адресою (у пристрою з Hik-Connect адреси може не бути).
        by_address: bool,
        /// Перевірка через Hik-Connect (лише для пристроїв з Hik-Connect).
        relay: Option<RelayCheck>,
        token: u64,
    },
    /// Дія у вікні Hik-Connect.
    HikConnect(HcAction),
    /// Пароль введено у запиті перед відкриттям.
    Password {
        id: String,
        password: String,
        remember: bool,
    },
}

/// Перевірка пристрою через ретранслятор Hik-Connect.
#[derive(Clone, PartialEq, Eq)]
pub struct RelayCheck {
    pub serial: String,
    /// Код з форми, ще не збережений.
    pub code: Option<String>,
    /// Пристрій, чий збережений код узяти, якщо поле коду порожнє.
    pub stored_code: Option<String>,
}

impl std::fmt::Debug for RelayCheck {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayCheck")
            .field("code", &self.code.as_ref().map(|_| "***"))
            .field("stored_code", &self.stored_code)
            .finish_non_exhaustive()
    }
}

/// Що зробити зі збереженим кодом перевірки (ключем шифрування відео) пристрою.
#[derive(Clone, PartialEq, Eq)]
pub enum VerifyChange {
    Keep,
    Set(String),
    Remove,
}

impl std::fmt::Debug for VerifyChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            VerifyChange::Keep => "Keep",
            VerifyChange::Set(_) => "Set(***)",
            VerifyChange::Remove => "Remove",
        })
    }
}

/// Повідомлення під заголовком.
pub struct Status {
    pub text: String,
    pub error: bool,
}

/// Форма пристрою.
struct Editor {
    /// Наявний пристрій; `None` — новий.
    id: Option<String>,
    /// Збережений пристрій, який редагується: поля, яких немає у формі (джерело, серійний
    /// номер, запасна адреса, канали), беруться з нього.
    base: Option<Device>,
    name: String,
    host: String,
    http_port: String,
    rtsp_port: String,
    user: String,
    password: String,
    /// Код перевірки (лише для пристроїв з Hik-Connect); порожній — без змін.
    verify: String,
    /// Видалити збережений код перевірки.
    verify_remove: bool,
    /// Пристрій з Hik-Connect: відкривати лише через ретранслятор.
    relay_only: bool,
    https: bool,
    insecure_tls: bool,
    errors: Vec<String>,
    /// Перевірка за адресою.
    check: Check,
    /// Перевірка через Hik-Connect.
    relay_check: Check,
}

impl Editor {
    /// Пристрій з Hik-Connect: у формі є код перевірки.
    fn hikconnect(&self) -> bool {
        self.base
            .as_ref()
            .is_some_and(|d| d.source == hikview_core::devices::Source::Hikconnect)
    }

    /// Що перевіряти кнопкою «Перевірити підключення»: за адресою (якщо вона є) і, для
    /// пристроїв з Hik-Connect, через ретранслятор з кодом з форми або збереженим.
    fn check_plan(&self, device: &Device) -> (bool, Option<RelayCheck>) {
        let relay = self.hikconnect().then(|| {
            let typed = self.verify.trim();
            let (code, stored_code) = if self.verify_remove {
                (None, None)
            } else if !typed.is_empty() {
                (Some(typed.to_owned()), None)
            } else {
                (None, self.id.clone())
            };
            RelayCheck {
                serial: device.serial.clone().unwrap_or_default(),
                code,
                stored_code,
            }
        });
        // «Завжди через Hik-Connect»: адресу не перевіряти, вона не використовується.
        let by_address =
            !device.relay_only && (!device.host.is_empty() || device.remote_host.is_some());
        (by_address, relay)
    }

    fn running(&self) -> bool {
        matches!(self.check, Check::Running(_)) || matches!(self.relay_check, Check::Running(_))
    }

    fn verify_change(&self) -> VerifyChange {
        if !self.hikconnect() {
            VerifyChange::Keep
        } else if self.verify_remove {
            VerifyChange::Remove
        } else if !self.verify.trim().is_empty() {
            VerifyChange::Set(self.verify.trim().to_owned())
        } else {
            VerifyChange::Keep
        }
    }
}

enum Check {
    Idle,
    Running(u64),
    Done(Result<String, String>),
}

/// Запит пароля перед відкриттям пристрою.
struct Prompt {
    id: String,
    reason: String,
    password: String,
    remember: bool,
}

pub struct Screen {
    /// Файл пристроїв; `None` — каталог налаштувань невідомий.
    pub path: Option<PathBuf>,
    pub list: DeviceList,
    /// Файл не прочитано: список лише для перегляду, щоб не перезаписати файл.
    broken: Option<String>,
    pub status: Option<Status>,
    editor: Option<Editor>,
    confirm_delete: Option<String>,
    prompt: Option<Prompt>,
    /// Вікно Hik-Connect, якщо відкрите.
    pub hikconnect: Option<HcWindow>,
    /// Ідентифікатор установки для нового акаунта Hik-Connect: один на весь час роботи.
    pub hc_feature_code: String,
    /// Пристрій, що зараз відкривається.
    pub opening: Option<String>,
    /// Модель і канали з останньої перевірки, за ідентифікатором.
    info: HashMap<String, String>,
    next_token: u64,
    /// Тема і графіка — для позначок у меню.
    pub menu: crate::menu::Choice,
}

impl Screen {
    /// Прочитати файл пристроїв (`path` — `None`, якщо каталог налаштувань невідомий).
    pub fn load(path: Option<PathBuf>) -> Self {
        let (list, broken) = match &path {
            None => (
                DeviceList::default(),
                Some(
                    tr(
                        "не знайдено каталог налаштувань (немає HOME чи APPDATA)",
                        "settings folder not found (no HOME or APPDATA)",
                    )
                    .into(),
                ),
            ),
            Some(p) => match devices::load(p) {
                Ok(l) => (l, None),
                Err(e) => (DeviceList::default(), Some(e.to_string())),
            },
        };
        Self {
            path,
            list,
            broken,
            status: None,
            editor: None,
            confirm_delete: None,
            prompt: None,
            hikconnect: None,
            hc_feature_code: hikview_hikconnect::new_feature_code(),
            opening: None,
            info: HashMap::new(),
            next_token: 0,
            menu: Default::default(),
        }
    }

    pub fn set_status(&mut self, text: impl Into<String>, error: bool) {
        self.status = Some(Status {
            text: text.into(),
            error,
        });
    }

    /// Чи можна змінювати список (файл прочитано і шлях відомий).
    fn writable(&self) -> bool {
        self.broken.is_none() && self.path.is_some()
    }

    /// Записати пристрій у список і файл; новому пристрою видається ідентифікатор.
    /// Повертає збережений пристрій. Якщо файл не записано, список не змінюється.
    pub fn store(&mut self, mut device: Device, is_new: bool) -> Result<Device, String> {
        let path = self.path.clone().ok_or(tr(
            "каталог налаштувань невідомий",
            "settings folder is unknown",
        ))?;
        if !self.writable() {
            return Err(tr(
                "файл пристроїв не прочитано, зміни не зберігаються",
                "the device file could not be read, changes are not saved",
            )
            .into());
        }
        let before = self.list.clone();
        if is_new {
            device.id = self.list.new_id();
        } else if self.list.get(&device.id).is_none() {
            return Err(tr(
                "пристрій уже видалено зі списку",
                "the device has already been removed from the list",
            )
            .into());
        }
        let result = self
            .list
            .upsert(device.clone())
            .and_then(|()| devices::save(&path, &self.list));
        match result {
            Ok(()) => Ok(self.list.get(&device.id).cloned().unwrap_or(device)),
            Err(e) => {
                self.list = before;
                Err(e.to_string())
            }
        }
    }

    /// Змінити список і записати файл; якщо файл не записано, список не змінюється.
    /// Файл не переписується, якщо список не змінився.
    pub fn update_list<R>(&mut self, f: impl FnOnce(&mut DeviceList) -> R) -> Result<R, String> {
        let path = self.path.clone().ok_or(tr(
            "каталог налаштувань невідомий",
            "settings folder is unknown",
        ))?;
        if !self.writable() {
            return Err(tr(
                "файл пристроїв не прочитано, зміни не зберігаються",
                "the device file could not be read, changes are not saved",
            )
            .into());
        }
        let before = self.list.clone();
        let result = f(&mut self.list);
        if self.list == before {
            return Ok(result);
        }
        if let Err(e) = self
            .list
            .check()
            .and_then(|()| devices::save(&path, &self.list))
        {
            self.list = before;
            return Err(e.to_string());
        }
        Ok(result)
    }

    /// Видалити пристрій зі списку і файлу.
    pub fn remove(&mut self, id: &str) -> Result<Device, String> {
        let path = self.path.clone().ok_or(tr(
            "каталог налаштувань невідомий",
            "settings folder is unknown",
        ))?;
        if !self.writable() {
            return Err(tr(
                "файл пристроїв не прочитано, зміни не зберігаються",
                "the device file could not be read, changes are not saved",
            )
            .into());
        }
        let before = self.list.clone();
        let removed = self.list.remove(id).ok_or(tr(
            "пристрою немає в списку",
            "the device is not in the list",
        ))?;
        if let Err(e) = devices::save(&path, &self.list) {
            self.list = before;
            return Err(e.to_string());
        }
        self.info.remove(id);
        Ok(removed)
    }

    /// Перечитати файл пристроїв (його могли змінити поза застосунком).
    pub fn reload(&mut self) {
        let fresh = Self::load(self.path.clone());
        self.list = fresh.list;
        self.broken = fresh.broken;
    }

    /// Форма збережена: закрити її.
    pub fn saved(&mut self) {
        self.editor = None;
    }

    /// Показати помилки збереження у формі.
    pub fn save_failed(&mut self, message: String) {
        if let Some(e) = &mut self.editor {
            e.errors = vec![message];
        }
    }

    /// Результат перевірки підключення.
    pub fn check_done(&mut self, token: u64, id: Option<&str>, result: Result<String, String>) {
        if let (Some(id), Ok(text)) = (id, &result) {
            self.info.insert(id.to_owned(), text.clone());
        }
        if let Some(e) = &mut self.editor
            && matches!(e.check, Check::Running(t) if t == token)
        {
            e.check = Check::Done(result);
        }
    }

    /// Результат перевірки через Hik-Connect.
    pub fn relay_check_done(&mut self, token: u64, result: Result<String, String>) {
        if let Some(e) = &mut self.editor
            && matches!(e.relay_check, Check::Running(t) if t == token)
        {
            e.relay_check = Check::Done(result);
        }
    }

    /// Запам'ятати опис пристрою після вдалого відкриття.
    pub fn set_info(&mut self, id: &str, text: String) {
        self.info.insert(id.to_owned(), text);
    }

    /// Попросити пароль перед відкриттям пристрою.
    pub fn ask_password(&mut self, id: &str, reason: impl Into<String>) {
        self.opening = None;
        self.prompt = Some(Prompt {
            id: id.to_owned(),
            reason: reason.into(),
            password: String::new(),
            remember: true,
        });
    }

    /// Намалювати екран; повертає дії користувача.
    pub fn draw(&mut self, ui: &mut egui::Ui) -> Vec<Action> {
        let mut actions = Vec::new();
        let busy = self.opening.is_some();
        egui::CentralPanel::default()
            .frame(
                egui::Frame::new()
                    .fill(ui.visuals().panel_fill)
                    .inner_margin(16.0),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.heading(tr("Пристрої", "Devices"));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if let Some(a) = crate::menu::menu_button(ui, self.menu) {
                            actions.push(Action::Menu(a));
                        }
                        ui.weak(format!(
                            "HikView {} ({}, {})",
                            hikview_core::version::VERSION,
                            hikview_core::version::COMMIT,
                            hikview_core::version::COMMIT_DATE
                        ));
                    });
                });
                ui.add_space(4.0);
                if let Some(b) = &self.broken {
                    ui.colored_label(
                        ui.visuals().error_fg_color,
                        trf!("Файл пристроїв не прочитано: {b}. Доки файл не виправлено, зміни не зберігаються.", "The device file could not be read: {b}. Until the file is fixed, changes are not saved."),
                    );
                }
                if let Some(s) = &self.status {
                    let color = if s.error {
                        ui.visuals().error_fg_color
                    } else {
                        ui.visuals().text_color()
                    };
                    ui.colored_label(color, &s.text);
                }
                if let Some(id) = &self.opening {
                    let name = self.list.get(id).map_or(id.as_str(), |d| d.name.as_str());
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(trf!("Підключення до «{name}»…", "Connecting to “{name}”…"));
                    });
                }
                ui.add_space(8.0);
                self.device_table(ui, busy, &mut actions);
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if crate::icons::button_enabled(
                        ui,
                        self.writable() && !busy,
                        crate::icons::ph::PLUS_CIRCLE,
                        crate::icons::Tone::Go,
                        tr("Додати пристрій: адреса, логін і пароль", "Add device: address, login and password"),
                        tr("Зараз недоступно: файл пристроїв не записується або йде підключення", "Not available now: the device file cannot be written or a connection is in progress"),
                    )
                    .clicked()
                    {
                        self.open_editor(None);
                    }
                    if crate::icons::button_enabled(
                        ui,
                        !busy,
                        crate::icons::ph::CLOUD_ARROW_DOWN,
                        crate::icons::Tone::Go,
                        tr("Додати пристрої з Hik-Connect", "Add devices from Hik-Connect"),
                        tr("Зачекайте: йде підключення", "Please wait: connecting"),
                    )
                    .clicked()
                        && self.hikconnect.is_none()
                    {
                        self.hikconnect = Some(HcWindow::new(&self.list, &self.hc_feature_code));
                    }
                });
                if let Some(p) = &self.path {
                    ui.add_space(12.0);
                    ui.small(trf!("Файл: {}", "File: {}", p.display()));
                }
            });
        let ctx = ui.ctx().clone();
        self.editor_window(&ctx, &mut actions);
        self.delete_window(&ctx, &mut actions);
        self.prompt_window(&ctx, &mut actions);
        if let Some(w) = &mut self.hikconnect {
            let mut open = true;
            let writable = self.broken.is_none() && self.path.is_some();
            let acts = w.draw(&ctx, &self.list, writable, &mut open);
            actions.extend(acts.into_iter().map(Action::HikConnect));
            if !open {
                self.hikconnect = None;
            }
        }
        actions
    }

    fn device_table(&mut self, ui: &mut egui::Ui, busy: bool, actions: &mut Vec<Action>) {
        if self.list.devices.is_empty() {
            ui.label(tr(
                "Пристроїв ще немає. Додайте реєстратор: адреса, логін і пароль.",
                "No devices yet. Add a recorder: address, login and password.",
            ));
            return;
        }
        let mut edit = None;
        egui::ScrollArea::vertical()
            .max_height((ui.available_height() - 80.0).max(120.0))
            .show(ui, |ui| {
                egui::Grid::new("devices")
                    .num_columns(5)
                    .striped(true)
                    .spacing([16.0, 8.0])
                    .show(ui, |ui| {
                        ui.strong(tr("Назва", "Name"));
                        ui.strong(tr("Адреса", "Address"));
                        ui.strong(tr("Логін", "User name"));
                        ui.strong(tr("Пристрій", "Device"));
                        ui.label("");
                        ui.end_row();
                        for d in &self.list.devices {
                            let name = ui.add(
                                egui::Label::new(egui::RichText::new(&d.name).strong())
                                    .sense(egui::Sense::click()),
                            );
                            if name.double_clicked() && !busy {
                                actions.push(Action::Open(d.id.clone()));
                            }
                            ui.label(address(d));
                            ui.label(&d.user);
                            ui.label(self.info.get(&d.id).map_or("—", String::as_str));
                            ui.horizontal(|ui| {
                                if crate::icons::button_enabled(
                                    ui,
                                    !busy,
                                    crate::icons::ph::PLAY,
                                    crate::icons::Tone::Go,
                                    tr("Відкрити: камери пристрою (подвійний клік по назві)", "Open: the device’s cameras (double-click the name)"),
                                    tr("Зачекайте: йде підключення", "Please wait: connecting"),
                                )
                                .clicked()
                                {
                                    actions.push(Action::Open(d.id.clone()));
                                }
                                let writable = self.broken.is_none() && self.path.is_some();
                                if crate::icons::button_enabled(
                                    ui,
                                    writable && !busy,
                                    crate::icons::ph::PENCIL_SIMPLE,
                                    crate::icons::Tone::Nav,
                                    tr("Змінити пристрій", "Edit device"),
                                    tr("Зараз недоступно: файл пристроїв не записується або йде підключення", "Not available now: the device file cannot be written or a connection is in progress"),
                                )
                                .clicked()
                                {
                                    edit = Some(d.id.clone());
                                }
                                if crate::icons::button_enabled(
                                    ui,
                                    writable && !busy,
                                    crate::icons::ph::TRASH,
                                    crate::icons::Tone::Danger,
                                    tr("Видалити пристрій", "Remove device"),
                                    tr("Зараз недоступно: файл пристроїв не записується або йде підключення", "Not available now: the device file cannot be written or a connection is in progress"),
                                )
                                .clicked()
                                {
                                    self.confirm_delete = Some(d.id.clone());
                                }
                            });
                            ui.end_row();
                        }
                    });
            });
        if let Some(id) = edit {
            self.open_editor(Some(&id));
        }
    }

    fn open_editor(&mut self, id: Option<&str>) {
        let d = id.and_then(|id| self.list.get(id)).cloned();
        self.editor = Some(match d {
            Some(d) => Editor {
                id: Some(d.id.clone()),
                base: Some(d.clone()),
                name: d.name,
                host: d.host,
                http_port: d.http_port.map(|p| p.to_string()).unwrap_or_default(),
                rtsp_port: d.rtsp_port.to_string(),
                user: d.user,
                password: String::new(),
                verify: String::new(),
                verify_remove: false,
                relay_only: d.relay_only,
                https: d.https,
                insecure_tls: d.insecure_tls,
                errors: Vec::new(),
                check: Check::Idle,
                relay_check: Check::Idle,
            },
            None => Editor {
                id: None,
                base: None,
                name: String::new(),
                host: String::new(),
                http_port: String::new(),
                rtsp_port: DEFAULT_RTSP_PORT.to_string(),
                user: "admin".into(),
                password: String::new(),
                verify: String::new(),
                verify_remove: false,
                relay_only: false,
                https: false,
                insecure_tls: false,
                errors: Vec::new(),
                check: Check::Idle,
                relay_check: Check::Idle,
            },
        });
    }

    fn editor_window(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let account = self.list.hikconnect.as_ref().map(|a| a.account.clone());
        let Some(e) = &mut self.editor else { return };
        let hc = e.hikconnect();
        let title = match (&e.id, hc) {
            (Some(_), true) => tr("Змінити пристрій Hik-Connect", "Edit Hik-Connect device"),
            (Some(_), false) => tr("Змінити пристрій", "Edit device"),
            (None, _) => tr("Новий пристрій", "New device"),
        };
        let mut close = false;
        egui::Window::new(title)
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                egui::Grid::new("device_form")
                    .num_columns(2)
                    .spacing([12.0, 8.0])
                    .show(ui, |ui| {
                        let field =
                            |ui: &mut egui::Ui, label: &str, value: &mut String, hint: &str| {
                                ui.label(label);
                                ui.add(
                                    egui::TextEdit::singleline(value)
                                        .hint_text(hint)
                                        .desired_width(260.0),
                                );
                                ui.end_row();
                            };
                        if hc {
                            let base = e.base.as_ref();
                            ui.label("Hik-Connect");
                            ui.label(trf!(
                                "акаунт {}, пристрій {}",
                                "account {}, device {}",
                                account.as_deref().unwrap_or(tr("не додано", "not added")),
                                hikview_hikconnect::mask_tail(
                                    base.and_then(|d| d.serial.as_deref()).unwrap_or(""),
                                    4
                                )
                            ));
                            ui.end_row();
                        }
                        field(ui, tr("Назва", "Name"), &mut e.name, tr("Офіс", "Office"));
                        if hc {
                            field(
                                ui,
                                tr("Адреса в мережі", "Local address"),
                                &mut e.host,
                                tr(
                                    "необов'язково: IP у локальній мережі",
                                    "optional: IP on the local network",
                                ),
                            );
                            if let Some(r) = e.base.as_ref().and_then(|d| d.remote_host.as_ref()) {
                                ui.label(tr("Зовнішня адреса", "External address"));
                                ui.label(trf!(
                                    "{r} (з Hik-Connect, запасна)",
                                    "{r} (from Hik-Connect, fallback)"
                                ));
                                ui.end_row();
                            }
                        } else {
                            field(
                                ui,
                                tr("Адреса", "Address"),
                                &mut e.host,
                                tr(
                                    "IP або ім'я, без http://",
                                    "IP or host name, without http://",
                                ),
                            );
                        }
                        field(ui, tr("Логін", "User name"), &mut e.user, "admin");
                        ui.label(tr("Пароль", "Password"));
                        let hint = if e.id.is_some() {
                            tr("не змінювати", "unchanged")
                        } else {
                            ""
                        };
                        ui.add(
                            egui::TextEdit::singleline(&mut e.password)
                                .password(true)
                                .hint_text(hint)
                                .desired_width(260.0),
                        );
                        ui.end_row();
                        if e.hikconnect() {
                            ui.label(tr("Код перевірки", "Verification code"));
                            ui.add_enabled(
                                !e.verify_remove,
                                egui::TextEdit::singleline(&mut e.verify)
                                    .password(true)
                                    .hint_text(tr("не змінювати", "unchanged"))
                                    .desired_width(260.0),
                            )
                            .on_hover_text(tr(
                                "Код перевірки пристрою (шифрування відео) з наклейки або \
                                 налаштувань Hik-Connect. Потрібен для відео через Hik-Connect.",
                                "The device verification code (video encryption) from its label or \
                                 Hik-Connect settings. Needed for video through Hik-Connect.",
                            ));
                            ui.end_row();
                            ui.label("");
                            ui.checkbox(
                                &mut e.verify_remove,
                                tr(
                                    "Видалити збережений код перевірки",
                                    "Remove the saved verification code",
                                ),
                            );
                            ui.end_row();
                            ui.label("");
                            ui.checkbox(
                                &mut e.relay_only,
                                tr("Завжди через Hik-Connect", "Always through Hik-Connect"),
                            )
                            .on_hover_text(tr(
                                "Не пробувати адресу: реєстратор за NAT. Без позначки \
                                     спершу пробується адреса, а якщо вона не відповідає — \
                                     Hik-Connect.",
                                "Do not try the address: the recorder is behind NAT. Without this, \
                                     the address is tried first, and if it does not answer — \
                                     Hik-Connect.",
                            ));
                            ui.end_row();
                        }
                        field(ui, tr("Порт RTSP", "RTSP port"), &mut e.rtsp_port, "554");
                        field(
                            ui,
                            tr("Порт HTTP", "HTTP port"),
                            &mut e.http_port,
                            tr("80 або 443 з HTTPS", "80, or 443 with HTTPS"),
                        );
                        ui.label("");
                        ui.checkbox(&mut e.https, tr("HTTPS для ISAPI", "HTTPS for ISAPI"));
                        ui.end_row();
                        ui.label("");
                        ui.add_enabled(
                            e.https,
                            egui::Checkbox::new(
                                &mut e.insecure_tls,
                                tr(
                                    "Не перевіряти сертифікат (самопідписаний)",
                                    "Do not verify the certificate (self-signed)",
                                ),
                            ),
                        );
                        ui.end_row();
                    });
                if !e.https {
                    e.insecure_tls = false;
                }
                for err in &e.errors {
                    ui.colored_label(ui.visuals().error_fg_color, err);
                }
                // Результати перевірок: для пристрою з Hik-Connect — окремо за адресою і
                // через Hik-Connect.
                let rows: [(&str, &Check); 2] = if hc {
                    [
                        (tr("За адресою", "By address"), &e.check),
                        (
                            tr("Через Hik-Connect", "Through Hik-Connect"),
                            &e.relay_check,
                        ),
                    ]
                } else {
                    [("", &e.check), ("", &Check::Idle)]
                };
                for (label, check) in rows {
                    let prefix = if label.is_empty() {
                        String::new()
                    } else {
                        format!("{label}: ")
                    };
                    match check {
                        Check::Idle => {}
                        Check::Running(_) => {
                            ui.horizontal(|ui| {
                                ui.spinner();
                                ui.label(trf!("{prefix}перевірка…", "{prefix}checking…"));
                            });
                        }
                        Check::Done(Ok(t)) if label.is_empty() => {
                            ui.label(trf!("Підключено: {t}", "Connected: {t}"));
                        }
                        Check::Done(Ok(t)) => {
                            ui.label(format!("{prefix}{t}"));
                        }
                        Check::Done(Err(t)) => {
                            ui.colored_label(
                                ui.visuals().error_fg_color,
                                trf!("{prefix}не вдалося: {t}", "{prefix}failed: {t}"),
                            );
                        }
                    }
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let running = e.running();
                    if crate::icons::button_enabled(
                        ui,
                        !running,
                        crate::icons::ph::PLUGS_CONNECTED,
                        crate::icons::Tone::Nav,
                        tr("Перевірити підключення", "Test connection"),
                        tr("Перевірка вже йде", "A check is already running"),
                    )
                    .clicked()
                    {
                        match e.device() {
                            Ok(device) => {
                                self.next_token += 1;
                                e.errors.clear();
                                let (by_address, relay) = e.check_plan(&device);
                                let token = self.next_token;
                                e.check = if by_address {
                                    Check::Running(token)
                                } else if device.relay_only {
                                    Check::Done(Ok(tr(
                                        "не перевіряється: «Завжди через Hik-Connect»",
                                        "not checked: “Always through Hik-Connect”",
                                    )
                                    .into()))
                                } else {
                                    Check::Done(Err(tr(
                                        "адреси немає, перевіряється лише Hik-Connect",
                                        "no address, only Hik-Connect is checked",
                                    )
                                    .into()))
                                };
                                e.relay_check = if relay.is_some() {
                                    Check::Running(token)
                                } else {
                                    Check::Idle
                                };
                                let stored =
                                    e.id.as_deref()
                                        .and_then(|id| self.list.get(id))
                                        .filter(|d| same_target(d, &device))
                                        .map(|d| d.id.clone());
                                actions.push(Action::Check {
                                    device,
                                    password: (!e.password.is_empty()).then(|| e.password.clone()),
                                    stored,
                                    by_address,
                                    relay,
                                    token,
                                });
                            }
                            Err(errors) => e.errors = errors,
                        }
                    }
                    if crate::icons::button(
                        ui,
                        crate::icons::ph::FLOPPY_DISK,
                        crate::icons::Tone::Go,
                        tr("Зберегти", "Save"),
                    )
                    .clicked()
                    {
                        match e.device() {
                            Ok(device) => {
                                e.errors.clear();
                                actions.push(Action::Save {
                                    device,
                                    is_new: e.id.is_none(),
                                    password: (!e.password.is_empty()).then(|| e.password.clone()),
                                    verify: e.verify_change(),
                                });
                            }
                            Err(errors) => e.errors = errors,
                        }
                    }
                    if crate::icons::button(
                        ui,
                        crate::icons::ph::X,
                        crate::icons::Tone::Nav,
                        tr("Скасувати", "Cancel"),
                    )
                    .clicked()
                    {
                        close = true;
                    }
                });
            });
        if close {
            self.editor = None;
        }
    }

    fn delete_window(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let Some(id) = self.confirm_delete.clone() else {
            return;
        };
        let name = self.list.get(&id).map_or(id.clone(), |d| d.name.clone());
        let mut close = false;
        egui::Window::new(tr("Видалити пристрій", "Remove device"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(trf!(
                    "Видалити «{name}» зі списку? Його пароль і код перевірки теж буде видалено \
                     зі сховища паролів.", "Remove “{name}” from the list? Its password and verification code will also be removed \
                     from the password store."
                ));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if crate::icons::button(
                        ui,
                        crate::icons::ph::TRASH,
                        crate::icons::Tone::Danger,
                        tr("Видалити", "Remove"),
                    )
                    .clicked()
                    {
                        actions.push(Action::Delete(id.clone()));
                        close = true;
                    }
                    if crate::icons::button(
                        ui,
                        crate::icons::ph::X,
                        crate::icons::Tone::Nav,
                        tr("Скасувати", "Cancel"),
                    )
                    .clicked()
                    {
                        close = true;
                    }
                });
            });
        if close {
            self.confirm_delete = None;
        }
    }

    fn prompt_window(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let Some(p) = &mut self.prompt else { return };
        let name = self
            .list
            .get(&p.id)
            .map_or(p.id.clone(), |d| d.name.clone());
        let mut close = false;
        egui::Window::new(trf!("Пароль для «{name}»", "Password for “{name}”"))
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                if !p.reason.is_empty() {
                    ui.label(&p.reason);
                }
                let edit = ui.add(
                    egui::TextEdit::singleline(&mut p.password)
                        .password(true)
                        .desired_width(260.0),
                );
                ui.checkbox(
                    &mut p.remember,
                    tr("Зберегти в сховищі паролів", "Save in the password store"),
                );
                let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let ok = crate::icons::button_enabled(
                        ui,
                        !p.password.is_empty(),
                        crate::icons::ph::SIGN_IN,
                        crate::icons::Tone::Go,
                        tr("Підключитися (Enter)", "Connect (Enter)"),
                        tr("Введіть пароль", "Enter the password"),
                    )
                    .clicked();
                    if (ok || enter) && !p.password.is_empty() {
                        actions.push(Action::Password {
                            id: p.id.clone(),
                            password: std::mem::take(&mut p.password),
                            remember: p.remember,
                        });
                        close = true;
                    }
                    if crate::icons::button(
                        ui,
                        crate::icons::ph::X,
                        crate::icons::Tone::Nav,
                        tr("Скасувати", "Cancel"),
                    )
                    .clicked()
                    {
                        close = true;
                    }
                });
            });
        if close {
            self.prompt = None;
        }
    }
}

impl Editor {
    /// Пристрій з полів форми; помилки — зрозумілими рядками.
    fn device(&self) -> Result<Device, Vec<String>> {
        let mut errors = Vec::new();
        let port = |text: &str, name: &str, errors: &mut Vec<String>| -> Option<u16> {
            let t = text.trim();
            if t.is_empty() {
                return None;
            }
            match t.parse::<u16>() {
                Ok(p) if p > 0 => Some(p),
                _ => {
                    errors.push(trf!(
                        "{name}: число від 1 до 65535",
                        "{name}: a number from 1 to 65535"
                    ));
                    None
                }
            }
        };
        let http_port = port(&self.http_port, tr("порт HTTP", "HTTP port"), &mut errors);
        let rtsp_port = port(&self.rtsp_port, tr("порт RTSP", "RTSP port"), &mut errors)
            .unwrap_or(DEFAULT_RTSP_PORT);
        // Новий пристрій отримає ідентифікатор під час збереження; тут — лише для перевірки
        // полів (`is_new` в `Action::Save` вирішує, що це новий пристрій).
        let mut d = match &self.base {
            Some(base) => {
                let mut d = base.clone();
                d.name = self.name.trim().to_owned();
                d.host = self.host.trim().to_owned();
                // Інша основна адреса — інший пристрій: запасна адреса старого сюди не
                // переноситься, щоб пароль не пішов на чужий хост. Пристрій з Hik-Connect без
                // адреси в мережі (до чи після зміни) лишає запасну, отриману з хмари.
                if !d.host.is_empty()
                    && !base.host.is_empty()
                    && !d.host.eq_ignore_ascii_case(&base.host)
                {
                    d.remote_host = None;
                    d.remote_http_port = None;
                    d.remote_rtsp_port = None;
                }
                d.user = self.user.trim().to_owned();
                d
            }
            None => Device::new(
                self.id.clone().unwrap_or_else(|| "d1".into()),
                self.name.trim(),
                self.host.trim(),
                self.user.trim(),
            ),
        };
        d.http_port = http_port;
        d.rtsp_port = rtsp_port;
        d.relay_only = self.hikconnect() && self.relay_only;
        d.https = self.https;
        d.insecure_tls = self.https && self.insecure_tls;
        errors.extend(d.check().into_iter().map(|e| e.message));
        if errors.is_empty() {
            Ok(d)
        } else {
            Err(errors)
        }
    }
}

/// Чи вказує форма на той самий реєстратор і обліковий запис, що й збережений пристрій.
fn same_target(a: &Device, b: &Device) -> bool {
    a.host.eq_ignore_ascii_case(&b.host)
        && a.isapi_port() == b.isapi_port()
        && a.rtsp_port == b.rtsp_port
        && a.user == b.user
        && a.https == b.https
}

/// Адреса для списку: хост і порт RTSP, якщо він не стандартний; запасна адреса.
fn address(d: &Device) -> String {
    let mut s = if d.rtsp_port == DEFAULT_RTSP_PORT {
        d.host.clone()
    } else {
        format!("{} (RTSP {})", d.host, d.rtsp_port)
    };
    if let Some(r) = &d.remote_host {
        s.push_str(&trf!(", запасна {r}", ", fallback {r}"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor() -> Editor {
        Editor {
            id: None,
            base: None,
            name: " Офіс ".into(),
            host: "10.0.0.2".into(),
            http_port: String::new(),
            rtsp_port: "554".into(),
            user: "admin".into(),
            password: "p".into(),
            verify: String::new(),
            verify_remove: false,
            relay_only: false,
            https: false,
            insecure_tls: true,
            errors: Vec::new(),
            check: Check::Idle,
            relay_check: Check::Idle,
        }
    }

    #[test]
    fn editing_keeps_fields_not_in_form() {
        let mut base = Device::new("d4", "Склад", "10.0.0.9", "admin");
        base.source = hikview_core::devices::Source::Hikconnect;
        base.serial = Some("SN0001".into());
        base.remote_host = Some("203.0.113.5".into());
        base.remote_rtsp_port = Some(10554);
        base.channels = vec![hikview_core::devices::ChannelPref {
            number: 2,
            name: Some("Двір".into()),
            hidden: false,
        }];
        let mut e = editor();
        e.id = Some("d4".into());
        e.base = Some(base.clone());
        // Основна адреса та сама: запасна лишається.
        e.host = base.host.clone();
        let d = e.device().unwrap();
        assert_eq!(d.name, "Офіс");
        assert_eq!(d.source, base.source);
        assert_eq!(d.serial, base.serial);
        assert_eq!(d.remote_host, base.remote_host);
        assert_eq!(d.remote_rtsp_port, Some(10554));
        assert_eq!(d.channels, base.channels);
        // Інша основна адреса: запасну старого пристрою прибрано.
        e.host = "10.0.0.2".into();
        let d = e.device().unwrap();
        assert_eq!(d.host, "10.0.0.2");
        assert_eq!((d.remote_host, d.remote_rtsp_port), (None, None));
        assert_eq!(d.serial, base.serial);
    }

    #[test]
    fn check_plan_for_hikconnect_and_local_devices() {
        let mut e = editor();
        let d = e.device().unwrap();
        // Пристрій вручну: лише за адресою.
        assert_eq!(e.check_plan(&d), (true, None));
        let mut base = Device::new("d4", "Склад", "10.0.0.9", "admin");
        base.source = hikview_core::devices::Source::Hikconnect;
        base.serial = Some("SN0001".into());
        base.remote_host = Some("203.0.113.5".into());
        e.base = Some(base);
        e.id = Some("d4".into());
        e.host = String::new();
        let d = e.device().unwrap();
        // Без адреси в мережі запасна адреса з хмари лишається і перевіряється.
        assert_eq!(d.remote_host.as_deref(), Some("203.0.113.5"));
        let (by_address, relay) = e.check_plan(&d);
        assert!(by_address);
        assert_eq!(
            relay,
            Some(RelayCheck {
                serial: "SN0001".into(),
                code: None,
                stored_code: Some("d4".into()),
            })
        );
        // «Завжди через Hik-Connect» — лише ретранслятор.
        e.relay_only = true;
        let d = e.device().unwrap();
        assert!(d.relay_only);
        assert!(!e.check_plan(&d).0);
        e.relay_only = false;
        // Код з форми перевіряється до збереження; «видалити код» — перевірка без коду.
        e.verify = " ABCDEF ".into();
        e.host = "10.0.0.9".into();
        let d = e.device().unwrap();
        // Збережений без адреси, тепер з адресою: запасна з хмари не губиться.
        let mut saved = e.base.clone().unwrap();
        saved.host = String::new();
        e.base = Some(saved);
        let d2 = e.device().unwrap();
        assert_eq!(d2.remote_host.as_deref(), Some("203.0.113.5"));
        // Без жодної адреси — лише Hik-Connect.
        let mut bare = d2.clone();
        bare.host = String::new();
        bare.remote_host = None;
        assert!(!e.check_plan(&bare).0);
        let (by_address, relay) = e.check_plan(&d);
        assert!(by_address);
        let relay = relay.unwrap();
        assert_eq!(relay.code.as_deref(), Some("ABCDEF"));
        assert!(!format!("{relay:?}").contains("ABCDEF"));
        e.verify_remove = true;
        let relay = e.check_plan(&d).1.unwrap();
        assert_eq!((relay.code, relay.stored_code), (None, None));
    }

    #[test]
    fn verify_code_only_for_hikconnect_devices() {
        let mut e = editor();
        e.verify = "ABCDEF".into();
        // Пристрій, доданий вручну: поля коду немає, код не змінюється.
        assert_eq!(e.verify_change(), VerifyChange::Keep);
        let mut base = Device::new("d4", "Склад", "10.0.0.9", "admin");
        base.source = hikview_core::devices::Source::Hikconnect;
        e.base = Some(base);
        e.id = Some("d4".into());
        assert_eq!(e.verify_change(), VerifyChange::Set("ABCDEF".into()));
        assert_eq!(format!("{:?}", e.verify_change()), "Set(***)");
        e.verify = "  ".into();
        assert_eq!(e.verify_change(), VerifyChange::Keep);
        e.verify = "ABCDEF".into();
        e.verify_remove = true;
        assert_eq!(e.verify_change(), VerifyChange::Remove);
    }

    #[test]
    fn form_builds_device_or_explains_errors() {
        let d = editor().device().unwrap();
        assert_eq!(d.name, "Офіс");
        assert_eq!(d.http_port, None);
        // Без HTTPS прапорець сертифіката ігнорується.
        assert!(!d.insecure_tls);
        let mut bad = editor();
        bad.rtsp_port = "0".into();
        bad.http_port = "abc".into();
        bad.host = "http://x".into();
        let errors = bad.device().unwrap_err();
        assert_eq!(errors.len(), 3, "{errors:?}");
    }

    #[test]
    fn store_assigns_ids_and_keeps_list_on_write_error() {
        let dir = std::env::temp_dir().join(format!("hikview-ui-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut s = Screen::load(Some(dir.join("devices.toml")));
        let a = s.store(editor().device().unwrap(), true).unwrap();
        let b = s.store(editor().device().unwrap(), true).unwrap();
        assert_eq!((a.id.as_str(), b.id.as_str()), ("d1", "d2"));
        let mut changed = a.clone();
        changed.name = "Нова".into();
        s.store(changed, false).unwrap();
        assert_eq!(s.list.devices.len(), 2);
        // Новий пристрій не перезаписує наявний, навіть з тим самим тимчасовим id.
        let mut same = editor().device().unwrap();
        same.id = "d1".into();
        assert_eq!(s.store(same, true).unwrap().id, "d3");
        s.remove("d3").unwrap();
        // Змінений пристрій, якого вже немає у списку, не додається.
        let mut gone = a.clone();
        gone.id = "d9".into();
        assert!(s.store(gone, false).is_err());
        assert_eq!(Screen::load(s.path.clone()).list, s.list);
        assert_eq!(s.remove("d1").unwrap().name, "Нова");
        assert_eq!(Screen::load(s.path.clone()).list.devices.len(), 1);
        // Шлях, куди не записати: каталог замість файлу.
        let mut s2 = Screen::load(Some(dir.clone()));
        assert!(s2.broken.is_some());
        assert!(s2.store(editor().device().unwrap(), true).is_err());
        assert!(s2.list.devices.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn update_list_saves_only_valid_changes() {
        let dir = std::env::temp_dir().join(format!("hikview-ui-upd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("devices.toml");
        let mut s = Screen::load(Some(path.clone()));
        // Без змін файл не створюється.
        s.update_list(|_| ()).unwrap();
        assert!(!path.exists());
        let account = devices::HikConnectAccount {
            account: "user@example.com".into(),
            api: Some("https://api.example.com".into()),
            feature_code: "0123456789abcdef0123456789abcdef".into(),
        };
        s.update_list(|l| l.hikconnect = Some(account.clone()))
            .unwrap();
        assert_eq!(
            Screen::load(Some(path.clone())).list.hikconnect,
            Some(account.clone())
        );
        // Неправильний акаунт не записується, список лишається як був.
        let mut bad = account.clone();
        bad.feature_code = "x".into();
        assert!(s.update_list(|l| l.hikconnect = Some(bad)).is_err());
        assert_eq!(s.list.hikconnect, Some(account));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn broken_file_is_read_only() {
        let dir = std::env::temp_dir().join(format!("hikview-ui-broken-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("devices.toml");
        std::fs::write(&path, "[[device]]\nid = \n").unwrap();
        let mut s = Screen::load(Some(path.clone()));
        assert!(s.broken.is_some());
        assert!(s.store(editor().device().unwrap(), true).is_err());
        // Пошкоджений файл не перезаписано.
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[[device]]\nid = \n"
        );
        // Після виправлення файлу поза застосунком список знову можна змінювати.
        std::fs::write(&path, "version = 1\n").unwrap();
        s.reload();
        assert!(s.store(editor().device().unwrap(), true).is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn stored_password_only_for_same_target() {
        let a = editor().device().unwrap();
        let mut b = a.clone();
        assert!(same_target(&a, &b));
        b.name = "інша назва".into();
        assert!(same_target(&a, &b));
        b.host = "10.0.0.3".into();
        assert!(!same_target(&a, &b));
        let mut c = a.clone();
        c.user = "viewer".into();
        assert!(!same_target(&a, &c));
    }
}
