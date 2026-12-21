//! Вікно Hik-Connect на екрані пристроїв (Фаза 11.6): вхід в акаунт, список пристроїв
//! акаунта, додавання вибраних і оновлення адрес уже доданих.
//!
//! Як і екран пристроїв, вікно лише малює і збирає дії; вхід і список виконуються у
//! фоновому потоці `main.rs`, а результат повертається методами `done`/`failed`.

use std::collections::{HashMap, HashSet};

use hikview_core::devices::DeviceList;
use hikview_core::lang::tr;
use hikview_core::trf;
use hikview_hikconnect::{Device as CloudDevice, sync};

/// Дія у вікні.
pub enum HcAction {
    /// Увійти (або оновити список зі збереженими даними, якщо `password` — `None`).
    Sync {
        /// Номер запиту: результат застосовується, лише якщо вікно чекає саме на нього.
        token: u64,
        account: String,
        feature_code: String,
        api: Option<String>,
        password: Option<String>,
        code: Option<String>,
        remember: bool,
    },
    /// Додати вибрані пристрої акаунта до списку: серійний номер і код перевірки
    /// (ключ шифрування відео), якщо його введено.
    Add(Vec<(String, Option<String>)>),
    /// Забути акаунт: прибрати його з файлу і пароль та сесію зі сховища.
    Forget,
}

/// Чому вхід не вдався: від цього залежить, що показати.
pub enum HcFailure {
    /// Потрібен код підтвердження.
    NeedCode(String),
    /// Потрібен пароль (збереженого немає або сесія закінчилась).
    NeedPassword(String),
    Other(String),
}

pub struct HcWindow {
    account: String,
    password: String,
    code: String,
    need_code: bool,
    remember: bool,
    /// Ідентифікатор установки: зі збереженого акаунта або новий (тоді записується у файл
    /// разом з акаунтом після першого вдалого входу).
    feature_code: String,
    api: Option<String>,
    /// Акаунт збережено у файлі: можна спробувати без пароля (збережені сесія чи пароль).
    saved: bool,
    busy: bool,
    /// Запит, на результат якого чекає вікно.
    pending: Option<u64>,
    next_token: u64,
    error: Option<String>,
    /// Пристрої акаунта після входу.
    cloud: Option<Vec<CloudDevice>>,
    selected: HashSet<String>,
    /// Коди перевірки, введені для вибраних пристроїв, за серійним номером.
    codes: HashMap<String, String>,
    note: Option<String>,
    /// Чекає підтвердження «Вийти» чи «Забути акаунт»: видаляє збережений пароль і сесію.
    confirm_forget: bool,
}

impl HcWindow {
    /// Вікно для акаунта з файлу пристроїв або порожня форма входу. `feature_code` —
    /// ідентифікатор установки для нового акаунта (один на весь час роботи застосунку:
    /// код підтвердження сервер прив'язує до нього).
    pub fn new(list: &DeviceList, feature_code: &str) -> Self {
        let saved = list.hikconnect.as_ref();
        Self {
            account: saved.map(|a| a.account.clone()).unwrap_or_default(),
            password: String::new(),
            code: String::new(),
            need_code: false,
            remember: true,
            feature_code: saved
                .map(|a| a.feature_code.clone())
                .unwrap_or_else(|| feature_code.to_owned()),
            api: saved.and_then(|a| a.api.clone()),
            saved: saved.is_some(),
            busy: false,
            pending: None,
            next_token: 0,
            error: None,
            cloud: None,
            selected: HashSet::new(),
            codes: HashMap::new(),
            note: None,
            confirm_forget: false,
        }
    }

    /// Дія входу з даними форми, або `None`, якщо форма неповна (тоді показано помилку).
    fn sync_action(&mut self) -> Option<HcAction> {
        // Новий запит змінює вигляд (вхід ↔ список): запит підтвердження не переноситься.
        self.confirm_forget = false;
        let account = self.account.trim().to_owned();
        if account.is_empty() {
            self.error = Some(
                tr(
                    "введіть логін акаунта (e-mail або телефон)",
                    "enter the account login (e-mail or phone)",
                )
                .into(),
            );
            return None;
        }
        let password = Some(self.password.clone()).filter(|p| !p.is_empty());
        if password.is_none() && !self.saved {
            self.error = Some(tr("введіть пароль акаунта", "enter the account password").into());
            return None;
        }
        self.busy = true;
        self.next_token += 1;
        self.pending = Some(self.next_token);
        self.error = None;
        self.note = None;
        Some(HcAction::Sync {
            token: self.next_token,
            account,
            feature_code: self.feature_code.clone(),
            api: self.api.clone(),
            password,
            code: Some(self.code.trim().to_owned()).filter(|c| !c.is_empty()),
            remember: self.remember,
        })
    }

    /// Пристрої акаунта після входу.
    pub fn cloud(&self) -> Option<&[CloudDevice]> {
        self.cloud.as_deref()
    }

    /// Чи чекає вікно на результат запиту `token`.
    pub fn waits_for(&self, token: u64) -> bool {
        self.pending == Some(token)
    }

    /// Вхід вдався: список пристроїв акаунта. `note` — підсумок оновлення адрес.
    pub fn done(&mut self, api: String, devices: Vec<CloudDevice>, note: Option<String>) {
        self.busy = false;
        self.pending = None;
        self.saved = true;
        self.api = Some(api);
        self.password.clear();
        self.code.clear();
        self.need_code = false;
        self.error = None;
        self.note = note;
        self.selected
            .retain(|s| devices.iter().any(|d| &d.serial == s));
        self.codes.retain(|s, _| self.selected.contains(s));
        self.cloud = Some(devices);
    }

    pub fn failed(&mut self, failure: HcFailure) {
        self.busy = false;
        self.pending = None;
        let text = match failure {
            HcFailure::NeedCode(t) => {
                self.need_code = true;
                t
            }
            HcFailure::NeedPassword(t) => {
                self.cloud = None;
                t
            }
            HcFailure::Other(t) => t,
        };
        self.error = Some(text);
    }

    pub fn set_note(&mut self, note: String, error: bool) {
        if error {
            self.error = Some(note);
        } else {
            self.note = Some(note);
            self.selected.clear();
            self.codes.clear();
        }
    }

    /// Намалювати вікно. `false` у `open` — користувач закрив вікно.
    pub fn draw(
        &mut self,
        ctx: &egui::Context,
        list: &DeviceList,
        writable: bool,
        open: &mut bool,
    ) -> Vec<HcAction> {
        let mut actions = Vec::new();
        let mut close = false;
        egui::Window::new("Hik-Connect")
            .collapsible(false)
            .resizable(true)
            .default_width(720.0)
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                if self.cloud.is_some() {
                    self.devices_view(ui, list, writable, &mut actions);
                } else {
                    self.login_view(ui, &mut actions);
                }
                if let Some(e) = &self.error {
                    ui.colored_label(ui.visuals().error_fg_color, e);
                }
                if let Some(n) = &self.note {
                    ui.label(n);
                }
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    if self.busy {
                        ui.spinner();
                    }
                    if crate::icons::button(
                        ui,
                        crate::icons::ph::X,
                        crate::icons::Tone::Nav,
                        tr("Закрити", "Close"),
                    )
                    .clicked()
                    {
                        close = true;
                    }
                });
            });
        if close {
            *open = false;
        }
        actions
    }

    fn login_view(&mut self, ui: &mut egui::Ui, actions: &mut Vec<HcAction>) {
        ui.label(tr(
            "Вхід в акаунт Hik-Connect, щоб додати його пристрої. За доступності прямої \
             адреси відео йде напряму, інакше — через ретранслятор Hik-Connect (потрібен \
             код перевірки пристрою).",
            "Sign in to a Hik-Connect account to add its devices. If a direct address is \
             reachable, video goes directly; otherwise through the Hik-Connect relay (the \
             device verification code is needed).",
        ));
        ui.add_space(6.0);
        let mut submit = false;
        egui::Grid::new("hc_login")
            .num_columns(2)
            .spacing([12.0, 8.0])
            .show(ui, |ui| {
                ui.label(tr("Логін", "Login"));
                ui.add_enabled(
                    !self.busy,
                    egui::TextEdit::singleline(&mut self.account).desired_width(260.0),
                );
                ui.end_row();
                ui.label(tr("Пароль", "Password"));
                let hint = if self.saved {
                    tr("порожньо — збережений", "empty — the saved one")
                } else {
                    ""
                };
                let r = ui.add_enabled(
                    !self.busy,
                    egui::TextEdit::singleline(&mut self.password)
                        .password(true)
                        .hint_text(hint)
                        .desired_width(260.0),
                );
                submit |= r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.end_row();
                if self.need_code {
                    ui.label(tr("Код підтвердження", "Confirmation code"));
                    let r = ui.add_enabled(
                        !self.busy,
                        egui::TextEdit::singleline(&mut self.code).desired_width(120.0),
                    );
                    submit |= r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                    ui.end_row();
                }
            });
        ui.checkbox(
            &mut self.remember,
            tr(
                "Зберегти пароль акаунта в сховищі паролів",
                "Save the account password in the password store",
            ),
        );
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            submit |= crate::icons::button_enabled(
                ui,
                !self.busy,
                crate::icons::ph::SIGN_IN,
                crate::icons::Tone::Go,
                tr(
                    "Увійти в Hik-Connect (Enter)",
                    "Sign in to Hik-Connect (Enter)",
                ),
                tr("Зачекайте: йде вхід", "Please wait: signing in"),
            )
            .clicked();
            if self.saved
                && crate::icons::button_enabled(
                    ui,
                    !self.busy,
                    crate::icons::ph::TRASH,
                    crate::icons::Tone::Danger,
                    tr(
                        "Забути акаунт: видалити збережений пароль і сесію",
                        "Forget the account: remove the saved password and session",
                    ),
                    tr("Зачекайте: йде вхід", "Please wait: signing in"),
                )
                .clicked()
            {
                self.confirm_forget = true;
            }
        });
        self.forget_confirmation(ui, actions);
        if submit
            && !self.busy
            && let Some(a) = self.sync_action()
        {
            actions.push(a);
        }
    }

    fn devices_view(
        &mut self,
        ui: &mut egui::Ui,
        list: &DeviceList,
        writable: bool,
        actions: &mut Vec<HcAction>,
    ) {
        let devices = self.cloud.as_deref().unwrap_or_default();
        ui.label(trf!(
            "Акаунт {}: пристроїв {}. Позначте ті, що треба додати.",
            "Account {}: {} devices. Tick the ones to add.",
            self.account,
            devices.len()
        ));
        ui.add_space(6.0);
        egui::ScrollArea::vertical()
            .max_height(360.0)
            .show(ui, |ui| {
                egui::Grid::new("hc_devices")
                    .num_columns(7)
                    .striped(true)
                    .spacing([12.0, 6.0])
                    .show(ui, |ui| {
                        ui.label("");
                        ui.strong(tr("Назва", "Name"));
                        ui.strong(tr("Пристрій", "Device"));
                        ui.strong(tr("Стан", "Status"));
                        ui.strong(tr("Локальна адреса", "Local address"));
                        ui.strong(tr("Зовнішня адреса", "External address"));
                        ui.strong(tr("Код перевірки", "Verification code")).on_hover_text(
                            tr("Код перевірки пристрою (шифрування відео): у кожного пристрою свій. \
                             Можна ввести й пізніше у формі пристрою.", "Device verification code (video encryption): each device has its own. \
                             It can also be entered later in the device form."),
                        );
                        ui.end_row();
                        for d in devices {
                            let added = sync::find(list, &d.serial).is_some();
                            if added {
                                ui.label(tr("додано", "added"));
                            } else {
                                let mut on = self.selected.contains(&d.serial);
                                let enabled = writable && !self.busy;
                                if ui
                                    .add_enabled(enabled, egui::Checkbox::new(&mut on, ""))
                                    .changed()
                                {
                                    if on {
                                        self.selected.insert(d.serial.clone());
                                    } else {
                                        self.selected.remove(&d.serial);
                                        self.codes.remove(&d.serial);
                                    }
                                }
                            }
                            ui.label(sync::display_name(d));
                            ui.label(if d.device_type.is_empty() {
                                "—"
                            } else {
                                &d.device_type
                            });
                            ui.label(match d.online {
                                Some(true) => tr("у мережі", "online"),
                                Some(false) => tr("не в мережі", "offline"),
                                None => "—",
                            });
                            ui.label(or_dash(&d.local.host));
                            ui.label(match (&d.net.host, d.net.http_port) {
                                (h, _) if h.is_empty() => "—".to_owned(),
                                (h, Some(p)) => format!("{h} (ISAPI {p})"),
                                (h, None) => h.clone(),
                            });
                            if !added && self.selected.contains(&d.serial) {
                                let code = self.codes.entry(d.serial.clone()).or_default();
                                ui.add_enabled(
                                    !self.busy,
                                    egui::TextEdit::singleline(code)
                                        .password(true)
                                        .hint_text(tr("необов'язково", "optional"))
                                        .desired_width(120.0),
                                );
                            } else {
                                ui.label("");
                            }
                            ui.end_row();
                        }
                    });
            });
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let n = self.selected.len();
            if crate::icons::button_enabled(
                ui,
                writable && !self.busy && n > 0,
                crate::icons::ph::PLUS_CIRCLE,
                crate::icons::Tone::Go,
                &trf!("Додати вибрані пристрої: {n}", "Add selected devices: {n}"),
                if !writable {
                    tr(
                        "Файл пристроїв не записується",
                        "The device file cannot be written",
                    )
                } else if self.busy {
                    tr("Зачекайте: йде запит", "Please wait: request in progress")
                } else {
                    tr("Виберіть пристрої в списку", "Select devices in the list")
                },
            )
            .clicked()
            {
                actions.push(HcAction::Add(self.add_list()));
            }
            ui.label(trf!("вибрано {n}", "{n} selected"));
            if crate::icons::button_enabled(
                ui,
                !self.busy,
                crate::icons::ph::ARROWS_CLOCKWISE,
                crate::icons::Tone::Nav,
                tr("Оновити список пристроїв", "Refresh the device list"),
                tr("Зачекайте: йде запит", "Please wait: request in progress"),
            )
            .clicked()
                && let Some(a) = self.sync_action()
            {
                actions.push(a);
            }
            if crate::icons::button_enabled(
                ui,
                !self.busy,
                crate::icons::ph::SIGN_OUT,
                crate::icons::Tone::Nav,
                tr("Вийти з акаунта Hik-Connect", "Sign out of Hik-Connect"),
                tr("Зачекайте: йде запит", "Please wait: request in progress"),
            )
            .clicked()
            {
                self.confirm_forget = true;
            }
        });
        self.forget_confirmation(ui, actions);
        if !writable {
            ui.colored_label(
                ui.visuals().error_fg_color,
                tr(
                    "Файл пристроїв не прочитано: додавати пристрої не можна.",
                    "The device file could not be read: devices cannot be added.",
                ),
            );
        }
    }

    /// Вибрані пристрої з кодами перевірки для дії «Додати».
    fn add_list(&self) -> Vec<(String, Option<String>)> {
        let mut v: Vec<_> = self
            .selected
            .iter()
            .map(|s| {
                let code = self
                    .codes
                    .get(s)
                    .map(|c| c.trim())
                    .filter(|c| !c.is_empty())
                    .map(str::to_owned);
                (s.clone(), code)
            })
            .collect();
        v.sort();
        v
    }

    /// Підтвердження перед «Вийти» і «Забути акаунт» (аудит 8.9.1): пароль і сесію буде
    /// видалено зі сховища паролів, повернути їх можна лише новим входом.
    fn forget_confirmation(&mut self, ui: &mut egui::Ui, actions: &mut Vec<HcAction>) {
        if !self.confirm_forget {
            return;
        }
        ui.add_space(6.0);
        ui.label(
            tr("Вийти й забути акаунт? Збережений пароль і сесію Hik-Connect буде видалено \
             зі сховища паролів; додані пристрої лишаться в списку.", "Sign out and forget the account? The saved Hik-Connect password and session will be removed \
             from the password store; added devices stay in the list."),
        );
        ui.horizontal(|ui| {
            if crate::icons::button_enabled(
                ui,
                !self.busy,
                crate::icons::ph::TRASH,
                crate::icons::Tone::Danger,
                tr(
                    "Так, видалити пароль і сесію",
                    "Yes, remove the password and session",
                ),
                tr("Зачекайте: йде запит", "Please wait: request in progress"),
            )
            .clicked()
            {
                self.confirm_forget = false;
                actions.push(HcAction::Forget);
            }
            if crate::icons::button(
                ui,
                crate::icons::ph::X,
                crate::icons::Tone::Nav,
                tr("Скасувати", "Cancel"),
            )
            .clicked()
            {
                self.confirm_forget = false;
            }
        });
    }

    /// Акаунт забуто: порожня форма входу; запит, що ще виконується, відкидається.
    pub fn forgotten(&mut self, feature_code: &str) {
        let next_token = self.next_token;
        *self = Self::new(&DeviceList::default(), feature_code);
        self.next_token = next_token;
        self.note = Some(
            tr(
                "Акаунт забуто. Додані пристрої лишились у списку.",
                "Account forgotten. Added devices stay in the list.",
            )
            .into(),
        );
    }
}

fn or_dash(s: &str) -> &str {
    if s.is_empty() { "—" } else { s }
}

/// Текст підсумку синхронізації для людини.
pub fn report_text(r: &sync::Report, list: &DeviceList) -> Option<String> {
    let names = |ids: &[String]| {
        ids.iter()
            .map(|id| list.get(id).map_or(id.as_str(), |d| d.name.as_str()))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut parts = Vec::new();
    if !r.added.is_empty() {
        parts.push(trf!("Додано: {}.", "Added: {}.", names(&r.added)));
    }
    if !r.updated.is_empty() {
        parts.push(trf!(
            "Оновлено адреси: {}.",
            "Addresses updated: {}.",
            names(&r.updated)
        ));
    }
    if !r.skipped.is_empty() {
        parts.push(trf!(
            "Без правильної адреси, не додано чи не оновлено: {}.",
            "No valid address, not added or updated: {}.",
            r.skipped.join(", ")
        ));
    }
    if !r.missing.is_empty() {
        parts.push(trf!(
            "Немає в акаунті (лишаються в списку): {}.",
            "Not in the account (stay in the list): {}.",
            names(&r.missing)
        ));
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hikview_core::devices::{Device, HikConnectAccount, Source};

    #[test]
    fn add_list_carries_trimmed_codes_per_device() {
        let mut w = HcWindow::new(&DeviceList::default(), "f".repeat(32).as_str());
        for s in ["SN2", "SN1", "SN3"] {
            w.selected.insert(s.into());
        }
        w.codes.insert("SN1".into(), " ABCDEF ".into());
        w.codes.insert("SN3".into(), "   ".into());
        assert_eq!(
            w.add_list(),
            vec![
                ("SN1".into(), Some("ABCDEF".into())),
                ("SN2".into(), None),
                ("SN3".into(), None)
            ]
        );
        // Після додавання коди не лишаються в пам'яті вікна.
        w.set_note("Додано".into(), false);
        assert!(w.codes.is_empty() && w.selected.is_empty());
    }

    #[test]
    fn form_needs_account_and_password_unless_saved() {
        let mut w = HcWindow::new(&DeviceList::default(), "f".repeat(32).as_str());
        assert_eq!(w.feature_code, "f".repeat(32));
        assert!(w.sync_action().is_none());
        w.account = "user@example.com".into();
        assert!(w.sync_action().is_none());
        assert!(!w.busy);
        w.password = "secret".into();
        let Some(HcAction::Sync {
            password,
            code,
            token,
            ..
        }) = w.sync_action()
        else {
            panic!("очікувався вхід");
        };
        assert_eq!((password.as_deref(), code), (Some("secret"), None));
        assert!(w.busy && w.waits_for(token));
        // Новий запит замінює попередній: результат старого не застосовується.
        let Some(HcAction::Sync { token: t2, .. }) = w.sync_action() else {
            panic!("очікувався вхід");
        };
        assert!(!w.waits_for(token) && w.waits_for(t2));
        w.forgotten("e".repeat(32).as_str());
        assert!(!w.waits_for(t2));
        assert_eq!(w.feature_code, "e".repeat(32));

        let list = DeviceList {
            hikconnect: Some(HikConnectAccount {
                account: "user@example.com".into(),
                api: Some("https://apiieu.hik-connect.com".into()),
                feature_code: "0123456789abcdef0123456789abcdef".into(),
            }),
            ..DeviceList::default()
        };
        let mut w = HcWindow::new(&list, "f".repeat(32).as_str());
        assert_eq!(w.feature_code, "0123456789abcdef0123456789abcdef");
        // Збережений акаунт: можна без пароля.
        let Some(HcAction::Sync { password, api, .. }) = w.sync_action() else {
            panic!("очікувався вхід");
        };
        assert_eq!(password, None);
        assert_eq!(api.as_deref(), Some("https://apiieu.hik-connect.com"));
        // Після входу пароль і код у формі стираються.
        w.password = "secret".into();
        w.code = "123456".into();
        w.done("https://apiieu.hik-connect.com".into(), Vec::new(), None);
        assert!(w.password.is_empty() && w.code.is_empty() && !w.busy);
    }

    #[test]
    fn report_names_devices() {
        let mut list = DeviceList::default();
        let mut d = Device::new("d1", "Склад", "10.0.0.5", "admin");
        d.source = Source::Hikconnect;
        d.serial = Some("SN-1".into());
        list.upsert(d).unwrap();
        let r = sync::Report {
            added: vec!["d1".into()],
            updated: Vec::new(),
            missing: vec!["d1".into()],
            skipped: vec!["*****1234".into()],
        };
        let t = report_text(&r, &list).unwrap();
        assert!(t.contains("Додано: Склад."), "{t}");
        assert!(t.contains("*****1234"), "{t}");
        assert!(t.contains("Немає в акаунті"), "{t}");
        assert_eq!(report_text(&sync::Report::default(), &list), None);
    }
}
