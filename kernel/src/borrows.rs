// 試し用のビルド (AIOS_YIELD=1) だけの RefCell: スレッドごとに、いま借りているところを覚える。借りたままユーザーのメモリを写すか
// (debug::uaccess_yield)、眠ると (proc::sched)、そのあいだに来たほかの人の borrow_mut で機械ごと止まる。写す相手が FUSE のファイルを
// 写したページなら、ふつうの人がいつでも眠らせられる。前は、ちょうど 2 人が重なるまで見つからなかった。ここでは、借りた
// ところと写した (眠った) ところの組を、はじめの 1 度だけ知らせる (test/fuzz.py と test/x86-vm.py が見る)。
// ふつうのビルドの crate::cell::RefCell は core のものそのもの
use crate::proc::NPROC;
use core::cell::{BorrowError, BorrowMutError};
use core::ops::{Deref, DerefMut};
use core::panic::Location;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicPtr, AtomicUsize, Ordering::Relaxed};

const DEPTH: usize = 8;
type At = Location<'static>;
/// スレッドの表の番号ごとの、いま借りているところ
static HELD: [[AtomicPtr<At>; DEPTH]; NPROC] = [const { [const { AtomicPtr::new(null_mut()) }; DEPTH] }; NPROC];
/// もう知らせた組
static TOLD: [AtomicUsize; 1024] = [const { AtomicUsize::new(0) }; 1024];

/// 借りているしるし
struct Mark(Option<&'static AtomicPtr<At>>);

impl Mark {
    #[track_caller]
    fn new() -> Mark {
        let at = Location::caller() as *const At as *mut At;
        let free = |h: &&AtomicPtr<At>| h.compare_exchange(null_mut(), at, Relaxed, Relaxed).is_ok();
        Mark(crate::proc::cur_index().and_then(|i| HELD[i].iter().find(free)))
    }
}

impl Drop for Mark {
    fn drop(&mut self) {
        if let Some(h) = self.0 {
            h.store(null_mut(), Relaxed);
        }
    }
}

/// いまのスレッドが何か借りていれば、知らせて true (what は、しようとしていること)
pub fn check(what: &str) -> bool {
    let Some(i) = crate::proc::cur_index() else { return false };
    let mut any = false;
    for h in &HELD[i] {
        let p = h.load(Relaxed);
        if p.is_null() {
            continue;
        }
        any = true;
        let who = crate::heap::callers_from(1);
        // 組の鍵: 借りたところと、呼んだ関数の並び
        let key = who.iter().take(5).fold(p as usize, |k, a| k.rotate_left(9) ^ a) | 1;
        let new = TOLD.iter().find_map(|t| match t.compare_exchange(0, key, Relaxed, Relaxed) {
            Ok(_) => Some(true),
            Err(k) => (k == key).then_some(false),
        });
        if new == Some(true) {
            // SAFETY: 'static の Location
            crate::println!("borrowed: {} while {} is held: {:#x?}", what, unsafe { &*p }, who);
        }
    }
    any
}

/// 眠るかもしれないところ (cell::may_sleep)。眠れないとき (noio、awake、起動のとちゅう) は、眠らない道を通るので見ない
pub fn may_sleep(what: &str) {
    if crate::smp::holding() && crate::proc::try_current().is_some() && !crate::proc::noio_on() && !crate::proc::awake_on() {
        check(what);
    }
}

pub struct RefCell<T: ?Sized>(core::cell::RefCell<T>);

pub struct Ref<'b, T: ?Sized>(core::cell::Ref<'b, T>, Mark);

pub struct RefMut<'b, T: ?Sized>(core::cell::RefMut<'b, T>, Mark);

impl<T> RefCell<T> {
    pub const fn new(v: T) -> Self {
        RefCell(core::cell::RefCell::new(v))
    }

    pub fn into_inner(self) -> T {
        self.0.into_inner()
    }

    #[track_caller]
    pub fn replace(&self, v: T) -> T {
        self.0.replace(v)
    }
}

impl<T: Default> RefCell<T> {
    #[track_caller]
    pub fn take(&self) -> T {
        self.0.take()
    }
}

impl<T: Default> Default for RefCell<T> {
    fn default() -> Self {
        RefCell::new(T::default())
    }
}

impl<T: ?Sized> RefCell<T> {
    #[track_caller]
    pub fn borrow(&self) -> Ref<'_, T> {
        Ref(self.0.borrow(), Mark::new())
    }

    #[track_caller]
    pub fn borrow_mut(&self) -> RefMut<'_, T> {
        RefMut(self.0.borrow_mut(), Mark::new())
    }

    #[track_caller]
    pub fn try_borrow(&self) -> Result<Ref<'_, T>, BorrowError> {
        Ok(Ref(self.0.try_borrow()?, Mark::new()))
    }

    #[track_caller]
    pub fn try_borrow_mut(&self) -> Result<RefMut<'_, T>, BorrowMutError> {
        Ok(RefMut(self.0.try_borrow_mut()?, Mark::new()))
    }

    pub fn as_ptr(&self) -> *mut T {
        self.0.as_ptr()
    }

    pub fn get_mut(&mut self) -> &mut T {
        self.0.get_mut()
    }
}

impl<'b, T: ?Sized> Ref<'b, T> {
    pub fn map<U: ?Sized>(r: Ref<'b, T>, f: impl FnOnce(&T) -> &U) -> Ref<'b, U> {
        Ref(core::cell::Ref::map(r.0, f), r.1)
    }
}

impl<'b, T: ?Sized> RefMut<'b, T> {
    pub fn map<U: ?Sized>(r: RefMut<'b, T>, f: impl FnOnce(&mut T) -> &mut U) -> RefMut<'b, U> {
        RefMut(core::cell::RefMut::map(r.0, f), r.1)
    }
}

impl<T: ?Sized> Deref for Ref<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: ?Sized> Deref for RefMut<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: ?Sized> DerefMut for RefMut<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        &mut self.0
    }
}

impl<T: ?Sized + core::fmt::Display> core::fmt::Display for Ref<'_, T> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        self.0.fmt(f)
    }
}
