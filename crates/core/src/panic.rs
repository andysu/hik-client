//! Перехоплення паніки у фонових потоках (Фаза 12.2): паніка одного воркера не повинна
//! зупиняти застосунок чи залишати інтерфейс чекати на результат, що не прийде.
//! Подробиці (місце, потік) записує в журнал гачок паніки застосунку.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};

/// Текст паніки з її значення (`panic!("…")` дає `&str` або `String`).
pub fn message(payload: &(dyn Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|s| (*s).to_string())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "невідома паніка".into())
}

/// Виконати `f`; паніку повернути як `Err` з її текстом.
///
/// Стан, який `f` змінювала через посилання, після паніки може бути неузгодженим:
/// викликач відкидає його або починає роботу заново (перепідключення).
pub fn catch<T>(f: impl FnOnce() -> T) -> Result<T, String> {
    catch_unwind(AssertUnwindSafe(f)).map_err(|p| message(p.as_ref()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panic_becomes_error_with_text() {
        // Тихий гачок, щоб тест не засмічував вивід.
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(|_| {}));
        let s = catch(|| -> u32 { panic!("зламано {}", 7) });
        let r = catch(|| -> u32 { std::panic::panic_any(42u8) });
        std::panic::set_hook(previous);
        assert_eq!(s, Err("зламано 7".into()));
        assert_eq!(r, Err("невідома паніка".into()));
        assert_eq!(catch(|| 5), Ok(5));
    }
}
