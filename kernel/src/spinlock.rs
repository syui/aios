// 割り込みを止めて取るスピンロック。aios のカーネルはふつう割り込みを止めたまま走る (開けるのは、スケジューラが
// 割り込みを待つときだけ: proc.rs) ので、止めるのも戻すのも、開いていたときだけ。DAIF に書くと QEMU の TCG では
// そこで訳した命令のかたまりが終わるので重く (msr daif で 70〜130 ns)、取って放す 160〜270 ns の 8 割がこれだった
use crate::arch::{intr_restore, intr_save};
use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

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

    /// すぐ取れるときの短い道は呼んだところに広げ、待つ道だけを外に置く (下の rlock と wlock も)。コンパイラにまかせると、まわりを
    /// 少し変えただけで呼び出しになったりならなかったりして、ext4 の pwrite が 150 ns か 190 ns かがそれで変わった
    #[inline]
    pub fn lock(&self) -> Guard<'_, T> {
        let daif = intr_save();
        if self.locked.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
            self.lock_slow();
        }
        Guard { lock: self, daif }
    }

    #[cold]
    fn lock_slow(&self) {
        let mut w = crate::lastwords::Wait::new();
        while self.locked.compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
            w.spin();
        }
    }

    /// 持っている CPU がもう動かないときに外す (カーネルが落ちたあとの lastwords.rs だけ)
    pub fn force_unlock(&self) {
        self.locked.store(false, Ordering::Release);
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
    #[inline]
    fn drop(&mut self) {
        self.lock.locked.store(false, Ordering::Release);
        intr_restore(self.daif);
    }
}

/// 読む人は何人でもいっしょに、書く人はひとりで持つ、回るロック (割り込みを止めて取る)。書く人が待っていれば、あとから来た読む人は
/// 待つ (読む人が次々に来ても、書く人が入れる)。同じものを重ねて取らないこと (読むのも)。眠らないこと
pub struct RwSpin<T> {
    /// 読んでいる人の数と、WRITER と WANTED
    state: AtomicU32,
    data: UnsafeCell<T>,
}

unsafe impl<T: Send + Sync> Sync for RwSpin<T> {}

const WRITER: u32 = 1 << 31;
const WANTED: u32 = 1 << 30;

impl<T> RwSpin<T> {
    pub const fn new(data: T) -> Self {
        Self { state: AtomicU32::new(0), data: UnsafeCell::new(data) }
    }

    // [lockless]
    #[inline]
    pub fn rlock(&self) -> RGuard<'_, T> {
        let daif = intr_save();
        if self.state.compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed).is_err() {
            self.rlock_slow();
        }
        RGuard { lock: self, daif }
    }

    #[cold]
    // [lockless]
    fn rlock_slow(&self) {
        let mut w = crate::lastwords::Wait::new();
        loop {
            let s = self.state.load(Ordering::Relaxed);
            if s & (WRITER | WANTED) == 0 && self.state.compare_exchange_weak(s, s + 1, Ordering::Acquire, Ordering::Relaxed).is_ok() {
                return;
            }
            w.spin();
        }
    }

    // [lockless]
    #[inline]
    pub fn wlock(&self) -> WGuard<'_, T> {
        let daif = intr_save();
        if self.state.compare_exchange(0, WRITER, Ordering::Acquire, Ordering::Relaxed).is_err() {
            self.wlock_slow();
        }
        WGuard { lock: self, daif }
    }

    #[cold]
    // [lockless]
    fn wlock_slow(&self) {
        let mut w = crate::lastwords::Wait::new();
        loop {
            let s = self.state.load(Ordering::Relaxed);
            // だれもいなければ取る (待つ印も消す: ほかに待つ人は、また立てる)
            if s & !WANTED == 0 {
                if self.state.compare_exchange_weak(s, WRITER, Ordering::Acquire, Ordering::Relaxed).is_ok() {
                    return;
                }
            } else if s & WANTED == 0 {
                self.state.fetch_or(WANTED, Ordering::Relaxed);
            }
            w.spin();
        }
    }

    pub fn get_mut(&mut self) -> &mut T {
        self.data.get_mut()
    }
}

pub struct RGuard<'a, T> {
    lock: &'a RwSpin<T>,
    daif: u64,
}

impl<T> Deref for RGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        unsafe { &*self.lock.data.get() }
    }
}

impl<T> Drop for RGuard<'_, T> {
    // [lockless]
    fn drop(&mut self) {
        self.lock.state.fetch_sub(1, Ordering::Release);
        intr_restore(self.daif);
    }
}

pub struct WGuard<'a, T> {
    lock: &'a RwSpin<T>,
    daif: u64,
}

impl<T> Deref for WGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        unsafe { &*self.lock.data.get() }
    }
}

impl<T> DerefMut for WGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        unsafe { &mut *self.lock.data.get() }
    }
}

impl<T> Drop for WGuard<'_, T> {
    // [lockless]
    fn drop(&mut self) {
        self.lock.state.fetch_and(!WRITER, Ordering::Release);
        intr_restore(self.daif);
    }
}
