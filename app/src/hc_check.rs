//! Перевірка пристрою з Hik-Connect через ретранслятор (Фаза 11.9.1а).
//!
//! Сесія акаунта береться збережена; прострочена — оновлюється, інакше вхід збереженим
//! паролем. Код підтвердження (SMS чи e-mail) тут не запитується: для нього є вікно
//! «Додати з Hik-Connect». Виконується у фоновому потоці.

use hikview_hikconnect::relay::{self, CheckOptions, Relay, RelayError};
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
        E::VerificationRequired => "Hik-Connect просить код підтвердження: увійдіть в акаунт у \
                                    вікні «Додати з Hik-Connect»"
            .into(),
        E::WrongCredentials => "збережений пароль акаунта не підходить: увійдіть в акаунт у \
                                вікні «Додати з Hik-Connect»"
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

pub fn run(req: Request, opts: CheckOptions) -> Outcome {
    let mut cfg = Config::new(req.feature_code.clone());
    cfg.timeout = opts.timeout;
    if let Some(api) = &req.api {
        // Недовірену адресу з файлу не беремо: запит піде на типовий сервер.
        let _ = cfg.set_saved_api(api);
    }
    let mut client = match Client::new(cfg) {
        Ok(c) => c,
        Err(e) => {
            return Outcome {
                result: Err(e.to_string()),
                session: None,
            };
        }
    };
    let code = req.code.as_deref();
    // Сесія, оновлена до того, як знадобився вхід паролем: зберегти, якщо вхід не вдасться.
    let mut refreshed = None;
    if let Some(session) = req.session {
        // Прострочену сесію `Relay` оновлює сам; не вдалося — вхід паролем нижче.
        let relay = Relay::new(client, session);
        let r = relay::check(&relay, &req.serial, code, opts);
        let updated = relay.take_updated_session();
        match r {
            Err(RelayError::Api(E::SessionExpired)) => {
                refreshed = updated;
                client = relay.into_client();
            }
            r => return outcome(r, updated),
        }
    }
    let Some(password) = req.password else {
        let text = match req.store_error {
            Some(e) => format!(
                "сховище паролів недоступне ({e}): увійдіть в акаунт у вікні \
                                «Додати з Hik-Connect»"
            ),
            None => "акаунт Hik-Connect не ввійшов: увійдіть у вікні «Додати з Hik-Connect»".into(),
        };
        return Outcome {
            result: Err(text),
            session: refreshed,
        };
    };
    match client.login(&req.account, &password, None) {
        Ok(session) => {
            let relay = Relay::new(client, session.clone());
            let r = relay::check(&relay, &req.serial, code, opts);
            outcome(r, Some(relay.take_updated_session().unwrap_or(session)))
        }
        Err(e) => Outcome {
            result: Err(login_error(&e)),
            session: refreshed,
        },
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
