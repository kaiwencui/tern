//! The lock Tern's core keeps each engine behind: a data lock
//! that guards the value, and a turn lock that guards nothing and lets the
//! threads other than the parser queue among themselves.

use parking_lot::{Mutex, MutexGuard};

/// A value behind a data lock, with a separate turn lock.
pub struct TurnLock<T> {
    data: Mutex<T>,
    turn: Mutex<()>,
}

impl<T> TurnLock<T> {
    pub const fn new(value: T) -> TurnLock<T> {
        TurnLock {
            data: Mutex::new(value),
            turn: Mutex::new(()),
        }
    }

    /// Waits until no one else holds the data lock; the guard gives the
    /// value until it is dropped.
    pub fn lock(&self) -> MutexGuard<'_, T> {
        self.data.lock()
    }

    /// Waits until no one else holds the turn lock. Holding it means being
    /// the next to take the data lock among those who take turns; it does
    /// not lock the data.
    pub fn take_turn(&self) -> MutexGuard<'_, ()> {
        self.turn.lock()
    }
}

/// Locks a standard mutex, ignoring poisoning.
pub fn lock_ignoring_poison<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    static GLOBAL: TurnLock<u32> = TurnLock::new(7);

    #[test]
    fn const_construction_and_access() {
        *GLOBAL.lock() += 1;
        assert_eq!(*GLOBAL.lock(), 8);
    }

    #[test]
    fn the_two_locks_are_independent() {
        let l = TurnLock::new(1);
        let turn = l.take_turn();
        *l.lock() = 2;
        drop(turn);
        let data = l.lock();
        let _turn = l.take_turn();
        assert_eq!(*data, 2);
    }

    #[test]
    fn data_lock_excludes_other_threads() {
        let l = Arc::new(TurnLock::new(0u64));
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let l = l.clone();
                std::thread::spawn(move || {
                    for _ in 0..1000 {
                        let _t = l.take_turn();
                        *l.lock() += 1;
                    }
                })
            })
            .collect();
        for _ in 0..1000 {
            *l.lock() += 1;
        }
        for t in threads {
            t.join().ok();
        }
        assert_eq!(*l.lock(), 5000);
    }

    #[test]
    fn turn_holders_queue_while_the_data_is_free() {
        let l = Arc::new(TurnLock::new(()));
        let first = l.take_turn();
        let entered = Arc::new(AtomicBool::new(false));
        let t = {
            let (l, entered) = (l.clone(), entered.clone());
            std::thread::spawn(move || {
                let _t = l.take_turn();
                entered.store(true, Ordering::SeqCst);
            })
        };
        std::thread::sleep(Duration::from_millis(20));
        assert!(!entered.load(Ordering::SeqCst));
        drop(l.lock());
        drop(first);
        t.join().ok();
        assert!(entered.load(Ordering::SeqCst));
    }

    #[test]
    fn a_panicking_holder_does_not_poison() {
        let l = Arc::new(TurnLock::new(5));
        let l2 = l.clone();
        let _ = std::thread::spawn(move || {
            let _g = l2.lock();
            panic!("holder panics");
        })
        .join();
        assert_eq!(*l.lock(), 5);
        let m = std::sync::Mutex::new(3);
        let _ = std::panic::catch_unwind(|| {
            let _g = m.lock();
            panic!("poison it");
        });
        assert_eq!(*lock_ignoring_poison(&m), 3);
    }
}
