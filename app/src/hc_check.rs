//! Перевірка пристрою з Hik-Connect через ретранслятор (Фаза 11.9.1а) і підключення до
//! ретранслятора для перегляду (Фаза 11.9.4).
//!
//! Сесія акаунта береться збережена; прострочена — оновлюється, інакше вхід збереженим
//! паролем. Код підтвердження (SMS чи e-mail) тут не запитується: для нього є вікно
//! «Додати з Hik-Connect». Виконується у фоновому потоці.

use std::time::Duration;

use hikview_core::lang::tr;
use hikview_core::trf;
use hikview_hikconnect::relay::{self, CheckOptions, Relay, RelayChannel, RelayError};
use hikview_hikconnect::{Client, Config, HikConnectError as E, Session};

/// Що потрібно для перевірки.
pub struct Request {
    pub account: String,
    pub feature_code: String,
    pub api: Option<String>,
    pub serial: String,
    /// Код перевірки пристрою, якщо є.
    pub code: Option<String>,
    pub session: Option<Session>,
    pub password: Option<String>,
    /// Сховище секретів недоступне: чому немає сесії й пароля.
    pub store_error: Option<String>,
}

pub struct Outcome {
    /// Опис результату: `Ok` — відео можна показати з наявним кодом.
    pub result: Result<String, String>,
    /// Нова сесія (оновлена чи після входу): її треба зберегти замість старої.
    pub session: Option<Session>,
}

/// Повідомлення для помилки входу збереженим паролем.
fn login_error(e: &E) -> String {
    match e {
        E::VerificationRequired => tr(
            "Hik-Connect просить код підтвердження: увійдіть в акаунт у \
                                    вікні «Додати з Hik-Connect»",
            "Hik-Connect asks for a confirmation code: sign in to the account using \
                                    the “Add devices from Hik-Connect” window",
        )
        .into(),
        E::WrongCredentials => tr(
            "збережений пароль акаунта не підходить: увійдіть в акаунт у \
                                вікні «Додати з Hik-Connect»",
            "the saved account password does not work: sign in to the account using \
                                the “Add devices from Hik-Connect” window",
        )
        .into(),
        e => e.to_string(),
    }
}

fn outcome(r: Result<relay::CheckResult, RelayError>, session: Option<Session>) -> Outcome {
    Outcome {
        result: match r {
            Ok(r) if r.ok() => Ok(r.describe()),
            Ok(r) => Err(r.describe()),
            Err(e) => Err(e.to_string()),
        },
        session,
    }
}

/// Сеанс ретранслятора з дійсною сесією акаунта.
pub struct Connected {
    pub relay: Relay,
    /// Канали пристрою в ресурсах ретранслятора.
    pub channels: Vec<RelayChannel>,
    /// Нова сесія (оновлена чи після входу): її треба зберегти замість старої.
    pub session: Option<Session>,
}

/// Невдале підключення: опис і сесія, яку все одно треба зберегти (оновлена до того, як
/// знадобився вхід паролем).
pub struct Failure {
    pub message: String,
    pub session: Option<Box<Session>>,
}

/// Підключитися до ретранслятора для пристрою: збережена сесія (прострочену оновлює
/// `Relay`), інакше вхід збереженим паролем. Перевіряє сесію запитом каналів пристрою.
pub fn connect(req: Request, timeout: Duration) -> Result<Connected, Failure> {
    let fail = |message: String, session: Option<Session>| Failure {
        message,
        session: session.map(Box::new),
    };
    let mut cfg = Config::new(req.feature_code.clone());
    cfg.timeout = timeout;
    if let Some(api) = &req.api {
        // Недовірену адресу з файлу не беремо: запит піде на типовий сервер.
        let _ = cfg.set_saved_api(api);
    }
    let mut client = Client::new(cfg).map_err(|e| fail(e.to_string(), None))?;
    // Сесія, оновлена до того, як знадобився вхід паролем: зберегти, якщо вхід не вдасться.
    let mut refreshed = None;
    if let Some(session) = req.session {
        let relay = Relay::new(client, session);
        match relay.channels(&req.serial) {
            Ok(channels) => {
                return Ok(Connected {
                    session: relay.take_updated_session(),
                    relay,
                    channels,
                });
            }
            Err(E::SessionExpired) => {
                refreshed = relay.take_updated_session();
                client = relay.into_client();
            }
            Err(e) => return Err(fail(e.to_string(), relay.take_updated_session())),
        }
    }
    let Some(password) = req.password else {
        let text = match req.store_error {
            Some(e) => trf!(
                "сховище паролів недоступне ({e}): увійдіть в акаунт у вікні \
                 «Додати з Hik-Connect»", "the password store is unavailable ({e}): sign in to the account in the \
                 “Add devices from Hik-Connect” window"
            ),
            None => tr("акаунт Hik-Connect не ввійшов: увійдіть у вікні «Додати з Hik-Connect»", "not signed in to Hik-Connect: sign in using the “Add devices from Hik-Connect” window").into(),
        };
        return Err(fail(text, refreshed));
    };
    let session = client
        .login(&req.account, &password, None)
        .map_err(|e| fail(login_error(&e), refreshed))?;
    let relay = Relay::new(client, session.clone());
    let channels = relay
        .channels(&req.serial)
        .map_err(|e| fail(e.to_string(), Some(session.clone())))?;
    Ok(Connected {
        session: Some(relay.take_updated_session().unwrap_or(session)),
        relay,
        channels,
    })
}

pub fn run(req: Request, opts: CheckOptions) -> Outcome {
    let serial = req.serial.clone();
    let code = req.code.clone();
    match connect(req, opts.timeout) {
        Err(f) => Outcome {
            result: Err(f.message),
            session: f.session.map(|s| *s),
        },
        Ok(c) => {
            let r = relay::check(&c.relay, &serial, code.as_deref(), opts);
            let session = c.relay.take_updated_session().or(c.session);
            outcome(r, session)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hikview_hikconnect::relay::{CheckResult, Verdict};

    #[test]
    fn results_and_login_errors() {
        let ok = outcome(
            Ok(CheckResult::Video {
                channel: 1,
                verdict: Verdict::NotEncrypted,
            }),
            None,
        );
        assert!(ok.result.is_ok());
        let wrong = outcome(
            Ok(CheckResult::Video {
                channel: 1,
                verdict: Verdict::CodeWrong,
            }),
            None,
        );
        assert!(wrong.result.unwrap_err().contains("не підійшов"));
        assert!(login_error(&E::VerificationRequired).contains("Додати з Hik-Connect"));
        assert!(login_error(&E::WrongCredentials).contains("не підходить"));
    }

    #[test]
    fn without_session_or_password_asks_to_sign_in() {
        let o = run(
            Request {
                account: "user@example.com".into(),
                feature_code: "f".repeat(32),
                api: None,
                serial: "SN1".into(),
                code: None,
                session: None,
                password: None,
                store_error: None,
            },
            CheckOptions::default(),
        );
        assert!(o.result.unwrap_err().contains("не ввійшов"));
        assert!(o.session.is_none());
    }
}
