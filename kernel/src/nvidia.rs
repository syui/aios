// NVIDIA の GPU のドライバの、aikernel の側 (AIOS_NVIDIA をつけてビルドしたカーネルだけ: build.rs の cfg(aios_nvidia))。
// 本体は NVIDIA のオープンなカーネルモジュールの、OS によらない 2 つの部品 (RM と画面の NVKMS: kernel/nvidia/build.sh が
// 建てる)。それが OS に求める関数は kernel/nvidia/ の C のつなぎ (NVIDIA のヘッダーで型を見てもらう) が持ち、カーネルの
// 中身の要るところだけ、ここの小さな口 (aios_nv_*: kernel/nvidia/aios.h と同じに) で。
//
// RM と NVKMS は、プロセス (かカーネルのスレッド) から、大きなロックを放して呼ぶ (smp::unlocked)。ロックは自前で持っている
// ので、眠って待つときだけ、ここで大きなロックを取る。待つところはみな 1 つの chan で、起きたらそれぞれ見なおす
//
// いまは GPU を持たず (PCI の装置を見つけても触らない)、起動の引数 aios.nvidia=test で、ロックと、2 つの部品の始めと
// 終わりをたしかめるだけ。GPU を動かすのは N2 から
use crate::smp::{MAXCPU, holding, id, lock, unlock, unlocked};
use crate::spinlock::SpinLock;
use alloc::alloc::{Layout, alloc, dealloc};
use core::ffi::{CStr, c_char, c_int};
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering::*};

unsafe extern "C" {
    fn aios_nv_version() -> *const c_char;
    fn aios_nv_start() -> *const c_char;
    fn aios_nv_stop();
}

// ---- 待つところとロック ----

/// 待つ人のいるところ (chan)。番地だけを使う
static WAITERS: u8 = 0;
/// この CPU がいま持っている RM のスピンロックの数 (持っているあいだは眠れない)
static SPINS: [AtomicU32; MAXCPU] = [const { AtomicU32::new(0) }; MAXCPU];
/// スピンロックの中で起こした: 放すときに起こす (起こすには大きなロックが要り、それを持つ人が同じスピンロックを待つかも
/// しれない)
static LATE: [AtomicBool; MAXCPU] = [const { AtomicBool::new(false) }; MAXCPU];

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
}

#[unsafe(no_mangle)]
extern "C" fn aios_nv_may_sleep() -> c_int {
    (SPINS[id()].load(Relaxed) == 0 && crate::proc::cur_index().is_some()) as c_int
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
        }
    }
}

// ---- メモリ ----

/// RM に渡したブロックの頭に、大きさを (返すときには番地しか来ない)
const HEAD: usize = 16;
/// RM と NVKMS が持っているバイトと、その数
static HELD: (AtomicUsize, AtomicUsize) = (AtomicUsize::new(0), AtomicUsize::new(0));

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

#[unsafe(no_mangle)]
extern "C" fn aios_nv_user_top() -> u64 {
    crate::arch::paging::MAXVA as u64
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

// ---- 起動 ----

/// NVIDIA の画面の装置 (PCI の class 03)
fn gpus() -> impl Iterator<Item = &'static crate::pci::Dev> {
    crate::pci::devs().iter().filter(|d| d.vendor == 0x10de && d.class >> 16 == 3)
}

/// 起動のとき (プロセスを作れるようになってから、大きなロックを持って)
pub fn init() {
    for d in gpus() {
        println!("nvidia: {} {:04x}:{:04x}: RM {} is built in, but does not run GPUs yet", d.name(), d.vendor, d.device, text(unsafe { aios_nv_version() }));
    }
    if crate::dtb::arg("aios.nvidia") == Some("test") {
        for name in [&b"nvidia"[..], b"nvidia-1", b"nvidia-2", b"nvidia-3"] {
            if crate::proc::kthread(name, test_thread).is_none() {
                println!("nvidia: no thread for the test");
            }
        }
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

fn test() {
    while ENDED.load(SeqCst) < THREADS {
        aios_nv_sleep_us(1000);
    }
    let n = (THREADS * ROUNDS) as u64;
    let want = [n, (THREADS * ROUNDS.div_ceil(8) * 2) as u64, (THREADS * (ROUNDS.div_ceil(3) + ROUNDS.div_ceil(5))) as u64];
    let got = [0, 1, 2].map(|i: usize| SUMS[i].load(SeqCst));
    let ok = got == want && TORN.load(SeqCst) == 0;
    println!("nvidia: locks {} (4 threads: {:?} of {:?}, {} torn)", if ok { "ok" } else { "FAILED" }, got, want, TORN.load(SeqCst));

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
        "nvidia: test {}: RM {} started and stopped in {} us, {} KiB in {} blocks, {} bytes in {} blocks left, {} of {} bytes of stack",
        if ok { "ok" } else { "FAILED" },
        text(unsafe { aios_nv_version() }),
        us,
        held.0 / 1024,
        held.1,
        left.0,
        left.1,
        stack,
        crate::memlayout::KSTACK_SIZE
    );
}
