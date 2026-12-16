//! Екран пристроїв (Фаза 8.3): список, додавання, зміна, видалення, перевірка підключення.
//!
//! Екран лише малює і збирає дії ([`Action`]); мережа і сховище паролів працюють у
//! фонових потоках `main.rs`, а результати повертаються сюди методами `*_done`.

use std::collections::HashMap;
use std::path::PathBuf;

use hikview_core::devices::{self, DEFAULT_RTSP_PORT, Device, DeviceList};

use crate::hikconnect_ui::{HcAction, HcWindow};

/// Дія користувача на екрані пристроїв.
pub enum Action {
    /// Відкрити перегляд пристрою.
    Open(String),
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
    https: bool,
    insecure_tls: bool,
    errors: Vec<String>,
    check: Check,
}

impl Editor {
    /// Пристрій з Hik-Connect: у формі є код перевірки.
    fn hikconnect(&self) -> bool {
        self.base
            .as_ref()
            .is_some_and(|d| d.source == hikview_core::devices::Source::Hikconnect)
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
}

impl Screen {
    /// Прочитати файл пристроїв (`path` — `None`, якщо каталог налаштувань невідомий).
    pub fn load(path: Option<PathBuf>) -> Self {
        let (list, broken) = match &path {
            None => (
                DeviceList::default(),
                Some("не знайдено каталог налаштувань (немає HOME чи APPDATA)".into()),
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
        let path = self.path.clone().ok_or("каталог налаштувань невідомий")?;
        if !self.writable() {
            return Err("файл пристроїв не прочитано, зміни не зберігаються".into());
        }
        let before = self.list.clone();
        if is_new {
            device.id = self.list.new_id();
        } else if self.list.get(&device.id).is_none() {
            return Err("пристрій уже видалено зі списку".into());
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
        let path = self.path.clone().ok_or("каталог налаштувань невідомий")?;
        if !self.writable() {
            return Err("файл пристроїв не прочитано, зміни не зберігаються".into());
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
        let path = self.path.clone().ok_or("каталог налаштувань невідомий")?;
        if !self.writable() {
            return Err("файл пристроїв не прочитано, зміни не зберігаються".into());
        }
        let before = self.list.clone();
        let removed = self.list.remove(id).ok_or("пристрою немає в списку")?;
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
                ui.heading("Пристрої");
                ui.add_space(4.0);
                if let Some(b) = &self.broken {
                    ui.colored_label(
                        ui.visuals().error_fg_color,
                        format!("Файл пристроїв не прочитано: {b}. Доки файл не виправлено, зміни не зберігаються."),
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
                        ui.label(format!("Підключення до «{name}»…"));
                    });
                }
                ui.add_space(8.0);
                self.device_table(ui, busy, &mut actions);
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui
                        .add_enabled(self.writable() && !busy, egui::Button::new("Додати пристрій"))
                        .clicked()
                    {
                        self.open_editor(None);
                    }
                    if ui
                        .add_enabled(!busy, egui::Button::new("Додати з Hik-Connect"))
                        .clicked()
                        && self.hikconnect.is_none()
                    {
                        self.hikconnect = Some(HcWindow::new(&self.list, &self.hc_feature_code));
                    }
                });
                if let Some(p) = &self.path {
                    ui.add_space(12.0);
                    ui.small(format!("Файл: {}", p.display()));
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
            ui.label("Пристроїв ще немає. Додайте реєстратор: адреса, логін і пароль.");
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
                        ui.strong("Назва");
                        ui.strong("Адреса");
                        ui.strong("Логін");
                        ui.strong("Пристрій");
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
                                if ui
                                    .add_enabled(!busy, egui::Button::new("Відкрити"))
                                    .clicked()
                                {
                                    actions.push(Action::Open(d.id.clone()));
                                }
                                let writable = self.broken.is_none() && self.path.is_some();
                                if ui
                                    .add_enabled(writable && !busy, egui::Button::new("Змінити"))
                                    .clicked()
                                {
                                    edit = Some(d.id.clone());
                                }
                                if ui
                                    .add_enabled(writable && !busy, egui::Button::new("Видалити"))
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
                https: d.https,
                insecure_tls: d.insecure_tls,
                errors: Vec::new(),
                check: Check::Idle,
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
                https: false,
                insecure_tls: false,
                errors: Vec::new(),
                check: Check::Idle,
            },
        });
    }

    fn editor_window(&mut self, ctx: &egui::Context, actions: &mut Vec<Action>) {
        let Some(e) = &mut self.editor else { return };
        let title = match &e.id {
            Some(_) => "Змінити пристрій",
            None => "Новий пристрій",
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
                        field(ui, "Назва", &mut e.name, "Офіс");
                        field(ui, "Адреса", &mut e.host, "IP або ім'я, без http://");
                        field(ui, "Логін", &mut e.user, "admin");
                        ui.label("Пароль");
                        let hint = if e.id.is_some() {
                            "не змінювати"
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
                            ui.label("Код перевірки");
                            ui.add_enabled(
                                !e.verify_remove,
                                egui::TextEdit::singleline(&mut e.verify)
                                    .password(true)
                                    .hint_text("не змінювати")
                                    .desired_width(260.0),
                            )
                            .on_hover_text(
                                "Код перевірки пристрою (шифрування відео) з наклейки або \
                                 налаштувань Hik-Connect. Потрібен для відео через Hik-Connect.",
                            );
                            ui.end_row();
                            ui.label("");
                            ui.checkbox(&mut e.verify_remove, "Видалити збережений код перевірки");
                            ui.end_row();
                        }
                        field(ui, "Порт RTSP", &mut e.rtsp_port, "554");
                        field(ui, "Порт HTTP", &mut e.http_port, "80 або 443 з HTTPS");
                        ui.label("");
                        ui.checkbox(&mut e.https, "HTTPS для ISAPI");
                        ui.end_row();
                        ui.label("");
                        ui.add_enabled(
                            e.https,
                            egui::Checkbox::new(
                                &mut e.insecure_tls,
                                "Не перевіряти сертифікат (самопідписаний)",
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
                match &e.check {
                    Check::Idle => {}
                    Check::Running(_) => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Перевірка підключення…");
                        });
                    }
                    Check::Done(Ok(t)) => {
                        ui.label(format!("Підключено: {t}"));
                    }
                    Check::Done(Err(t)) => {
                        ui.colored_label(ui.visuals().error_fg_color, format!("Не вдалося: {t}"));
                    }
                }
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let running = matches!(e.check, Check::Running(_));
                    if ui
                        .add_enabled(!running, egui::Button::new("Перевірити підключення"))
                        .clicked()
                    {
                        match e.device() {
                            Ok(device) => {
                                self.next_token += 1;
                                e.errors.clear();
                                e.check = Check::Running(self.next_token);
                                let stored =
                                    e.id.as_deref()
                                        .and_then(|id| self.list.get(id))
                                        .filter(|d| same_target(d, &device))
                                        .map(|d| d.id.clone());
                                actions.push(Action::Check {
                                    device,
                                    password: (!e.password.is_empty()).then(|| e.password.clone()),
                                    stored,
                                    token: self.next_token,
                                });
                            }
                            Err(errors) => e.errors = errors,
                        }
                    }
                    if ui.button("Зберегти").clicked() {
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
                    if ui.button("Скасувати").clicked() {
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
        egui::Window::new("Видалити пристрій")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.label(format!(
                    "Видалити «{name}» зі списку? Його пароль і код перевірки теж буде видалено \
                     зі сховища паролів."
                ));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    if ui.button("Видалити").clicked() {
                        actions.push(Action::Delete(id.clone()));
                        close = true;
                    }
                    if ui.button("Скасувати").clicked() {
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
        egui::Window::new(format!("Пароль для «{name}»"))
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
                ui.checkbox(&mut p.remember, "Зберегти в сховищі паролів");
                let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.add_space(8.0);
                ui.horizontal(|ui| {
                    let ok = ui
                        .add_enabled(!p.password.is_empty(), egui::Button::new("Підключитися"))
                        .clicked();
                    if (ok || enter) && !p.password.is_empty() {
                        actions.push(Action::Password {
                            id: p.id.clone(),
                            password: std::mem::take(&mut p.password),
                            remember: p.remember,
                        });
                        close = true;
                    }
                    if ui.button("Скасувати").clicked() {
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
                    errors.push(format!("{name}: число від 1 до 65535"));
                    None
                }
            }
        };
        let http_port = port(&self.http_port, "порт HTTP", &mut errors);
        let rtsp_port =
            port(&self.rtsp_port, "порт RTSP", &mut errors).unwrap_or(DEFAULT_RTSP_PORT);
        // Новий пристрій отримає ідентифікатор під час збереження; тут — лише для перевірки
        // полів (`is_new` в `Action::Save` вирішує, що це новий пристрій).
        let mut d = match &self.base {
            Some(base) => {
                let mut d = base.clone();
                d.name = self.name.trim().to_owned();
                d.host = self.host.trim().to_owned();
                // Інша основна адреса — інший пристрій: запасна адреса старого сюди не
                // переноситься, щоб пароль не пішов на чужий хост.
                if !d.host.eq_ignore_ascii_case(&base.host) {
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
        s.push_str(&format!(", запасна {r}"));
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
            https: false,
            insecure_tls: true,
            errors: Vec::new(),
            check: Check::Idle,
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
