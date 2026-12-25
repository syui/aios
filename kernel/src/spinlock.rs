// 割り込みを止めて取るスピンロック。aios のカーネルはふつう割り込みを止めたまま走る (開けるのは、スケジューラが
// 割り込みを待つときだけ: proc.rs) ので、止めるのも戻すのも、開いていたときだけ。DAIF に書くと QEMU の TCG では
// そこで訳した命令のかたまりが終わるので重く (msr daif で 70〜130 ns)、取って放す 160〜270 ns の 8 割がこれだった
use crate::arch::{intr_restore, intr_save};
use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, Ordering};

pub struct SpinLock<T> {
    locked: AtomicBool,
    data: UnsafeCell<T>,
}

unsafe impl<T: Send> Sync for SpinLock<T> {}

pub struct Guard<'a, T> {
    lock: &'a SpinLock<T>,
    daif: u64,
}

impl<T> SpinLock<T> {
    pub const fn new(data: T) -> Self {
        Self { locked: AtomicBool::new(false), data: UnsafeCell::new(data) }
    }

    pub fn lock(&self) -> Guard<'_, T> {
        let daif = intr_save();
        let mut w = crate::lastwords::Wait::new();
        while self
            .locked
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            w.spin();
        }
        Guard { lock: self, daif }
    }

    /// 持っている CPU がもう動かないときに外す (カーネルが落ちたあとの lastwords.rs だけ)
    pub fn force_unlock(&self) {
        self.locked.store(false, Ordering::SeqCst);
    }

    /// 取れたら Some (取れなければ待たない。println のように、どこからでも呼ばれるところ用)
    // [lockless]
    pub fn try_lock(&self) -> Option<Guard<'_, T>> {
        let daif = intr_save();
        if self.locked.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_ok() {
            Some(Guard { lock: self, daif })
        } else {
            intr_restore(daif);
            None
        }
    }
}

impl<T> Deref for Guard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        unsafe { &*self.lock.data.get() }
    }
}

impl<T> DerefMut for Guard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.lock.data.get() }
    }
}

impl<T> Drop for Guard<'_, T> {
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        intr_restore(self.daif);
    }
}
