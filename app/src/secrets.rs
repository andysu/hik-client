//! Паролі пристроїв у сховищі секретів ОС (Фаза 8.2).
//!
//! Keychain на macOS, Secret Service на Linux, Credential Manager на Windows — через
//! `keyring`. Ключ запису — ідентифікатор пристрою з файлу пристроїв (`hikview_core::devices`),
//! без урахування регістру. Якщо сховище недоступне, пароль тримається лише в пам'яті до
//! кінця роботи застосунку і більше ніде не записується.
//!
//! Виклики сховища можуть блокуватися (розблокування сховища, запит дозволу ОС), тож
//! інтерфейс викликає їх не з потоку малювання.

use hikview_core::lang::tr;
use hikview_core::trf;
use std::collections::HashMap;
use std::sync::Mutex;

/// Назва сервісу в сховищі секретів.
pub const SERVICE: &str = "HikView";

/// Помилка сховища. Текст пароля в неї не потрапляє.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretError {
    /// Сховища немає або воно недоступне (заблоковане, немає служби Secret Service).
    Unavailable(String),
    /// Сховище відповіло помилкою.
    Failed(String),
}

impl std::fmt::Display for SecretError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SecretError::Unavailable(m) => f.write_str(&trf!(
                "сховище паролів недоступне: {m}",
                "password store unavailable: {m}"
            )),
            SecretError::Failed(m) => {
                f.write_str(&trf!("сховище паролів: {m}", "password store: {m}"))
            }
        }
    }
}

/// Сховище паролів за ідентифікатором пристрою.
pub trait SecretStore: Send + Sync {
    /// Пароль пристрою; `None` — у сховищі його немає.
    fn get(&self, id: &str) -> Result<Option<String>, SecretError>;
    /// Записати пароль (замінює наявний).
    fn set(&self, id: &str, password: &str) -> Result<(), SecretError>;
    /// Видалити пароль; якщо його немає — не помилка.
    fn delete(&self, id: &str) -> Result<(), SecretError>;
}

/// Запис пароля акаунта Hik-Connect (не пристрою; ідентифікатори пристроїв «/» не містять).
pub const HIKCONNECT_PASSWORD: &str = "hikconnect/password";
/// Запис сесії Hik-Connect (ідентифікатори сесії, щоб не входити на кожному запуску).
pub const HIKCONNECT_SESSION: &str = "hikconnect/session";

/// Запис коду перевірки пристрою Hik-Connect (ключ шифрування відео, 11.9.1): окремий
/// від пароля реєстратора і прив'язаний до пристрою, не до акаунта — пристрої одного
/// акаунта можуть мати різні коди.
pub fn verify_code_key(id: &str) -> String {
    format!("verify/{}", id.to_ascii_lowercase())
}

/// Ім'я запису в сховищі: для пристрою — `device/<id>`, записи з «/» — як є.
fn account(id: &str) -> String {
    if id.contains('/') {
        id.to_owned()
    } else {
        format!("device/{}", id.to_ascii_lowercase())
    }
}

/// Сховище секретів ОС.
pub struct OsStore;

impl OsStore {
    fn entry(id: &str) -> Result<keyring::Entry, SecretError> {
        keyring::Entry::new(SERVICE, &account(id)).map_err(map_error)
    }

    /// Чи доступне сховище ОС (одноразова ініціалізація `keyring`).
    pub fn status() -> Result<(), SecretError> {
        keyring::Entry::store_status()
            .as_ref()
            .map(|_| ())
            .map_err(|e| SecretError::Unavailable(describe(e)))
    }
}

impl SecretStore for OsStore {
    fn get(&self, id: &str) -> Result<Option<String>, SecretError> {
        match Self::entry(id)?.get_password() {
            Ok(p) => Ok(Some(p)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(map_error(e)),
        }
    }

    fn set(&self, id: &str, password: &str) -> Result<(), SecretError> {
        match Self::entry(id)?.set_password(password) {
            Ok(()) => Ok(()),
            // Кілька записів з тим самим ім'ям (Secret Service, різні колекції): прибрати всі
            // і записати один.
            Err(e @ keyring::Error::Ambiguous(_)) => {
                delete_all(e)?;
                Self::entry(id)?.set_password(password).map_err(map_error)
            }
            Err(e) => Err(map_error(e)),
        }
    }

    fn delete(&self, id: &str) -> Result<(), SecretError> {
        match Self::entry(id)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e @ keyring::Error::Ambiguous(_)) => delete_all(e),
            Err(e) => Err(map_error(e)),
        }
    }
}

/// Видалити кожен із записів, що збіглися за ім'ям (`keyring::Error::Ambiguous`).
fn delete_all(error: keyring::Error) -> Result<(), SecretError> {
    let keyring::Error::Ambiguous(entries) = error else {
        return Err(map_error(error));
    };
    for e in entries {
        match e.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => {}
            Err(e) => return Err(map_error(e)),
        }
    }
    Ok(())
}

fn map_error(e: keyring::Error) -> SecretError {
    let text = describe(&e);
    match e {
        keyring::Error::NoDefaultStore | keyring::Error::NoStorageAccess(_) => {
            SecretError::Unavailable(text)
        }
        _ => SecretError::Failed(text),
    }
}

/// Опис помилки `keyring` без вмісту секрету: варіанти з байтами пароля описуються
/// фіксованим текстом.
fn describe(e: &keyring::Error) -> String {
    match e {
        keyring::Error::BadEncoding(_) => tr(
            "збережений пароль не є текстом UTF-8",
            "the saved password is not UTF-8 text",
        )
        .into(),
        keyring::Error::BadDataFormat(..) => tr(
            "збережений пароль має неочікуваний формат",
            "the saved password has an unexpected format",
        )
        .into(),
        keyring::Error::NoEntry => tr("запису немає", "no entry").into(),
        keyring::Error::NoDefaultStore => tr(
            "сховище секретів ОС не ініціалізовано",
            "the OS secret store is not initialised",
        )
        .into(),
        keyring::Error::Ambiguous(_) => tr(
            "у сховищі кілька записів для цього пристрою",
            "the store has several entries for this device",
        )
        .into(),
        other => other.to_string(),
    }
}

/// Сховище в пам'яті: для тестів і як запасний шлях, коли сховища ОС немає.
#[derive(Default)]
pub struct MemoryStore {
    map: Mutex<HashMap<String, String>>,
}

impl MemoryStore {
    /// Таблиця; після паніки під час дії (м'ютекс отруєно) дані лишаються придатними —
    /// кожна дія змінює таблицю однією операцією.
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.map.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl SecretStore for MemoryStore {
    fn get(&self, id: &str) -> Result<Option<String>, SecretError> {
        Ok(self.map().get(&account(id)).cloned())
    }

    fn set(&self, id: &str, password: &str) -> Result<(), SecretError> {
        self.map().insert(account(id), password.to_owned());
        Ok(())
    }

    fn delete(&self, id: &str) -> Result<(), SecretError> {
        self.map().remove(&account(id));
        Ok(())
    }
}

/// Де опинився пароль після [`Passwords::save`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Saved {
    /// У сховищі ОС.
    Stored,
    /// Лише в пам'яті до кінця роботи: сховище недоступне або відповіло помилкою.
    SessionOnly(SecretError),
}

/// Результат пошуку пароля. `Debug` пароля не показує.
#[derive(Clone, PartialEq, Eq)]
pub enum Lookup {
    Found(String),
    /// Пароля немає: його треба спитати в користувача.
    Missing,
    /// Сховище недоступне, у пам'яті пароля теж немає: спитати і не запам'ятовувати.
    Unavailable(SecretError),
}

impl std::fmt::Debug for Lookup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Lookup::Found(_) => f.write_str("Found(***)"),
            Lookup::Missing => f.write_str("Missing"),
            Lookup::Unavailable(e) => f.debug_tuple("Unavailable").field(e).finish(),
        }
    }
}

/// Паролі пристроїв: сховище ОС і запасне сховище в пам'яті на час роботи.
pub struct Passwords {
    store: Box<dyn SecretStore>,
    session: MemoryStore,
}

impl Passwords {
    /// Над сховищем ОС.
    pub fn os() -> Self {
        Self::with_store(Box::new(OsStore))
    }

    /// Над довільним сховищем (тести).
    pub fn with_store(store: Box<dyn SecretStore>) -> Self {
        Self {
            store,
            session: MemoryStore::default(),
        }
    }

    /// Пароль пристрою: спершу введений у цьому сеансі, потім зі сховища.
    pub fn lookup(&self, id: &str) -> Lookup {
        if let Ok(Some(p)) = self.session.get(id) {
            return Lookup::Found(p);
        }
        match self.store.get(id) {
            Ok(Some(p)) => Lookup::Found(p),
            Ok(None) => Lookup::Missing,
            Err(e) => Lookup::Unavailable(e),
        }
    }

    /// Запам'ятати пароль: у сховищі ОС, а якщо не вийшло — лише в пам'яті на час роботи.
    pub fn save(&self, id: &str, password: &str) -> Saved {
        match self.store.set(id, password) {
            Ok(()) => {
                let _ = self.session.delete(id);
                Saved::Stored
            }
            Err(e) => {
                let _ = self.session.set(id, password);
                Saved::SessionOnly(e)
            }
        }
    }

    /// Запам'ятати пароль лише до кінця роботи (користувач не хоче зберігати).
    pub fn remember_for_session(&self, id: &str, password: &str) {
        let _ = self.session.set(id, password);
    }

    /// Видалити пароль пристрою зі сховища і з пам'яті.
    pub fn remove(&self, id: &str) -> Result<(), SecretError> {
        let _ = self.session.delete(id);
        self.store.delete(id)
    }
}

/// Видалити всі секрети пристрою: пароль і код перевірки. Пробує обидва, навіть якщо
/// перший не вдався; якщо не вдалися обидва — повертає помилку пароля.
pub fn remove_device(passwords: &Passwords, id: &str) -> Result<(), SecretError> {
    let code = passwords.remove(&verify_code_key(id));
    passwords.remove(id).and(code)
}

/// Перевірка сховища ОС: записати, прочитати і видалити тестовий запис `selftest`,
/// друкуючи кожен крок. Пароль — випадковий, у вивід не потрапляє.
pub fn self_check() -> Result<(), SecretError> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    // Окремий простір імен `check/…`: не збігається з жодним записом пристрою `device/…`.
    let name = format!("check/{}-{nanos:x}", std::process::id());
    let value = format!("hikview-{nanos:x}");
    let entry = || keyring::Entry::new(SERVICE, &name).map_err(map_error);
    let t = std::time::Instant::now();
    OsStore::status()?;
    println!("сховище ОС: доступне ({:.0?})", t.elapsed());
    let t = std::time::Instant::now();
    entry()?.set_password(&value).map_err(map_error)?;
    println!("запис «{SERVICE} / {name}»: так ({:.0?})", t.elapsed());
    // Читання; тестовий запис видаляється навіть після помилки читання.
    let t = std::time::Instant::now();
    let read = entry().and_then(|e| e.get_password().map_err(map_error));
    let read_time = t.elapsed();
    let t = std::time::Instant::now();
    let deleted = entry().and_then(|e| e.delete_credential().map_err(map_error));
    let gone = matches!(
        entry().map(|e| e.get_password()),
        Ok(Err(keyring::Error::NoEntry))
    );
    let delete_time = t.elapsed();
    let same = read?.as_str() == value.as_str();
    let verdict = if same {
        "збігається"
    } else {
        "НЕ збігається"
    };
    println!("читання: {verdict} ({read_time:.0?})");
    deleted?;
    let verdict = if gone {
        "так"
    } else {
        "НІ, запис лишився"
    };
    println!("видалення: {verdict} ({delete_time:.0?})");
    if same && gone {
        Ok(())
    } else {
        Err(SecretError::Failed("перевірку не пройдено".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_names() {
        assert_eq!(account("D7"), "device/d7");
        assert_eq!(account(HIKCONNECT_PASSWORD), "hikconnect/password");
        assert_ne!(account(HIKCONNECT_SESSION), account(HIKCONNECT_PASSWORD));
        assert_eq!(account(&verify_code_key("D7")), "verify/d7");
    }

    #[test]
    fn verify_code_is_separate_from_password() {
        let p = Passwords::with_store(Box::new(MemoryStore::default()));
        p.save("d1", "pass");
        p.save(&verify_code_key("D1"), "code");
        p.save(&verify_code_key("d2"), "other");
        assert_eq!(p.lookup("d1"), Lookup::Found("pass".into()));
        assert_eq!(
            p.lookup(&verify_code_key("d1")),
            Lookup::Found("code".into())
        );
        p.remove("d1").unwrap();
        assert_eq!(
            p.lookup(&verify_code_key("d1")),
            Lookup::Found("code".into())
        );
        p.save("d1", "pass");
        remove_device(&p, "D1").unwrap();
        assert_eq!(p.lookup("d1"), Lookup::Missing);
        assert_eq!(p.lookup(&verify_code_key("d1")), Lookup::Missing);
        assert_eq!(
            p.lookup(&verify_code_key("d2")),
            Lookup::Found("other".into())
        );
    }

    /// Сховище, що завжди недоступне.
    struct Broken;

    impl SecretStore for Broken {
        fn get(&self, _: &str) -> Result<Option<String>, SecretError> {
            Err(SecretError::Unavailable("тест".into()))
        }
        fn set(&self, _: &str, _: &str) -> Result<(), SecretError> {
            Err(SecretError::Unavailable("тест".into()))
        }
        fn delete(&self, _: &str) -> Result<(), SecretError> {
            Err(SecretError::Unavailable("тест".into()))
        }
    }

    #[test]
    fn stores_reads_and_removes() {
        let p = Passwords::with_store(Box::new(MemoryStore::default()));
        assert_eq!(p.lookup("d1"), Lookup::Missing);
        assert_eq!(p.save("d1", "secret"), Saved::Stored);
        assert_eq!(p.lookup("d1"), Lookup::Found("secret".into()));
        // Регістр ідентифікатора не має значення.
        assert_eq!(p.lookup("D1"), Lookup::Found("secret".into()));
        assert_eq!(p.save("d1", "new"), Saved::Stored);
        assert_eq!(p.lookup("d1"), Lookup::Found("new".into()));
        assert_eq!(p.lookup("d2"), Lookup::Missing);
        p.remove("d1").unwrap();
        assert_eq!(p.lookup("d1"), Lookup::Missing);
        // Повторне видалення — не помилка.
        p.remove("d1").unwrap();
    }

    #[test]
    fn falls_back_to_session_when_store_unavailable() {
        let p = Passwords::with_store(Box::new(Broken));
        assert!(matches!(p.lookup("d1"), Lookup::Unavailable(_)));
        assert!(matches!(p.save("d1", "secret"), Saved::SessionOnly(_)));
        assert_eq!(p.lookup("d1"), Lookup::Found("secret".into()));
        // Видалення прибирає з пам'яті, а помилку сховища повертає.
        assert!(p.remove("d1").is_err());
        assert!(matches!(p.lookup("d1"), Lookup::Unavailable(_)));
    }

    #[test]
    fn session_password_wins_until_removed() {
        let p = Passwords::with_store(Box::new(MemoryStore::default()));
        p.save("d1", "stored");
        p.remember_for_session("d1", "typed");
        assert_eq!(p.lookup("d1"), Lookup::Found("typed".into()));
        p.remove("d1").unwrap();
        assert_eq!(p.lookup("d1"), Lookup::Missing);
    }

    #[test]
    fn save_replaces_session_password() {
        let p = Passwords::with_store(Box::new(MemoryStore::default()));
        p.remember_for_session("d1", "typed");
        assert_eq!(p.save("d1", "stored"), Saved::Stored);
        assert_eq!(p.session.get("d1").unwrap(), None);
        assert_eq!(p.lookup("d1"), Lookup::Found("stored".into()));
    }

    #[test]
    fn debug_hides_password() {
        let text = format!("{:?}", Lookup::Found("hunter2".into()));
        assert!(!text.contains("hunter2"), "{text}");
    }

    #[test]
    fn maps_store_errors() {
        let platform = || Box::<dyn std::error::Error + Send + Sync>::from("locked");
        assert!(matches!(
            map_error(keyring::Error::NoDefaultStore),
            SecretError::Unavailable(_)
        ));
        assert!(matches!(
            map_error(keyring::Error::NoStorageAccess(platform())),
            SecretError::Unavailable(_)
        ));
        assert!(matches!(
            map_error(keyring::Error::PlatformFailure(platform())),
            SecretError::Failed(_)
        ));
        assert!(matches!(
            map_error(keyring::Error::Ambiguous(Vec::new())),
            SecretError::Failed(_)
        ));
        let e = map_error(keyring::Error::BadDataFormat(
            b"hunter2".to_vec(),
            platform(),
        ));
        assert!(!format!("{e} {e:?}").contains("hunter2"));
    }

    #[test]
    fn errors_never_contain_password_bytes() {
        let e = map_error(keyring::Error::BadEncoding(b"hunter2".to_vec()));
        assert!(!e.to_string().contains("hunter2"));
        assert!(!format!("{e:?}").contains("hunter2"));
    }
}
