// NVIDIA の GPU のドライバの、aikernel の側 (AIOS_NVIDIA をつけてビルドしたカーネルだけ: build.rs の cfg(aios_nvidia))。
// 本体は NVIDIA のオープンなカーネルモジュールの、OS によらない 2 つの部品 (RM と画面の NVKMS: kernel/nvidia/build.sh が
// 建てる)。それが OS に求める関数は kernel/nvidia/ の C のつなぎ (NVIDIA のヘッダーで型を見てもらう) が持ち、カーネルの
// 中身の要るところだけ、ここの小さな口 (aios_nv_*: kernel/nvidia/aios.h と同じに) で。
//
// RM と NVKMS は、プロセス (かカーネルのスレッド) から、大きなロックを放して呼ぶ (smp::unlocked)。ロックは自前で持っている
// ので、眠って待つときだけ、ここで大きなロックを取る。待つところはみな 1 つの chan で、起きたらそれぞれ見なおす
//
// 割り込みは、カーネルのほかのところと同じく止めたまま走る。RM は長く走る (GSP を待つ) ので、大きなロックもスピンロックも
// 持たないところ (スピンロックを放したとき、待って回るとき) で、たまっているものを受ける (window)
//
// GPU があれば、起動のときに 1 つのスレッドで始める (aios.nvidia=off なら触らない)。aios.nvidia=test は、ロック、写し、列、タイマ、
// 割り込みと、2 つの部品の始めと終わりをたしかめるだけ
use crate::arch::vmap::{self, Cache};
use crate::file::{FileOps, FileRef, Kind};
use crate::memlayout::{PGSIZE, p2v, v2p};
use crate::smp::{MAXCPU, holding, id, lock, unlock, unlocked};
use crate::spinlock::SpinLock;
use alloc::alloc::{Layout, alloc, dealloc};
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};

unsafe extern "C" {
    fn aios_nv_version() -> *const c_char;
    fn aios_nv_start() -> *const c_char;
    fn aios_nv_stop();
    fn aios_nv_probe(dev: u64, minor: *mut u32) -> *const c_char;
    fn aios_nv_open(minor: u32, owner: *const c_void) -> *mut c_void;
    fn aios_nv_close(f: *mut c_void);
    fn aios_nv_ioctl(f: *mut c_void, cmd: u32, arg: u64) -> i64;
    fn aios_nv_poll(f: *mut c_void) -> u32;
    fn aios_nv_mmap(f: *mut c_void, n: u64, pa: *mut *const u64, hold: *mut *mut c_void) -> c_int;
    fn aios_nv_unhold(hold: *mut c_void);
}

// ---- 待つところとロック ----

/// 待つ人のいるところ (chan)。番地だけを使う
static WAITERS: u8 = 0;
/// この CPU がいま持っている RM のスピンロックの数 (持っているあいだは眠れない)
static SPINS: [AtomicU32; MAXCPU] = [const { AtomicU32::new(0) }; MAXCPU];
/// スピンロックの中で起こした: 放すときに起こす (起こすには大きなロックが要り、それを持つ人が同じスピンロックを待つかも
/// しれない)
static LATE: [AtomicBool; MAXCPU] = [const { AtomicBool::new(false) }; MAXCPU];
/// この CPU は GPU の割り込みの中にいる (プロセスに割りこんでいても、眠れない)
static ISR: [AtomicBool; MAXCPU] = [const { AtomicBool::new(false) }; MAXCPU];

fn chan() -> usize {
    &raw const WAITERS as usize
}

/// 大きなロックを持って f をする (持っていればそのまま)
fn locked<R>(f: impl FnOnce() -> R) -> R {
    if holding() {
        return f();
    }
    lock();
    let r = f();
    unlock();
    r
}

/// ready になるまで眠る。waiters は待つ人の数で、起こす人はこれが 0 でないときだけ起こす (wake): 待つ人は数えてから
/// ready を見なおし、起こす人は変えてから数を見るので (どちらも SeqCst)、起こしそこねない。intr ならシグナルでも戻る
fn wait(waiters: &AtomicU32, intr: bool, mut ready: impl FnMut() -> bool) {
    if ready() {
        return;
    }
    locked(|| {
        waiters.fetch_add(1, SeqCst);
        while !ready() {
            if !intr {
                crate::proc::sleep_nointr(chan());
            } else if crate::proc::sleep(chan()).is_err() {
                break;
            }
        }
        waiters.fetch_sub(1, SeqCst);
    });
}

/// wait と同じで、起動からの deadline ns まで (0 はいつまでも)
fn wait_until(waiters: &AtomicU32, deadline: u64, mut ready: impl FnMut() -> bool) {
    locked(|| {
        waiters.fetch_add(1, SeqCst);
        while !ready() && (deadline == 0 || crate::timer::uptime_ns() < deadline) {
            if crate::proc::sleep_until_ns(chan(), deadline).is_err() {
                break;
            }
        }
        waiters.fetch_sub(1, SeqCst);
    });
}

/// たまっている割り込みを受けてよいところなら受ける
fn window() {
    if aios_nv_may_sleep() != 0 && !holding() {
        crate::arch::intr_window();
    }
}

fn wake(waiters: &AtomicU32) {
    if waiters.load(SeqCst) == 0 {
        return;
    }
    if SPINS[id()].load(Relaxed) != 0 {
        LATE[id()].store(true, Relaxed);
        return;
    }
    locked(|| crate::proc::wakeup(chan()));
}

#[repr(C)]
struct Sem {
    count: AtomicI32,
    waiters: AtomicU32,
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_try_down(s: &Sem) -> c_int {
    s.count.fetch_update(SeqCst, SeqCst, |n| (n > 0).then(|| n - 1)).is_ok() as c_int
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_down(s: &Sem) {
    wait(&s.waiters, false, || aios_nv_try_down(s) != 0);
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_up(s: &Sem) {
    s.count.fetch_add(1, SeqCst);
    wake(&s.waiters);
}

/// 読む人は何人でも、書く人は 1 人 (Linux の rw_semaphore)
#[repr(C)]
struct Rw {
    /// 読んでいる人の数。-1 は書いている
    state: AtomicI32,
    /// 待っている書く人の数 (いるあいだ、新しい読む人は待つ: 書く人がいつまでも待たないように)
    writers: AtomicU32,
    waiters: AtomicU32,
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_try_read(l: &Rw) -> c_int {
    (l.writers.load(SeqCst) == 0 && l.state.fetch_update(SeqCst, SeqCst, |n| (n >= 0).then(|| n + 1)).is_ok()) as c_int
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_read(l: &Rw) {
    wait(&l.waiters, false, || aios_nv_try_read(l) != 0);
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_unread(l: &Rw) {
    if l.state.fetch_sub(1, SeqCst) == 1 {
        wake(&l.waiters);
    }
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_try_write(l: &Rw) -> c_int {
    l.state.compare_exchange(0, -1, SeqCst, SeqCst).is_ok() as c_int
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_write(l: &Rw) {
    l.writers.fetch_add(1, SeqCst);
    wait(&l.waiters, false, || aios_nv_try_write(l) != 0);
    l.writers.fetch_sub(1, SeqCst);
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_unwrite(l: &Rw) {
    l.state.store(0, SeqCst);
    wake(&l.waiters);
}

/// 1 度起これば、そのあとはだれも待たないできごと (Linux の completion と complete_all)
#[repr(C)]
struct Done {
    done: AtomicU32,
    waiters: AtomicU32,
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_wait(d: &Done) {
    wait(&d.waiters, true, || d.done.load(SeqCst) != 0);
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_complete(d: &Done) {
    d.done.store(1, SeqCst);
    wake(&d.waiters);
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_spin(l: &AtomicU32) -> u64 {
    let flags = crate::arch::intr_save();
    while l.compare_exchange_weak(0, 1, Acquire, Relaxed).is_err() {
        core::hint::spin_loop();
    }
    SPINS[id()].fetch_add(1, Relaxed);
    flags
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_unspin(l: &AtomicU32, flags: u64) {
    l.store(0, Release);
    if SPINS[id()].fetch_sub(1, Relaxed) == 1 && LATE[id()].swap(false, Relaxed) {
        locked(|| crate::proc::wakeup(chan()));
    }
    crate::arch::intr_restore(flags);
    window();
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_may_sleep() -> c_int {
    (SPINS[id()].load(Relaxed) == 0 && !ISR[id()].load(Relaxed) && crate::proc::cur_index().is_some()) as c_int
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_in_isr() -> c_int {
    ISR[id()].load(Relaxed) as c_int
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_yield() {
    if aios_nv_may_sleep() != 0 {
        locked(crate::proc::yield_now);
    }
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_sleep_us(us: u64) {
    let end = crate::timer::uptime_ns() + us * 1000;
    while crate::timer::uptime_ns() < end {
        // 眠れないところと、シグナルが来ていてすぐ起きるときは回る
        if us < 50 || aios_nv_may_sleep() == 0 || locked(|| crate::proc::sleep_until_ns(&raw const SPINS as usize, end)).is_err() {
            core::hint::spin_loop();
            window();
        }
    }
}

/// 眠らずに待つ (Linux の udelay)
#[unsafe(no_mangle)]
extern "C" fn aios_nv_spin_us(us: u64) {
    let end = crate::timer::uptime_ns() + us * 1000;
    while crate::timer::uptime_ns() < end {
        core::hint::spin_loop();
        window();
    }
}

// ---- あとでする仕事の列 ----

type Job = extern "C" fn(*mut c_void);

/// 列ごとに 1 つのスレッドが、入れた順にする。番号は aios.h の AIOS_NV_Q_*
struct Queue {
    list: SpinLock<VecDeque<(Job, usize)>>,
    added: AtomicU64,
    done: AtomicU64,
    waiters: AtomicU32,
}

const QUEUES: usize = 5;
static QUEUE: [Queue; QUEUES] = [const { Queue { list: SpinLock::new(VecDeque::new()), added: AtomicU64::new(0), done: AtomicU64::new(0), waiters: AtomicU32::new(0) } }; QUEUES];

/// どこからでも (割り込みとスピンロックの中も)
#[unsafe(no_mangle)]
extern "C" fn aios_nv_queue(q: u32, f: Job, data: *mut c_void) {
    let q = &QUEUE[q as usize];
    q.list.lock().push_back((f, data as usize));
    q.added.fetch_add(1, SeqCst);
    wake(&q.waiters);
}

/// ここまでに入れたものが終わるまで待つ
#[unsafe(no_mangle)]
extern "C" fn aios_nv_flush(q: u32) {
    let q = &QUEUE[q as usize];
    let n = q.added.load(SeqCst);
    wait(&q.waiters, false, || q.done.load(SeqCst) >= n);
}

extern "C" fn worker<const Q: usize>() -> ! {
    let q = &QUEUE[Q];
    loop {
        unlocked(|| {
            wait(&q.waiters, false, || q.added.load(SeqCst) != q.done.load(SeqCst));
            let job = q.list.lock().pop_front();
            if let Some((f, data)) = job {
                f(data as *mut c_void);
                q.done.fetch_add(1, SeqCst);
                wake(&q.waiters);
            }
        });
    }
}

// ---- タイマ ----

/// つなぎの struct aios_timer
#[repr(C)]
struct Timer {
    f: Job,
    data: *mut c_void,
}

struct Timers {
    /// (期限 (起動からの ns), Timer の番地)
    set: Vec<(u64, usize)>,
    /// いま呼んでいるもの (0 はない)
    running: usize,
}

static TIMERS: SpinLock<Timers> = SpinLock::new(Timers { set: Vec::new(), running: 0 });
/// 置くたびに増える (タイマのスレッドが期限を見なおす)
static TIMER_GEN: AtomicU64 = AtomicU64::new(0);
static TIMER_WAITERS: AtomicU32 = AtomicU32::new(0);
static TIMER_TID: AtomicU32 = AtomicU32::new(0);

/// ns たったら 1 度呼ぶ。置いてあれば、期限を置きなおす
#[unsafe(no_mangle)]
extern "C" fn aios_nv_timer_set(t: *const Timer, ns: u64) {
    let at = crate::timer::uptime_ns().saturating_add(ns).max(1);
    let mut g = TIMERS.lock();
    g.set.retain(|e| e.1 != t as usize);
    g.set.push((at, t as usize));
    drop(g);
    TIMER_GEN.fetch_add(1, SeqCst);
    wake(&TIMER_WAITERS);
}

/// 外す。呼んでいる途中なら、終わるまで待つ (Linux の hrtimer_cancel)
#[unsafe(no_mangle)]
extern "C" fn aios_nv_timer_cancel(t: *const Timer) {
    TIMERS.lock().set.retain(|e| e.1 != t as usize);
    if aios_nv_tid() == TIMER_TID.load(Relaxed) && aios_nv_in_isr() == 0 {
        return;
    }
    let idle = || TIMERS.lock().running != t as usize;
    if aios_nv_may_sleep() != 0 {
        wait(&TIMER_WAITERS, false, idle);
    } else {
        while !idle() {
            core::hint::spin_loop();
        }
    }
}

extern "C" fn timer_thread() -> ! {
    TIMER_TID.store(aios_nv_tid(), Relaxed);
    loop {
        unlocked(|| {
            let seen = TIMER_GEN.load(SeqCst);
            let mut g = TIMERS.lock();
            let first = g.set.iter().enumerate().min_by_key(|(_, e)| e.0).map(|(i, &e)| (i, e));
            match first {
                Some((i, (at, t))) if at <= crate::timer::uptime_ns() => {
                    g.set.swap_remove(i);
                    g.running = t;
                    drop(g);
                    // SAFETY: 外す (cancel) まで、つなぎが持っている
                    let t = unsafe { &*(t as *const Timer) };
                    (t.f)(t.data);
                    TIMERS.lock().running = 0;
                    wake(&TIMER_WAITERS);
                }
                _ => {
                    drop(g);
                    wait_until(&TIMER_WAITERS, first.map_or(0, |(_, e)| e.0), || TIMER_GEN.load(SeqCst) != seen);
                }
            }
        });
    }
}

// ---- 割り込み ----

static ISRS: SpinLock<Vec<(u32, Job, usize)>> = SpinLock::new(Vec::new());

/// 装置の MSI (なければ MSI-X の 1 つめ) を入れて、来たら f(data) を呼ぶ。f は割り込みの中で、大きなロックを持って。答えは割り込みの番号 (0 はない)
#[unsafe(no_mangle)]
extern "C" fn aios_nv_irq(dev: u64, f: Job, data: *mut c_void) -> u32 {
    let i = (dev as usize).wrapping_sub(1);
    locked(|| {
        let Some(irq) = crate::pci::msi(i).or_else(|| crate::pci::msix(i, 1).map(|v| v[0])) else { return 0 };
        ISRS.lock().push((irq, f, data as usize));
        crate::irqact::request(irq, isr);
        irq
    })
}

fn isr(irq: u32) {
    let Some((_, f, data)) = ISRS.lock().iter().find(|e| e.0 == irq).copied() else { return };
    ISR[id()].store(true, Relaxed);
    f(data as *mut c_void);
    ISR[id()].store(false, Relaxed);
}

// ---- メモリ ----

/// RM に渡したブロックの頭に、大きさを (返すときには番地しか来ない)
const HEAD: usize = 16;
/// RM と NVKMS が持っているバイトと、その数
static HELD: (AtomicUsize, AtomicUsize) = (AtomicUsize::new(0), AtomicUsize::new(0));
/// 装置にわたしたページ (aios_nv_pages) の、まだ返っていない数
static PAGES: AtomicUsize = AtomicUsize::new(0);

#[unsafe(no_mangle)]
extern "C" fn aios_nv_alloc(size: u64) -> *mut u8 {
    let Some(n) = (size as usize).checked_add(HEAD).filter(|&n| n <= isize::MAX as usize - HEAD) else { return core::ptr::null_mut() };
    let _f = crate::heap::fallible();
    // SAFETY: n は 0 でなく、Layout の決まりに合う
    let p = unsafe { alloc(Layout::from_size_align_unchecked(n, HEAD)) };
    if p.is_null() {
        return p;
    }
    HELD.0.fetch_add(n, Relaxed);
    HELD.1.fetch_add(1, Relaxed);
    unsafe {
        *(p as *mut usize) = n;
        p.add(HEAD)
    }
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_free(p: *mut u8) {
    if p.is_null() {
        return;
    }
    // SAFETY: aios_nv_alloc の渡したもの
    unsafe {
        let p = p.sub(HEAD);
        let n = *(p as *const usize);
        HELD.0.fetch_sub(n, Relaxed);
        HELD.1.fetch_sub(1, Relaxed);
        dealloc(p, Layout::from_size_align_unchecked(n, HEAD));
    }
}

/// 装置にわたす、続いた n ページ (0 にしてある)。答えは物理の番地 (0 は取れなかった)。IOMMU は使わないので、バスの番地も同じ
#[unsafe(no_mangle)]
extern "C" fn aios_nv_pages(n: u64) -> u64 {
    crate::kalloc::alloc_run(n as usize).map_or(0, |p| {
        PAGES.fetch_add(n as usize, Relaxed);
        v2p(p as usize) as u64
    })
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_put_pages(pa: u64, n: u64) {
    PAGES.fetch_sub(n as usize, Relaxed);
    for i in 0..n as usize {
        crate::kalloc::put(p2v(pa as usize + i * PGSIZE) as *mut u8);
    }
}

/// RAM の番地の、カーネルのふつうの写し
#[unsafe(no_mangle)]
extern "C" fn aios_nv_ram(pa: u64) -> *mut u8 {
    p2v(pa as usize) as *mut u8
}

/// f を、どの CPU の上でも 1 度ずつ (このスレッドがまわる)
fn each_cpu(f: fn()) {
    locked(|| {
        let old = crate::proc::current().affinity;
        for c in 0..crate::smp::online() {
            crate::proc::current().affinity = 1 << c;
            while id() != c {
                crate::proc::yield_now();
            }
            f();
        }
        crate::proc::current().affinity = old;
    });
}

fn map(n: usize, mode: u32, pa: impl Fn(usize) -> usize) -> *mut u8 {
    let c = match mode {
        0 => Cache::Back,
        1 => Cache::Combine,
        _ => Cache::Off,
    };
    let va = vmap::map(n, c, &pa).or_else(|| {
        // 窓を使いきった: 外したところを集めて、もう 1 度
        if aios_nv_may_sleep() == 0 {
            return None;
        }
        vmap::flush(each_cpu);
        vmap::map(n, c, &pa)
    });
    va.map_or(core::ptr::null_mut(), |v| v as *mut u8)
}

/// n ページ (pa[i] はばらばらでよい) を、つづいた番地に。mode は aios.h の AIOS_NV_*
#[unsafe(no_mangle)]
extern "C" fn aios_nv_map(pa: *const u64, n: u64, mode: u32) -> *mut u8 {
    map(n as usize, mode, |i| unsafe { *pa.add(i) } as usize)
}

/// つづいた物理の番地 [pa, pa + n ページ) を
#[unsafe(no_mangle)]
extern "C" fn aios_nv_map_range(pa: u64, n: u64, mode: u32) -> *mut u8 {
    map(n as usize, mode, |i| pa as usize + i * PGSIZE)
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_unmap(va: *mut u8, n: u64) {
    vmap::unmap(va as usize, n as usize);
}

// ---- ファイル (ファームウェア) ----

struct Blob {
    va: usize,
    pages: Vec<usize>,
}

/// ファイルをまるごと読む。答えは aios_nv_put_file に返すもの (読めなければ 0)、p に中身、len に大きさ
#[unsafe(no_mangle)]
extern "C" fn aios_nv_file(path: *const c_char, p: &mut *const u8, len: &mut u32) -> *mut Blob {
    let path = text(path);
    match locked(|| read_file(path)) {
        Ok((b, n)) => {
            (*p, *len) = (b.va as *const u8, n as u32);
            Box::into_raw(Box::new(b))
        }
        Err(e) => {
            println!("nvidia: {}: {}", path, e);
            core::ptr::null_mut()
        }
    }
}

fn read_file(path: &str) -> Result<(Blob, usize), i64> {
    let (_, ino) = crate::vfs::lookup("", path, true)?;
    let len = ino.meta().size as usize;
    let mut b = Blob { va: 0, pages: Vec::with_capacity(len.div_ceil(PGSIZE)) };
    let mut at = 0;
    let mut bad = 0;
    while at < len && bad == 0 {
        let Some(page) = crate::kalloc::alloc() else {
            bad = -12;
            break;
        };
        b.pages.push(v2p(page as usize));
        let buf = unsafe { core::slice::from_raw_parts_mut(page, PGSIZE.min(len - at)) };
        let mut k = 0;
        while k < buf.len() {
            match ino.read_at(at + k, &mut buf[k..]) {
                Ok(0) => bad = -5,
                Ok(n) => k += n,
                Err(e) => bad = e,
            }
            if bad != 0 {
                break;
            }
        }
        at += buf.len();
    }
    if bad == 0 {
        b.va = map(b.pages.len(), 0, |i| b.pages[i]) as usize;
        bad = if b.va == 0 { -12 } else { 0 };
    }
    if bad != 0 {
        drop_blob(b);
        return Err(bad);
    }
    Ok((b, len))
}

fn drop_blob(b: Blob) {
    if b.va != 0 {
        vmap::unmap(b.va, b.pages.len());
    }
    for pa in b.pages {
        crate::kalloc::put(p2v(pa) as *mut u8);
    }
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_put_file(b: *mut Blob) {
    if !b.is_null() {
        // SAFETY: aios_nv_file の渡したもの
        drop_blob(*unsafe { Box::from_raw(b) });
    }
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_user_top() -> u64 {
    crate::arch::paging::MAXVA as u64
}

// ---- /dev/nvidiactl と /dev/nvidiaN ----

const MAJOR: u32 = 195;
const CTL: u32 = 255;
const QUEUE_CLOSE: u32 = 4;

/// 開いたもの。中身はつなぎの struct file
struct NvFile {
    minor: u32,
    h: core::cell::Cell<*mut c_void>,
}

/// Linux の register_chrdev の open
fn open(minor: u32, _flags: u32) -> Option<Result<Kind, i64>> {
    // 閉じたものの片づけ (close_job) がみな終わってから: すぐ前に終わったプロセスの GPU のメモリが、もう空いているように
    let f = Rc::new(NvFile { minor, h: core::cell::Cell::new(core::ptr::null_mut()) });
    f.h.set(unlocked(|| {
        aios_nv_flush(QUEUE_CLOSE);
        unsafe { aios_nv_open(minor, Rc::as_ptr(&f) as *const c_void) }
    }));
    (!f.h.get().is_null()).then(|| Ok(Kind::Ops(f as Rc<dyn FileOps>)))
}

extern "C" fn close_job(h: *mut c_void) {
    // SAFETY: aios_nv_open の答えで、だれももう持っていない
    unsafe { aios_nv_close(h) };
}

impl Drop for NvFile {
    /// 最後の fd か写しか、RM の持っていた参照がなくなった。片づけは長く眠るので、ここではしない
    fn drop(&mut self) {
        if !self.h.get().is_null() {
            aios_nv_queue(QUEUE_CLOSE, close_job, self.h.get());
        }
    }
}

/// mmap の写し。あるあいだ、RM が返してもページは空かない
struct NvMap {
    _file: Rc<NvFile>,
    hold: *mut c_void,
}

impl Drop for NvMap {
    fn drop(&mut self) {
        // SAFETY: aios_nv_mmap の答え
        unsafe { aios_nv_unhold(self.hold) };
    }
}

impl FileOps for NvFile {
    fn describe(&self) -> String {
        if self.minor == CTL { "/dev/nvidiactl".into() } else { format!("/dev/nvidia{}", self.minor) }
    }
    fn opened(&self) -> bool {
        true
    }
    fn stat(&self) -> crate::file::Stat {
        crate::file::Stat::dev(crate::vfs::S_IFCHR | 0o666, (MAJOR as u64) << 8 | self.minor as u64)
    }
    fn mount(&self) -> (u64, bool) {
        crate::file::dev_mount(&self.describe())
    }
    fn can_rw(&self) -> (bool, bool) {
        (false, false)
    }
    fn poll_mask(&self) -> Option<u32> {
        // SAFETY: 開いているあいだは生きている (下の 2 つも)
        Some(unsafe { aios_nv_poll(self.h.get()) })
    }
    fn poll_keys(&self) -> Option<Vec<usize>> {
        Some(vec![self.h.get() as usize])
    }
    fn ioctl(&self, req: u64, arg: usize, _nonblock: bool) -> Option<Result<i64, i64>> {
        let h = self.h.get() as usize;
        let r = unlocked(|| unsafe { aios_nv_ioctl(h as *mut c_void, req as u32, arg as u64) });
        Some(if r < 0 { Err(r) } else { Ok(r) })
    }
    fn mmap_shared_only(&self) -> bool {
        true
    }
    /// すぐ前の ioctl (NV_ESC_RM_MAP_MEMORY など) が決めたものを写す
    fn mmap(&self, fr: &FileRef, off: usize, len: usize, _prot: u64) -> Option<Result<crate::vm::Backing, i64>> {
        const EINVAL: i64 = 22;
        if off != 0 {
            return Some(Err(-EINVAL));
        }
        let file = fr.borrow().kind.ops::<NvFile>()?;
        let n = len.div_ceil(PGSIZE);
        let (mut pa, mut hold) = (core::ptr::null(), core::ptr::null_mut());
        // SAFETY: 眠らない
        let r = unsafe { aios_nv_mmap(file.h.get(), n as u64, &mut pa, &mut hold) };
        if r < 0 {
            return Some(Err(r as i64));
        }
        let map = NvMap { _file: file, hold };
        // SAFETY: n 個あって、map があるあいだは変わらない
        let pages = unsafe { core::slice::from_raw_parts(pa, n) }.iter().map(|&p| aios_nv_ram(p)).collect();
        Some(Ok(crate::vm::Backing::Pages { pages: Rc::new(pages), off: 0, ro: r == 0, hold: Some(Rc::new(map)) }))
    }
}

/// いまのプロセスの fd が /dev/nvidia* なら、つなぎの struct file (put_fd まで閉じられない)
#[unsafe(no_mangle)]
extern "C" fn aios_nv_get_fd(fd: c_int) -> *mut c_void {
    locked(|| {
        let f = if fd < 0 { None } else { crate::proc::current().files().get(fd as u64).cloned() };
        let Some(f) = f.and_then(|f| f.borrow().kind.ops::<NvFile>()) else { return core::ptr::null_mut() };
        let h = f.h.get();
        core::mem::forget(f);
        h
    })
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_put_fd(owner: *const NvFile) {
    // SAFETY: get_fd が 1 つ数えておいたもの (owner は open の Rc の中身)
    locked(|| drop(unsafe { Rc::from_raw(owner) }));
}

/// いまのプロセスが /dev/nvidiaMINOR を開いているか
#[unsafe(no_mangle)]
extern "C" fn aios_nv_has_fd(minor: u32) -> c_int {
    let has = |f: &FileRef| f.borrow().kind.ops_ref::<NvFile>().is_some_and(|f| f.minor == minor);
    locked(|| crate::proc::current().files().fds.iter().flatten().any(|f| has(&f.file))) as c_int
}

extern "C" fn poll_job(f: *mut c_void) {
    locked(|| crate::proc::poll_wake(f as usize));
}

/// f を見張って poll で眠っているものを起こす (スピンロックの中なら、あとで)
#[unsafe(no_mangle)]
extern "C" fn aios_nv_poll_wake(f: *mut c_void) {
    if SPINS[id()].load(Relaxed) == 0 {
        poll_job(f);
    } else {
        aios_nv_queue(3, poll_job, f);
    }
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_copy_in(d: *mut u8, s: u64, n: u64) -> c_int {
    let d = unsafe { core::slice::from_raw_parts_mut(d, n as usize) };
    (n == 0 || locked(|| crate::proc::current().pt().copy_in(d, s as usize)).is_some()) as c_int
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_copy_out(d: u64, s: *const u8, n: u64) -> c_int {
    let s = unsafe { core::slice::from_raw_parts(s, n as usize) };
    (n == 0 || locked(|| crate::proc::current().pt().copy_out(d as usize, s)).is_some()) as c_int
}

// ---- 出すもの ----

/// 書きかけの行 (RM は 1 行を何度かに分けて出す)
static LINE: SpinLock<([u8; 512], usize)> = SpinLock::new(([0; 512], 0));

#[unsafe(no_mangle)]
extern "C" fn aios_nv_log(p: *const u8, n: usize) {
    let mut g = LINE.lock();
    let (b, at) = &mut *g;
    for &c in unsafe { core::slice::from_raw_parts(p, n) } {
        if c != b'\n' {
            b[*at] = c;
            *at += 1;
        }
        if c == b'\n' || *at == b.len() {
            if *at > 0 {
                println!("{}", b[..*at].utf8_chunks().next().map_or("", |c| c.valid()));
            }
            *at = 0;
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_panic(why: *const c_char) -> ! {
    panic!("nvidia: {}", text(why));
}

/// つなぎにまだないものが呼ばれた (その場所では 1 度だけ)
#[unsafe(no_mangle)]
extern "C" fn aios_nv_absent(name: *const c_char, said: &AtomicU8) {
    if said.swap(1, Relaxed) == 0 {
        println!("nvidia: {} is not there yet", text(name));
    }
}

fn text(p: *const c_char) -> &'static str {
    if p.is_null() {
        return "";
    }
    // SAFETY: C のほうの文字の定数
    unsafe { CStr::from_ptr(p) }.to_str().unwrap_or("?")
}

// ---- 時計、CPU、プロセス、起動 ----

#[unsafe(no_mangle)]
extern "C" fn aios_nv_uptime_ns() -> u64 {
    crate::timer::uptime_ns()
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_epoch_ns() -> u64 {
    crate::timer::epoch_ns()
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_counter_hz() -> u64 {
    crate::timer::freq()
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_cpus() -> u32 {
    crate::smp::online() as u32
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_cpu() -> u32 {
    id() as u32
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_random(p: *mut u8, n: usize) {
    crate::rand::fill(unsafe { core::slice::from_raw_parts_mut(p, n) });
}

/// いまのスレッド (自分のものだけを読むので、大きなロックは要らない)
fn me() -> Option<&'static crate::proc::Proc> {
    crate::proc::cur_index().map(|_| &*crate::proc::current())
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_tid() -> u32 {
    me().map_or(0, |p| p.pid)
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_pid() -> u32 {
    me().map_or(0, |p| p.tgid)
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_euid() -> u32 {
    me().map_or(0, |p| p.cred.euid)
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_is_kthread() -> c_int {
    me().is_some_and(|p| p.kthread) as c_int
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_capable(cap: u32) -> c_int {
    me().is_none_or(|p| locked(|| p.cred.capable(cap))) as c_int
}

/// s を p に (n バイトの入れもの。切って、終わりに 0)
fn put(s: &str, p: *mut u8, n: usize) {
    if n == 0 {
        return;
    }
    let b = unsafe { core::slice::from_raw_parts_mut(p, n) };
    let k = s.len().min(n - 1);
    b[..k].copy_from_slice(&s.as_bytes()[..k]);
    b[k] = 0;
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_comm(p: *mut u8, n: usize) {
    put(me().map_or("", |p| p.comm()), p, n);
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_release() -> *const u8 {
    concat!(env!("AIOS_RELEASE"), "\0").as_ptr()
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_arg(key: *const c_char, p: *mut u8, n: usize) -> c_int {
    let v = crate::dtb::arg(text(key));
    put(v.unwrap_or(""), p, n);
    v.is_some() as c_int
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_rsdp() -> u64 {
    crate::efi::runtime().acpi20
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_efi() -> c_int {
    (crate::efi::runtime().acpi20 != 0) as c_int
}

// ---- PCI ----

/// 装置の番号 + 1 (0 はない)
#[unsafe(no_mangle)]
extern "C" fn aios_nv_pci_find(domain: u32, bus: u32, slot: u32, func: u32) -> u64 {
    let same = |d: &crate::pci::Dev| (d.bus as u32, d.slot as u32, d.func as u32) == (bus, slot, func);
    crate::pci::devs().iter().position(|d| domain == 0 && same(d)).map_or(0, |i| i as u64 + 1)
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_pci_read(dev: u64, off: u32, size: u32) -> u32 {
    crate::pci::devs().get((dev as usize).wrapping_sub(1)).map_or(u32::MAX, |d| d.config_in(off as usize, size))
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_pci_write(dev: u64, off: u32, size: u32, v: u32) {
    if let Some(d) = crate::pci::devs().get((dev as usize).wrapping_sub(1)) {
        d.config_out(off as usize, size, v);
    }
}

/// つなぎの struct aios_pci
#[repr(C)]
struct PciInfo {
    vendor: u32,
    device: u32,
    subvendor: u32,
    subdevice: u32,
    class: u32,
    bus: u32,
    slot: u32,
    func: u32,
    /// メモリの BAR の物理の番地と大きさ (ほかは 0)
    bar: [u64; 6],
    size: [u64; 6],
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_pci_info(dev: u64, p: &mut PciInfo) {
    let d = &crate::pci::devs()[dev as usize - 1];
    let mem = |i: usize| Some(&d.res[i]).filter(|r| r.is_mem() && r.size() != 0);
    *p = PciInfo {
        vendor: d.vendor as u32,
        device: d.device as u32,
        subvendor: d.subvendor as u32,
        subdevice: d.subdevice as u32,
        class: d.class,
        bus: d.bus as u32,
        slot: d.slot as u32,
        func: d.func as u32,
        bar: core::array::from_fn(|i| mem(i).map_or(0, |r| r.start)),
        size: core::array::from_fn(|i| mem(i).map_or(0, |r| r.size())),
    };
}

/// 装置を使いはじめる: メモリの BAR と DMA を入れ、DMA はいつも CPU のキャッシュを見る
#[unsafe(no_mangle)]
extern "C" fn aios_nv_pci_enable(dev: u64) {
    let i = dev as usize - 1;
    crate::pci::enable(i);
    crate::pci::devs()[i].always_snoop();
}

// ---- 起動 ----

/// NVIDIA の画面の装置 (PCI の class 03)
fn gpus() -> impl Iterator<Item = (usize, &'static crate::pci::Dev)> {
    crate::pci::devs().iter().enumerate().filter(|(_, d)| d.vendor == 0x10de && d.class >> 16 == 3)
}

/// 起動のとき (プロセスを作れるようになってから、大きなロックを持って)
pub fn init() {
    let test = crate::dtb::arg("aios.nvidia") == Some("test");
    if !test && (crate::dtb::arg("aios.nvidia") == Some("off") || gpus().next().is_none()) {
        return;
    }
    let run = |name: &[u8], f| {
        if crate::proc::kthread(name, f).is_none() {
            println!("nvidia: no thread");
        }
    };
    run(b"nvidia-irq", worker::<0>);
    run(b"nvidia-fault", worker::<1>);
    run(b"nvidia-gpu", worker::<2>);
    run(b"nvidia-work", worker::<3>);
    run(b"nvidia-close", worker::<4>);
    run(b"nvidia-timer", timer_thread);
    if test {
        for name in [&b"nvidia"[..], b"nvidia-1", b"nvidia-2", b"nvidia-3"] {
            run(name, test_thread);
        }
    } else {
        run(b"nvidia", start_thread);
    }
}

/// 動きだした GPU の /dev のノード (Linux では nvidia-modprobe か udev の決まりが作る)
fn add_nodes(minor: u32) {
    crate::file::register_chrdev(MAJOR, open);
    crate::fs::add_dev("nvidiactl", 0o666, false, MAJOR, CTL);
    crate::fs::add_dev(&format!("nvidia{}", minor), 0o666, false, MAJOR, minor);
}

extern "C" fn start_thread() -> ! {
    unlocked(|| {
        let bad = text(unsafe { aios_nv_start() });
        if !bad.is_empty() {
            return println!("nvidia: RM does not start: {}", bad);
        }
        for (i, d) in gpus() {
            let t0 = crate::timer::uptime_ns();
            let mut minor = 0;
            let bad = text(unsafe { aios_nv_probe(i as u64 + 1, &mut minor) });
            let ms = (crate::timer::uptime_ns() - t0) / 1_000_000;
            if bad.is_empty() {
                crate::pci::bind(i, "nvidia");
                locked(|| add_nodes(minor));
                println!("nvidia: {} {:04x}:{:04x} is running, RM {} ({} ms)", d.name(), d.vendor, d.device, text(unsafe { aios_nv_version() }), ms);
            } else {
                println!("nvidia: {} {:04x}:{:04x} does not start: {} ({} ms)", d.name(), d.vendor, d.device, bad, ms);
            }
        }
    });
    loop {
        crate::proc::sleep_nointr(&raw const GATE as usize);
    }
}

// ---- たしかめ (aios.nvidia=test) ----

const THREADS: u32 = 4;
const ROUNDS: u32 = 20000;

static SEM: Sem = Sem { count: AtomicI32::new(1), waiters: AtomicU32::new(0) };
static RW: Rw = Rw { state: AtomicI32::new(0), writers: AtomicU32::new(0), waiters: AtomicU32::new(0) };
static SPIN: AtomicU32 = AtomicU32::new(0);
static GATE: Done = Done { done: AtomicU32::new(0), waiters: AtomicU32::new(0) };
/// ロックの中だけで読んで書くもの (atomic な足し算にしないので、ロックが守らなければ合わない): セマフォ、書くロック、スピンロック
static SUMS: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static TORN: AtomicU32 = AtomicU32::new(0);
static ENDED: AtomicU32 = AtomicU32::new(0);

fn bump(i: usize) {
    SUMS[i].store(SUMS[i].load(Relaxed) + 1, Relaxed);
}

/// 4 つのスレッドで取りあう。セマフォは、ときどきスピンロックの中で放す (RM は割り込みのところでそうする: LATE)
fn locks() {
    for i in 0..ROUNDS {
        aios_nv_down(&SEM);
        bump(0);
        if i % 64 == 0 {
            aios_nv_yield(); // 持ったまま譲る: ほかの人はみな眠って待つ
        }
        if i % 3 == 0 {
            let f = aios_nv_spin(&SPIN);
            bump(2);
            aios_nv_up(&SEM);
            aios_nv_unspin(&SPIN, f);
        } else {
            aios_nv_up(&SEM);
        }
        if i % 5 == 0 {
            // 割り込みの入口と同じに、大きなロックを持ったままスピンロックを待つ
            locked(|| {
                let f = aios_nv_spin(&SPIN);
                bump(2);
                aios_nv_unspin(&SPIN, f);
            });
        }
        if i % 8 == 0 {
            aios_nv_write(&RW);
            bump(1);
            if i % 128 == 0 {
                aios_nv_yield();
            }
            bump(1);
            aios_nv_unwrite(&RW);
        } else {
            aios_nv_read(&RW);
            if SUMS[1].load(Relaxed) % 2 != 0 {
                TORN.fetch_add(1, Relaxed);
            }
            aios_nv_unread(&RW);
        }
    }
}

/// f がカーネルのスタックをどこまで使うか (バイト。呼ぶまでの分も)。いまの場所より下を印で埋めておき、残ったところを数える
#[inline(never)]
fn stack_use(f: impl FnOnce()) -> usize {
    use crate::memlayout::{KSTACK_SIZE, KSTACK_STRIDE, KSTACK_VA};
    const MARK: u64 = 0x5ac3_5ac3_5ac3_5ac3;
    let here = 0u64;
    let at = &raw const here as usize;
    let low = at - (at - KSTACK_VA) % KSTACK_STRIDE;
    let top = (at - 1024) & !7;
    for a in (low..top).step_by(8) {
        // SAFETY: いまのスタックの、まだ使っていないところ (割り込みは止まっている)
        unsafe { core::ptr::write_volatile(a as *mut u64, MARK) };
    }
    f();
    let left = (low..top).step_by(8).take_while(|&a| unsafe { core::ptr::read_volatile(a as *const u64) } == MARK).count() * 8;
    KSTACK_SIZE - left
}

extern "C" fn test_thread() -> ! {
    let first = me().is_some_and(|p| p.comm() == "nvidia");
    unlocked(|| {
        // みながそろってから
        if first {
            aios_nv_sleep_us(20_000);
            aios_nv_complete(&GATE);
        }
        aios_nv_wait(&GATE);
        locks();
        ENDED.fetch_add(1, SeqCst);
        if first {
            test();
        }
    });
    loop {
        crate::proc::sleep_nointr(&raw const GATE as usize);
    }
}

/// 写し: ばらばらのページをつづけて写し、書いたものがふつうの写しでも見えるか。外して、窓を 1 まわりより多く使い、また写せるか
fn test_map() -> bool {
    const N: usize = 1000;
    let pages: Vec<u64> = (0..N).map(|_| aios_nv_pages(1)).collect();
    // となりどうしが続いていないように、逆の順に
    let pa: Vec<u64> = pages.iter().rev().copied().collect();
    let mut ok = pages.iter().all(|&p| p != 0);
    for mode in 0..3 {
        let va = aios_nv_map(pa.as_ptr(), N as u64, mode);
        ok &= !va.is_null();
        for i in if ok { 0..N } else { 0..0 } {
            let want = (mode as u64) << 32 | i as u64;
            // SAFETY: 写したばかりのところ
            unsafe {
                (va.add(i * PGSIZE + 8 * (i % 512)) as *mut u64).write_volatile(want);
                core::sync::atomic::fence(SeqCst);
                ok &= (aios_nv_ram(pa[i]).add(8 * (i % 512)) as *const u64).read_volatile() == want;
            }
        }
        if !va.is_null() {
            // PAT、PCD、PWT が頼んだとおりか
            let bits = vmap::lookup(va as usize).map_or(0, |e| e.1 & 0x98);
            ok &= bits == [0, 0x80, 0x18][mode as usize];
            aios_nv_unmap(va, N as u64);
            ok &= vmap::lookup(va as usize).is_none();
        }
    }
    // 512 MiB ずつ (同じページを何度も)、窓が 1 度なくなるまで
    let big = (512usize << 20) / PGSIZE;
    let turns = vmap::room().0 / big + 2;
    for k in 0..turns {
        let va = map(big, 0, |i| pa[(i + k) % N] as usize);
        ok &= !va.is_null();
        for i in [0, big / 2 + k, big - 1] {
            ok &= !va.is_null() && unsafe { va.add(i * PGSIZE) } as usize % PGSIZE == 0;
            if ok {
                let at = unsafe { va.add(i * PGSIZE) as *mut u64 };
                unsafe { at.write_volatile(k as u64) };
                ok &= unsafe { (aios_nv_ram(pa[(i + k) % N]) as *const u64).read_volatile() } == k as u64;
            }
        }
        if !va.is_null() {
            aios_nv_unmap(va, big as u64);
        }
    }
    pages.iter().for_each(|&p| aios_nv_put_pages(p, 1));
    // 続いた 4 MiB
    let p = aios_nv_pages(1024);
    ok &= p != 0 && p % (4 << 20) == 0 && unsafe { core::slice::from_raw_parts(aios_nv_ram(p) as *const u64, 4 << 17) }.iter().all(|&v| v == 0);
    if p != 0 {
        aios_nv_put_pages(p, 1024);
    }
    ok
}

static COUNT: AtomicU64 = AtomicU64::new(0);
static TIMER: Timer = Timer { f: on_timer, data: core::ptr::null_mut() };
/// 最後に呼ばれた時刻
static FIRED: AtomicU64 = AtomicU64::new(0);

// SAFETY: 中は関数の番地と、自分の持ちもの
unsafe impl Sync for Timer {}

extern "C" fn on_timer(_: *mut c_void) {
    FIRED.store(crate::timer::uptime_ns(), SeqCst);
    COUNT.fetch_add(1, SeqCst);
}

extern "C" fn on_job(data: *mut c_void) {
    // 入れた順か
    if COUNT.load(SeqCst) == data as u64 {
        COUNT.fetch_add(1, SeqCst);
    }
}

/// 列とタイマ。列は 1000 個を、スピンロックの中からも入れる
fn test_later() -> bool {
    COUNT.store(0, SeqCst);
    for i in 0..1000usize {
        let f = (i % 2 == 0).then(|| aios_nv_spin(&SPIN));
        aios_nv_queue(3, on_job, i as *mut c_void);
        if let Some(f) = f {
            aios_nv_unspin(&SPIN, f);
        }
    }
    aios_nv_flush(3);
    let mut ok = COUNT.load(SeqCst) == 1000;
    // 早く鳴らない。外したものは鳴らない
    COUNT.store(0, SeqCst);
    let t0 = crate::timer::uptime_ns();
    aios_nv_timer_set(&TIMER, 5_000_000);
    aios_nv_sleep_us(60_000);
    ok &= COUNT.load(SeqCst) == 1 && FIRED.load(SeqCst) >= t0 + 5_000_000;
    aios_nv_timer_set(&TIMER, 20_000_000);
    aios_nv_timer_cancel(&TIMER);
    aios_nv_sleep_us(40_000);
    ok && COUNT.load(SeqCst) == 1
}

/// QEMU の練習用の装置 (-device edu) があれば: レジスタ、割り込み、DMA。なければ None
fn test_edu() -> Option<bool> {
    static REGS: AtomicUsize = AtomicUsize::new(0);
    static SEEN: AtomicU32 = AtomicU32::new(0);
    extern "C" fn on_irq(_: *mut c_void) {
        let r = REGS.load(Relaxed);
        let s = crate::mmio::r32(r + 0x24);
        crate::mmio::w32(r + 0x64, s);
        // 割り込みの中では眠れない
        if aios_nv_may_sleep() == 0 && aios_nv_in_isr() != 0 {
            SEEN.fetch_add(1, SeqCst);
        }
        aios_nv_queue(0, on_timer, core::ptr::null_mut());
    }
    let dev = crate::pci::devs().iter().position(|d| d.vendor == 0x1234 && d.device == 0x11e8)? as u64 + 1;
    let mut p = PciInfo { vendor: 0, device: 0, subvendor: 0, subdevice: 0, class: 0, bus: 0, slot: 0, func: 0, bar: [0; 6], size: [0; 6] };
    aios_nv_pci_info(dev, &mut p);
    aios_nv_pci_enable(dev);
    let r = aios_nv_map_range(p.bar[0], p.size[0] / PGSIZE as u64, 2) as usize;
    if r == 0 {
        return Some(false);
    }
    REGS.store(r, Relaxed);
    // 書いた値を裏返して返すレジスタ
    crate::mmio::w32(r + 4, 0x1234_5678);
    let mut ok = crate::mmio::r32(r + 4) == !0x1234_5678;
    ok &= aios_nv_irq(dev, on_irq, core::ptr::null_mut()) != 0;
    COUNT.store(0, SeqCst);
    for i in 1..=20 {
        crate::mmio::w32(r + 0x60, 1);
        let end = crate::timer::uptime_ns() + 1_000_000_000;
        // 回って待つ (どの CPU に届いても、この CPU なら window で受ける) のと、眠って待つのと
        while SEEN.load(SeqCst) < i && crate::timer::uptime_ns() < end {
            if i % 2 == 0 {
                aios_nv_spin_us(10);
            } else {
                aios_nv_sleep_us(100);
            }
        }
    }
    aios_nv_flush(0);
    ok &= SEEN.load(SeqCst) == 20 && COUNT.load(SeqCst) == 20;
    // RAM から装置へ、装置から RAM へ。edu は下の 28 ビットの番地だけなので、そこのページが取れるまで
    let mut held = Vec::new();
    while let Some(q) = Some(aios_nv_pages(1)).filter(|&q| q != 0 && held.len() < 1 << 18) {
        held.push(q);
        if q < 1 << 28 {
            break;
        }
    }
    let q = *held.last()?;
    if q < 1 << 28 {
        let b = unsafe { core::slice::from_raw_parts_mut(aios_nv_ram(q) as *mut u32, 1024) };
        (0..512).for_each(|i| b[i] = i as u32 * 0x0101_0101 + 7);
        for (src, dst, cmd) in [(q, 0x40000, 1), (0x40000, q + 2048, 3)] {
            crate::mmio::w64(r + 0x80, src);
            crate::mmio::w64(r + 0x88, dst);
            crate::mmio::w64(r + 0x90, 2048);
            crate::mmio::w64(r + 0x98, cmd);
            while crate::mmio::r32(r + 0x98) & 1 != 0 {
                aios_nv_spin_us(10);
            }
        }
        ok &= (0..512).all(|i| unsafe { (b.as_ptr().add(512 + i)).read_volatile() } == i as u32 * 0x0101_0101 + 7);
    } else {
        ok = false;
    }
    held.iter().for_each(|&q| aios_nv_put_pages(q, 1));
    aios_nv_unmap(r as *mut u8, p.size[0] / PGSIZE as u64);
    Some(ok)
}

/// ファイルを読む: /bin/sh をまるごと
fn test_file() -> bool {
    let (mut p, mut n) = (core::ptr::null(), 0);
    let b = aios_nv_file(c"/bin/sh".as_ptr(), &mut p, &mut n);
    let ok = !b.is_null() && n > 4096 && unsafe { core::slice::from_raw_parts(p, 4) } == b"\x7fELF";
    aios_nv_put_file(b);
    ok && aios_nv_file(c"/no such file".as_ptr(), &mut p, &mut n).is_null()
}

fn test() {
    while ENDED.load(SeqCst) < THREADS {
        aios_nv_sleep_us(1000);
    }
    let n = (THREADS * ROUNDS) as u64;
    let want = [n, (THREADS * ROUNDS.div_ceil(8) * 2) as u64, (THREADS * (ROUNDS.div_ceil(3) + ROUNDS.div_ceil(5))) as u64];
    let got = [0, 1, 2].map(|i: usize| SUMS[i].load(SeqCst));
    let ok = got == want && TORN.load(SeqCst) == 0;
    let word = |ok| if ok { "ok" } else { "FAILED" };
    println!("nvidia: locks {} (4 threads: {:?} of {:?}, {} torn)", word(ok), got, want, TORN.load(SeqCst));
    let (map, later, edu, file) = (test_map(), test_later(), test_edu(), test_file());
    println!("nvidia: map {}, queues and timers {}, device {}, file {}", word(map), word(later), edu.map_or("not there", word), word(file));
    let ok = ok && map && later && edu != Some(false) && file;

    let t0 = crate::timer::uptime_ns();
    let mut bad = "";
    let mut held = (0, 0);
    let stack = stack_use(|| {
        bad = text(unsafe { aios_nv_start() });
        held = (HELD.0.load(Relaxed), HELD.1.load(Relaxed));
        if bad.is_empty() {
            unsafe { aios_nv_stop() };
        }
    });
    let us = (crate::timer::uptime_ns() - t0) / 1000;
    if !bad.is_empty() {
        println!("nvidia: test FAILED: {} does not start", bad);
        return;
    }
    let left = (HELD.0.load(Relaxed), HELD.1.load(Relaxed));
    println!(
        "nvidia: test {}: RM {} started and stopped in {} us, {} KiB in {} blocks, {} bytes in {} blocks and {} pages left, {} of {} bytes of stack",
        word(ok),
        text(unsafe { aios_nv_version() }),
        us,
        held.0 / 1024,
        held.1,
        left.0,
        left.1,
        PAGES.load(Relaxed),
        stack,
        crate::memlayout::KSTACK_SIZE
    );
}
