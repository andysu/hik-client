//! Перемикання мови (14.L) — окремим тестовим процесом: мова глобальна, і тест, що
//! ставить англійську, не має впливати на тести з українськими текстами.

use hikview_core::lang::{self, Lang, tr};
use hikview_core::trf;

#[test]
fn switch() {
    lang::set(Lang::En);
    assert_eq!(tr("так", "yes"), "yes");
    let n = 2;
    assert_eq!(trf!("канал {n}", "channel {n}"), "channel 2");
    assert_eq!(trf!("{} з {}", "{} of {}", 1, n), "1 of 2");
    lang::set(Lang::Uk);
    assert_eq!(tr("так", "yes"), "так");
    assert_eq!(trf!("канал {n}", "channel {n}"), "канал 2");
}
