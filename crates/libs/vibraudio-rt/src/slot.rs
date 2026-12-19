//! Слот для передачи состояния потока в аудио-callback (воркле́т, RT-поток).
//!
//! RT-сторона берёт слот через `try_lock` и **никогда не блокируется**: если
//! управляющий поток прямо сейчас меняет слот, callback получает [`SlotRun::Busy`]
//! и отдаёт тишину. Управляющая сторона меняет слот коротким спином (на web
//! `Atomics.wait` в главном потоке запрещён, поэтому `lock()` использовать нельзя).

use std::sync::{
    Mutex, TryLockError,
    atomic::{AtomicBool, Ordering},
};
use vibraudio_core::{Error, Result};

/// Результат попытки выполнить RT-код над слотом.
#[derive(Debug, PartialEq, Eq)]
pub enum SlotRun<R> {
    /// Слот пуст (поток не запущен).
    Empty,
    /// Слот занят управляющей стороной — callback должен отдать тишину.
    Busy,
    Ran(R),
}

pub struct Slot<T> {
    state: Mutex<Option<T>>,
    /// Слот закрыт: RT-сторона сразу видит `Empty`, не трогая состояние. Выставляется
    /// `clear()` ДО попытки забрать состояние, поэтому остановка действует мгновенно,
    /// даже если callback как раз выполняется.
    closed: AtomicBool,
}

const CONTROL_SPINS: u32 = 1_000_000;

impl<T> Slot<T> {
    pub const fn new() -> Self {
        Self {
            state: Mutex::new(None),
            closed: AtomicBool::new(true),
        }
    }

    /// Положить состояние. `AlreadyRunning`, если слот уже открыт.
    /// Закрытый слот с недоосвобождённым старым состоянием просто перезаписывается.
    pub fn install(&self, value: T) -> Result<()> {
        if !self.closed.load(Ordering::Acquire) {
            return Err(Error::AlreadyRunning);
        }
        self.control(|slot| *slot = Some(value))?;
        self.closed.store(false, Ordering::Release);
        Ok(())
    }

    /// Атомарно подменить состояние: RT-сторона не видит «пустого» окна между старым и новым.
    /// Старое состояние дропается здесь, на управляющем потоке. `Err`, если слот не удалось
    /// захватить за лимит спинов (новое состояние в этом случае дропается, слот не меняется).
    pub fn replace(&self, value: T) -> Result<Option<T>> {
        let old = self.control(|slot| slot.replace(value))?;
        self.closed.store(false, Ordering::Release);
        Ok(old)
    }

    /// Закрыть слот и освободить состояние. Закрытие мгновенное; состояние
    /// дропается здесь (на управляющем потоке), как только callback его отпустит.
    /// Если callback завис дольше лимита спинов, состояние останется до следующего
    /// `install`, но RT-сторона его уже не использует.
    pub fn clear(&self) {
        self.closed.store(true, Ordering::Release);
        let _ = self.control(|slot| slot.take());
    }

    /// RT-сторона: не блокируется, не аллоцирует.
    pub fn run<R>(&self, f: impl FnOnce(&mut T) -> R) -> SlotRun<R> {
        if self.closed.load(Ordering::Acquire) {
            return SlotRun::Empty;
        }
        match self.state.try_lock() {
            Ok(mut g) => match g.as_mut() {
                Some(v) => SlotRun::Ran(f(v)),
                None => SlotRun::Empty,
            },
            Err(TryLockError::WouldBlock) => SlotRun::Busy,
            Err(TryLockError::Poisoned(p)) => match p.into_inner().as_mut() {
                Some(v) => SlotRun::Ran(f(v)),
                None => SlotRun::Empty,
            },
        }
    }

    fn control<R>(&self, f: impl FnOnce(&mut Option<T>) -> R) -> Result<R> {
        for _ in 0..CONTROL_SPINS {
            match self.state.try_lock() {
                Ok(mut g) => return Ok(f(&mut g)),
                Err(TryLockError::Poisoned(p)) => return Ok(f(&mut p.into_inner())),
                Err(TryLockError::WouldBlock) => std::hint::spin_loop(),
            }
        }
        Err(Error::InvalidConfig)
    }
}

impl<T> Default for Slot<T> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::Duration;

    #[test]
    fn empty_install_run_clear() {
        let slot = Slot::<u32>::new();
        assert_eq!(slot.run(|v| *v), SlotRun::Empty);
        slot.install(7).unwrap();
        assert_eq!(slot.run(|v| *v), SlotRun::Ran(7));
        assert!(matches!(slot.install(8), Err(Error::AlreadyRunning)));
        slot.clear();
        assert_eq!(slot.run(|v| *v), SlotRun::Empty);
        slot.install(9).unwrap(); // после clear снова можно
    }

    #[test]
    fn replace_swaps_without_an_empty_window() {
        let slot = Arc::new(Slot::<u32>::new());
        slot.install(1).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let (s2, st) = (Arc::clone(&slot), Arc::clone(&stop));
        let rt = std::thread::spawn(move || {
            let mut empties = 0u64;
            while !st.load(Ordering::Relaxed) {
                if let SlotRun::Empty = s2.run(|_| ()) {
                    empties += 1;
                }
                std::thread::yield_now();
            }
            empties
        });
        for i in 2..2_000u32 {
            assert!(slot.replace(i).unwrap().is_some());
        }
        stop.store(true, Ordering::Relaxed);
        assert_eq!(
            rt.join().unwrap(),
            0,
            "RT не должен видеть пустой слот при replace"
        );
        assert_eq!(slot.run(|v| *v), SlotRun::Ran(1_999));
    }

    #[test]
    fn run_reports_busy_instead_of_blocking() {
        let slot = Arc::new(Slot::<u32>::new());
        slot.install(1).unwrap();
        let (s2, started) = (Arc::clone(&slot), Arc::new(AtomicBool::new(false)));
        let st = Arc::clone(&started);
        let t = std::thread::spawn(move || {
            s2.run(|_| {
                st.store(true, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(100));
            })
        });
        while !started.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
        let t0 = std::time::Instant::now();
        assert_eq!(slot.run(|v| *v), SlotRun::Busy);
        assert!(
            t0.elapsed() < Duration::from_millis(20),
            "RT-вызов не должен ждать"
        );
        t.join().unwrap();
    }

    #[test]
    fn clear_takes_effect_immediately_even_during_a_callback() {
        let slot = Arc::new(Slot::<u32>::new());
        slot.install(1).unwrap();
        let (s2, started) = (Arc::clone(&slot), Arc::new(AtomicBool::new(false)));
        let st = Arc::clone(&started);
        let t = std::thread::spawn(move || {
            s2.run(|_| {
                st.store(true, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(150));
            })
        });
        while !started.load(Ordering::SeqCst) {
            std::thread::yield_now();
        }
        slot.clear(); // callback ещё идёт, но слот уже закрыт для следующих вызовов
        assert_eq!(slot.run(|v| *v), SlotRun::Empty);
        t.join().unwrap();
        slot.install(2).unwrap(); // повторный запуск допустим
        assert_eq!(slot.run(|v| *v), SlotRun::Ran(2));
    }

    #[test]
    fn state_is_dropped_on_control_side_not_in_callback() {
        struct D(Arc<AtomicBool>, std::thread::ThreadId);
        impl Drop for D {
            fn drop(&mut self) {
                assert_eq!(
                    std::thread::current().id(),
                    self.1,
                    "drop только на управляющем потоке"
                );
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let dropped = Arc::new(AtomicBool::new(false));
        let slot = Slot::<D>::new();
        slot.install(D(Arc::clone(&dropped), std::thread::current().id()))
            .unwrap();
        assert!(matches!(slot.run(|_| ()), SlotRun::Ran(())));
        slot.clear();
        assert!(dropped.load(Ordering::SeqCst));
    }

    #[test]
    fn stress_callback_vs_reinstall_never_deadlocks_or_panics() {
        let slot = Arc::new(Slot::<u64>::new());
        let stop = Arc::new(AtomicBool::new(false));
        let ran = Arc::new(AtomicU64::new(0));
        let (s2, st, r2) = (Arc::clone(&slot), Arc::clone(&stop), Arc::clone(&ran));
        let rt = std::thread::spawn(move || {
            while !st.load(Ordering::Relaxed) {
                if let SlotRun::Ran(()) = s2.run(|v| *v += 1) {
                    r2.fetch_add(1, Ordering::Relaxed);
                }
                std::thread::yield_now();
            }
        });
        for i in 0..2000u64 {
            slot.install(i).unwrap();
            std::thread::yield_now();
            slot.clear();
        }
        stop.store(true, Ordering::Relaxed);
        rt.join().unwrap();
        assert_eq!(slot.run(|v| *v), SlotRun::Empty);
    }
}
