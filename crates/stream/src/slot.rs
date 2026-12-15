//! Слот «останній кадр»: воркер кладе кадр, рендер забирає найновіший.
//!
//! Черги немає: новий кадр замінює той, який ще не забрали, і старий рахується відкинутим.
//! Так повільний рендер не накопичує затримку, а пам'ять обмежена одним кадром на потік.
//! Обмін — через [`arc_swap::ArcSwapOption`], без блокувань.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use arc_swap::ArcSwapOption;

/// Кадр у слоті з порядковим номером публікації (з 1).
#[derive(Debug)]
pub struct Stamped<T> {
    pub seq: u64,
    pub frame: T,
}

type Notify = Box<dyn Fn() + Send + Sync>;

/// Слот на один кадр для одного виробника і одного споживача.
///
/// Кількох споживачів слот теж не зламає, але кожен кадр дістанеться лише одному з них.
pub struct FrameSlot<T> {
    current: ArcSwapOption<Stamped<T>>,
    published: AtomicU64,
    taken: AtomicU64,
    dropped: AtomicU64,
    notify: Option<Notify>,
}

impl<T> Default for FrameSlot<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> FrameSlot<T> {
    pub fn new() -> Self {
        Self {
            current: ArcSwapOption::empty(),
            published: AtomicU64::new(0),
            taken: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            notify: None,
        }
    }

    /// Слот, який після кожної публікації викликає `notify` у потоці воркера,
    /// наприклад щоб розбудити цикл подій вікна (`EventLoopProxy::send_event`).
    /// Колбек має бути швидким і не блокувати.
    pub fn with_notify(notify: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            notify: Some(Box::new(notify)),
            ..Self::new()
        }
    }

    /// Покласти новий кадр. Якщо попередній ще не забрали, він рахується відкинутим.
    pub fn publish(&self, frame: T) {
        let seq = self.published.fetch_add(1, Ordering::Relaxed) + 1;
        let previous = self.current.swap(Some(Arc::new(Stamped { seq, frame })));
        if previous.is_some() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        if let Some(notify) = &self.notify {
            notify();
        }
    }

    /// Забрати найновіший кадр, якщо після попереднього виклику з'явився новий.
    pub fn take(&self) -> Option<Arc<Stamped<T>>> {
        let frame = self.current.swap(None);
        if frame.is_some() {
            self.taken.fetch_add(1, Ordering::Relaxed);
        }
        frame
    }

    /// Скільки кадрів опубліковано.
    pub fn published(&self) -> u64 {
        self.published.load(Ordering::Relaxed)
    }

    /// Скільки кадрів забрано.
    pub fn taken(&self) -> u64 {
        self.taken.load(Ordering::Relaxed)
    }

    /// Скільки кадрів замінено новішими, перш ніж їх забрали.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;
    use std::thread;

    #[test]
    fn empty_slot() {
        let slot = FrameSlot::<u32>::new();
        assert!(slot.take().is_none());
        assert_eq!((slot.published(), slot.taken(), slot.dropped()), (0, 0, 0));
    }

    #[test]
    fn keeps_only_latest() {
        let slot = FrameSlot::new();
        slot.publish("a");
        slot.publish("b");
        slot.publish("c");
        let got = slot.take().unwrap();
        assert_eq!((got.seq, got.frame), (3, "c"));
        assert!(slot.take().is_none(), "той самий кадр двічі");
        assert_eq!((slot.published(), slot.taken(), slot.dropped()), (3, 1, 2));
    }

    #[test]
    fn notifies_on_publish() {
        let calls = Arc::new(AtomicUsize::new(0));
        let c = calls.clone();
        let slot = FrameSlot::with_notify(move || {
            c.fetch_add(1, Ordering::Relaxed);
        });
        slot.publish(1);
        slot.publish(2);
        assert_eq!(calls.load(Ordering::Relaxed), 2);
    }

    /// Виробник і споживач у різних потоках: номери кадрів у споживача строго ростуть,
    /// вміст відповідає номеру, жоден кадр не губиться без обліку.
    #[test]
    fn concurrent_producer_consumer() {
        const N: u64 = 200_000;
        let slot = Arc::new(FrameSlot::new());
        let producer = {
            let slot = slot.clone();
            thread::spawn(move || {
                for i in 1..=N {
                    slot.publish(i);
                }
            })
        };
        let mut last = 0u64;
        let mut received = 0u64;
        while last < N {
            if let Some(f) = slot.take() {
                assert!(f.seq > last, "порядок порушено: {} після {last}", f.seq);
                assert_eq!(f.frame, f.seq, "вміст не відповідає номеру");
                last = f.seq;
                received += 1;
            } else if producer.is_finished() && slot.published() == N && last < N {
                // Останній кадр уже має бути в слоті.
                let f = slot.take().expect("останній кадр загубився");
                assert_eq!(f.seq, N);
                last = N;
                received += 1;
            } else {
                thread::yield_now();
            }
        }
        producer.join().unwrap();
        assert_eq!(slot.published(), N);
        assert_eq!(slot.taken(), received);
        assert_eq!(
            slot.taken() + slot.dropped(),
            N,
            "облік кадрів не сходиться"
        );
    }
}
