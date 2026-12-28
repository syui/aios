// カーネルが落ちたとき (panic) の最後: ほかの CPU を止め、落ちたわけを出し、記録 (kmsg) の終わりを LAN に流し、起こしなおす。
// 画面を GPU のドライバが持っていて、シリアルの口もない PC では、println の字はどこにも出ない。Linux と同じ名前で頼む:
//   panic=N             N 秒たったら起こしなおす (負なら、すぐ。0 なら止まったまま。言わなければ PANIC_SECS)
//   netconsole=[PORT]@[IP]/[eth0],[PORT]@IP/[MAC]
//                       落ちたときに、記録の終わりを UDP で送る (Linux の oops_only。送るのは net.rs: register)
//   softlockup_panic=0  止まった CPU を見つけても、知らせるだけ (言わなければ、落ちたことにする)
// 記録の終わりは、起こしなおしても消えない RAM の決まった場所にも残し、次の起動で /proc/ai/crash/kernel から読める (Linux の
// ramoops)。電源を切っても残るように、UEFI の変数にも (efipstore.rs)。aiosd がそれを /var/log/crash に移す。落ちずに固まったときの
// ために、RAM のほうは動いているあいだも 1 秒ごとに書いておき、手順どおりに止めるときに消す。panic と softlockup_panic は、動いて
// いるあいだも /proc/sys/kernel の同じ名前で変えられる
//
// 止まった CPU は、4 つの見張りで見つける。カーネルは割り込みを止めて走るので、止まった CPU にはタイマも来ない:
//   Watch         大きなロックを待つ CPU が、番が進むかを見る
//   Wait          ほかの終わるはずの待ち (スピンロック、fd の表の門、ext4 のロック、ほかの CPU の答え) が、自分で数える。いくつもの
//                 CPU がこれで待ちあうと、大きなロックを待つ人がいなくて、だれも気づかなかった
//   watch_others  tick の来なくなった CPU を、cpu0 (cpu0 は cpu1) が見つける
//   hardlockup    (x86_64 の Intel) 止まった CPU に、自分の計数器から NMI が来る。どの CPU もみな回っていても見つかる
// それでも、みなが hlt で止まるか、機械そのものが固まれば、だれも動かない。装置の番犬 (drivers/watchdog) があれば、cpu0 がなでるのを
// やめたときに、それが起こしなおす
//
// aios がえらんだちがい (panic-reboot): Linux は、言われなければ落ちても止まったままで、止まった CPU は知らせるだけ (0 と 0)。装置の番犬も、
// だれかが開くまで使わない。そばに
// だれもいないサーバーは、電源を入れなおすまで戻らない。止まった機械の LAN アダプタが PAUSE を出しつづけて、同じスイッチの
// ほかの機械まで止めることもある
use crate::cell::StoreMb;
use crate::spinlock::SpinLock;
use core::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize, Ordering};

/// 落ちた CPU (番号 + 1)。0 ならだれも落ちていない
static BY: AtomicUsize = AtomicUsize::new(0);
/// つぎにすること (panic の中で panic したら、しくじったものを飛ばして先へ進む)
static STEP: AtomicUsize = AtomicUsize::new(0);
/// 記録の終わりを送るもの
static SEND: crate::cell::Early<Option<fn()>> = crate::cell::Early::new(None);

/// 起動のときに 1 度 (main.rs): 記録の終わりを送るもの
pub fn register(send: fn()) {
    SEND.set(Some(send));
}

/// 記録の終わりを、電源を切っても消えないところに残すもの (efipstore.rs)
static STORE: crate::cell::Early<Option<fn(fn())>> = crate::cell::Early::new(None);
/// 前の起動がそこに残したもの (時刻と、その文)
static STORED: crate::cell::Early<Option<(u64, &'static [u8])>> = crate::cell::Early::new(None);

/// 起動のときに 1 度: 残すもの
pub fn register_store(save: fn(fn())) {
    STORE.set(Some(save));
}

/// 起動のときに: 前の起動が残したものがあった
pub fn found(time: u64, text: &'static [u8]) {
    STORED.set(Some((time, text)));
}

/// 装置の番犬をなでるもの (true)。false なら止める
static DOG: crate::cell::Early<Option<fn(bool)>> = crate::cell::Early::new(None);

/// 起動のときに 1 度 (番犬のドライバ)
pub fn register_dog(pet: fn(bool)) {
    DOG.set(Some(pet));
}

/// 番犬をなでる。落ちても止まったままにする (kernel.panic が 0) あいだは、番犬も止めておく
fn watch_dog() {
    if let Some(pet) = DOG.get() {
        pet(panic_timeout() != 0);
    }
}

/// 落ちたところから、はじめに呼ぶ。ここから先は、この CPU だけが動く (ほかの CPU もあとから落ちたら、ここで止まる)。
/// 止めた CPU が持っていた、字を出すためのロックは外し、画面は字にもどす
pub fn enter() {
    let me = crate::smp::id() + 1;
    match BY.compare_exchange(0, me, Ordering::SeqCst, Ordering::SeqCst) {
        Ok(_) => {
            if crate::irq::stop_others() {
                crate::uart::force_unlock();
            }
            crate::fbcon::panic();
            crate::arch::hard_beat(false);
        }
        Err(by) if by == me => {}
        Err(_) => crate::halt(),
    }
}

/// この CPU が落ちた (ほかの CPU は止まっている): 止めた CPU が持っているかもしれないロックを、待ってはいけない
pub fn dying() -> bool {
    BY.load(Ordering::SeqCst) == crate::smp::id() + 1
}

/// ほかの CPU が落ちていれば、止まる
fn stop_if_dying() {
    let by = BY.load(Ordering::SeqCst);
    if by != 0 && by != crate::smp::id() + 1 {
        crate::halt();
    }
}

/// その CPU のいまのスレッドを 1 行の中に: 番号と名前と、入っているシステムコール (Linux の dump_stack_print_info の CPU、PID、Comm に、
/// システムコールを足したもの)。ロックもヒープも使わない
fn who(p: Option<&crate::proc::Proc>) {
    let Some(p) = p else {
        print!("PID: 0 Comm: idle");
        return;
    };
    print!("PID: {} Comm: {}", p.pid, p.comm());
    if let Ok(n) = u64::try_from(p.sysno) {
        match crate::syscall::name(n) {
            Some(s) => print!(" Syscall: {}", s),
            None => print!(" Syscall: {}", n),
        }
    }
}

/// 落ちた CPU のスレッドと、メモリの残り (多くの落ちかたは、メモリが足りなくなったあとに来る)。止めた CPU が持っているロックを待たない
pub fn scene() {
    print!("CPU: {} ", crate::smp::id());
    who(crate::proc::try_current().map(|p| &*p));
    println!();
    let mb = |pages: usize| pages >> (20 - crate::memlayout::PGSIZE.trailing_zeros());
    print!("Mem: {} MiB free of {}", mb(crate::kalloc::nfree()), crate::memlayout::ram_size() >> 20);
    if let Some(n) = crate::vm::cached_pages_try() {
        print!(", {} MiB of page cache", mb(n));
    }
    if let Some(n) = crate::kalloc::longest_try() {
        print!(", the longest free run {} KiB", n * crate::memlayout::PGSIZE / 1024);
    }
    println!("; heap: {} of {} MiB in use", crate::heap::used() >> 20, crate::heap::size() >> 20);
}

/// 止められた CPU がいたところ: プロセスの表の番号 + 1 (0 ならアイドル)、命令の番地と、呼んだところの番地 (0 でおわる)
const DEPTH: usize = 14;
static WHERE: [[AtomicUsize; DEPTH]; crate::smp::MAXCPU] = [const { [const { AtomicUsize::new(0) }; DEPTH] }; crate::smp::MAXCPU];

/// NMI で呼ばれた (pc と fp はそのときのもの)。ほかの CPU が落ちたので止まれというものなら、どこにいたかを書いて止まる
#[allow(dead_code)] // (x86_64 の NMI から)
pub fn nmi(pc: usize, fp: usize) {
    let by = BY.load(Ordering::SeqCst);
    if by == 0 || by == crate::smp::id() + 1 {
        return;
    }
    let w = &WHERE[crate::smp::id()];
    w[0].store(crate::proc::cur_index().map_or(0, |i| i + 1), Ordering::Relaxed);
    let mut n = 2;
    crate::frames(fp, |lr| {
        if n < DEPTH {
            w[n].store(lr, Ordering::Relaxed);
            n += 1;
        }
    });
    w[1].store(pc, Ordering::Release);
    crate::halt();
}

/// 止められた CPU がいたところを出す (Linux の trigger_all_cpu_backtrace)
fn others() {
    for (cpu, w) in WHERE.iter().enumerate() {
        let pc = w[1].load(Ordering::Acquire);
        if pc == 0 {
            continue;
        }
        print!("NMI backtrace for cpu {} ", cpu);
        who(w[0].load(Ordering::Relaxed).checked_sub(1).map(|i| &crate::proc::procs()[i]));
        print!(": {:#x}", pc);
        for lr in w[2..].iter().map(|a| a.load(Ordering::Relaxed)).take_while(|&a| a != 0) {
            print!(" {:#x}", lr);
        }
        println!();
    }
}

/// panic のおしまいまで。say は、落ちたわけを出すもの
pub fn run(say: impl Fn()) -> ! {
    enter();
    loop {
        watch_dog();
        match STEP.fetch_add(1, Ordering::SeqCst) {
            0 => say(),
            1 => others(),
            2 => {
                if let Some(n) = wait_secs() {
                    println!("Rebooting in {} seconds..", n);
                }
            }
            3 => save(),
            4 => {
                if let Some(send) = SEND.get() {
                    send();
                }
            }
            5 => {
                // (ファームウェアが答えなくなっても、ほかはもうすんでいる)
                if let Some(store) = STORE.get() {
                    store(watch_dog);
                }
            }
            6 => {
                if let Some(n) = wait_secs() {
                    for _ in 0..n {
                        spin_ns(1_000_000_000);
                        watch_dog();
                    }
                    crate::arch::power::restart();
                }
            }
            _ => crate::halt(),
        }
    }
}

/// 言われなければ、落ちてから起こしなおすまでの秒数 (画面の字を読めるくらい)
const PANIC_SECS: i64 = 10;
/// kernel.panic と kernel.softlockup_panic に書いた値 (i64::MIN なら、まだだれも書いていない: コマンドラインのもの)
static PANIC: AtomicI64 = AtomicI64::new(i64::MIN);
static LOCKUP: AtomicI64 = AtomicI64::new(i64::MIN);

fn knob(set: &AtomicI64, arg: &str, or: i64) -> i64 {
    match set.load(Ordering::Relaxed) {
        i64::MIN => {
            let v = crate::dtb::arg(arg).and_then(|v| v.parse::<i32>().ok()).map_or(or, |v| v as i64);
            // 書いた人が先なら、そのまま
            let _ = set.compare_exchange(i64::MIN, v, Ordering::Relaxed, Ordering::Relaxed);
            v
        }
        n => n,
    }
}

/// /proc/sys/kernel/panic (秒。負なら、すぐ。0 なら止まったまま)
pub fn panic_timeout() -> i64 {
    knob(&PANIC, "panic", PANIC_SECS)
}

pub fn set_panic_timeout(n: i32) {
    PANIC.store(n as i64, Ordering::Relaxed);
}

/// /proc/sys/kernel/softlockup_panic
pub fn softlockup_panic() -> bool {
    knob(&LOCKUP, "softlockup_panic", 1) == 1
}

pub fn set_softlockup_panic(on: bool) {
    LOCKUP.store(on as i64, Ordering::Relaxed);
}

/// panic のあと起こしなおすまでの秒数 (負なら 0)。0 (止まったまま) なら None
fn wait_secs() -> Option<u64> {
    let n = panic_timeout();
    (n != 0).then_some(n.max(0) as u64)
}

/// ns だけ回って待つ
pub fn spin_ns(ns: u64) {
    let t = crate::timer::uptime_ns();
    while crate::timer::uptime_ns() - t < ns {
        core::hint::spin_loop();
    }
}

/// 待った長さ。見るあいだが 1 秒をこえたら 1 秒と数える (VM ごと止められていたあいだは、待っていない)
struct Waited {
    last: u64,
    ns: u64,
}

impl Waited {
    const fn new() -> Waited {
        Waited { last: 0, ns: 0 }
    }

    /// ここまでの長さ
    // [lockless]
    fn look(&mut self) -> u64 {
        let now = crate::timer::uptime_ns().max(1);
        if self.last != 0 {
            self.ns += now.saturating_sub(self.last).min(1_000_000_000);
        }
        self.last = now;
        self.ns
    }
}

/// 終わるはずの待ち (ロック、ほかの CPU の答え) のループの中で、1 回ごとに spin (回る) か rest (ほかの CPU が起こすまで休む) を
/// 呼ぶ。STUCK_NS たっても終わらなければ、止まっている
pub struct Wait {
    n: u32,
    waited: Waited,
}

impl Wait {
    // [lockless]
    pub const fn new() -> Wait {
        Wait { n: 0, waited: Waited::new() }
    }

    #[inline(always)]
    // [lockless]
    pub fn spin(&mut self) {
        core::hint::spin_loop();
        self.count(1 << 16);
    }

    #[inline(always)]
    // [lockless]
    pub fn rest(&mut self) {
        crate::arch::wait_event();
        self.count(1 << 12);
    }

    #[inline(always)]
    // [lockless]
    fn count(&mut self, every: u32) {
        self.n = self.n.wrapping_add(1);
        if self.n & (every - 1) == 0 && self.waited.look() >= STUCK_NS {
            self.waited.ns = 0;
            // lockless-ok: もう止まっている。落ちるか、記録に出すだけ
            hung();
        }
    }
}

/// この CPU の待ちが終わらない
#[cold]
fn hung() {
    /// 知らせている途中の CPU (字を出すロックで待っているなら、また知らせない)
    static TELLING: AtomicUsize = AtomicUsize::new(0);
    stop_if_dying();
    let cpu = crate::smp::id();
    let (pid, comm) = crate::proc::try_current().map_or((0, "idle"), |p| (p.pid, p.comm()));
    // 落ちたあとの始末で待っているなら、それを飛ばして先へ (STEP)
    let dying = BY.load(Ordering::SeqCst) == cpu + 1;
    if dying || softlockup_panic() {
        panic!("watchdog: BUG: soft lockup - CPU#{} waited {}s for a lock or another CPU, PID: {} Comm: {}", cpu, STUCK_NS / 1_000_000_000, pid, comm);
    }
    let bit = 1 << cpu;
    if TELLING.fetch_or(bit, Ordering::SeqCst) & bit == 0 {
        println!("watchdog: BUG: soft lockup - CPU#{} waited {}s for a lock or another CPU, PID: {} Comm: {}", cpu, STUCK_NS / 1_000_000_000, pid, comm);
        crate::backtrace(crate::arch::frame_pointer());
        TELLING.fetch_and(!bit, Ordering::SeqCst);
    }
}

/// CPU ごとの、tick の数 * 2。いちばん下のビットは、仕事がなくて tick を止めている印。0 は、まだ動いていない
static BEAT: [AtomicU64; crate::smp::MAXCPU] = [const { AtomicU64::new(0) }; crate::smp::MAXCPU];
/// watch_others が前に見た BEAT と、それから進んでいない長さ
static SEEN: [(AtomicU64, AtomicU64); crate::smp::MAXCPU] = [const { (AtomicU64::new(0), AtomicU64::new(0)) }; crate::smp::MAXCPU];

/// この CPU に tick が来た (asleep なら、これから tick を止めて眠る)
pub fn beat(asleep: bool) {
    let b = &BEAT[crate::smp::id()];
    b.store((b.load(Ordering::Relaxed) & !1).wrapping_add(2) | asleep as u64, Ordering::Relaxed);
    crate::arch::hard_beat(softlockup_panic());
}

/// tick のたびに: 1 秒ごとに、cpu0 はほかのみなを、cpu1 は cpu0 を見る (cpu1 は、仕事がなくても timer::WATCH_SECS おきに起きる)。
/// 大きなロックを待つ人が先に見つけるように (そのほうが、持ち主が分かる)、STUCK_NS より長く待つ
pub fn watch_others() {
    static LOOKED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    const SILENT_NS: u64 = STUCK_NS + 10_000_000_000;
    let me = crate::smp::id();
    let Some(looked) = LOOKED.get(me) else { return };
    let now = crate::timer::uptime_ns();
    let gone = now.saturating_sub(looked.load(Ordering::Relaxed));
    if gone < 1_000_000_000 {
        return;
    }
    looked.store(now, Ordering::Relaxed);
    if me == 0 {
        watch_dog();
        note();
    }
    for cpu in if me == 0 { 1..crate::smp::online() } else { 0..1 } {
        let (b, (seen, ns)) = (BEAT[cpu].load(Ordering::Relaxed), &SEEN[cpu]);
        if seen.swap(b, Ordering::Relaxed) != b || b & 1 != 0 || b == 0 {
            ns.store(0, Ordering::Relaxed);
        } else if ns.fetch_add(gone.min(5_000_000_000), Ordering::Relaxed) >= SILENT_NS {
            ns.store(0, Ordering::Relaxed);
            stuck(cpu, SILENT_NS);
        }
    }
}

/// cpu が止まっている: どこにいるかを聞いて落ちる (softlockup_panic でなければ、知らせるだけ)
#[cold]
fn stuck(cpu: usize, ns: u64) {
    stop_if_dying();
    let secs = ns / 1_000_000_000;
    if !softlockup_panic() {
        println!("watchdog: BUG: soft lockup - CPU#{} stuck for {}s!", cpu, secs);
        return;
    }
    // println は、その CPU がロックを持っているかもしれないので、あとで
    ASKED.store_mb(cpu + 1);
    crate::irq::send_nmi(cpu);
    spin_ns(2_000_000_000);
    stop_if_dying();
    panic!("watchdog: BUG: soft lockup - CPU#{} stuck for {}s and does not answer an NMI", cpu, secs);
}

/// 大きなロックの番を待っている CPU の見張り (smp::lock)。番が進んでいれば、はじめから数えなおす
pub struct Watch {
    serving: usize,
    waited: Waited,
}

/// これだけ番が進まなければ、止まっている (Linux の softlockup の 2 * watchdog_thresh)
const STUCK_NS: u64 = 20_000_000_000;
/// もう知らせた番 + 1
static TOLD: AtomicUsize = AtomicUsize::new(0);
/// NMI で聞かれている CPU + 1 (trap_fatal が、わけを書く)
static ASKED: AtomicUsize = AtomicUsize::new(0);

impl Watch {
    pub const fn new() -> Watch {
        Watch { serving: usize::MAX, waited: Waited::new() }
    }

    /// ときどき呼ぶ。serving は、いまの番、holder は、ロックを持っている CPU (番号 + 1)
    pub fn look(&mut self, serving: usize, holder: usize) {
        if serving != self.serving {
            *self = Watch { serving, waited: Waited::new() };
        }
        if self.waited.look() < STUCK_NS || holder == 0 || TOLD.swap(serving + 1, Ordering::SeqCst) == serving + 1 {
            return;
        }
        stuck(holder - 1, STUCK_NS);
    }
}

/// この CPU は、止まっているのではと聞かれたか
#[allow(dead_code)] // (x86_64 の NMI から)
pub fn asked() -> bool {
    ASKED.load(Ordering::SeqCst) == crate::smp::id() + 1
}

/// 記録の終わりを残すところの大きさ (頭の Head も)
const KEEP: usize = 64 * 1024;
const MAGIC: u64 = u64::from_le_bytes(*b"aiosdied");

/// 残したものの頭。RAM は、起こしなおすあいだに (電源を切れば、なおさら) 壊れているかもしれないので、sum が合うものだけ読む
#[repr(C)]
#[derive(Clone, Copy)]
struct Head {
    magic: u64,
    len: usize,
    sum: u64,
    /// 落ちた時刻 (エポック秒)
    time: u64,
}

/// この起動が残すところ (物理番地。0 ならない) と、前の起動が残したもの (場所と長さと時刻)
static KEPT: crate::cell::Early<(usize, Option<(usize, usize, u64)>)> = crate::cell::Early::new((0, None));

/// FNV-1a
fn sum(b: &[u8]) -> u64 {
    b.iter().fold(0xcbf2_9ce4_8422_2325, |h, &c| (h ^ c as u64).wrapping_mul(0x100_0000_01b3))
}

/// たしかめ用: どの CPU も、割り込みを止めたまま止まる。ここの見張りも動かないので、起こしなおせるのは装置の番犬だけ。ほかの CPU を
/// 止められない機械では、何もせずにもどる
pub fn freeze() {
    BY.store_mb(crate::smp::id() + 1);
    if crate::irq::stop_others() {
        crate::halt();
    }
    BY.store_mb(0);
}

/// 残すところの、頭のうしろ
fn body(pa: usize) -> *mut [u8] {
    core::ptr::slice_from_raw_parts_mut((crate::memlayout::p2v(pa) + size_of::<Head>()) as *mut u8, KEEP - size_of::<Head>())
}

/// 起動のとき (kalloc::init の前) に: 残すところを取っておき、前の起動が残したものがあるかを見る。場所はどの起動でも同じになるように、
/// RAM の頭から決まったところに (頭と上の端は、ファームウェアとローダが使う)。UEFI の起動のときの RAM の検査は、決まった間 (256 KiB など)
/// ごとに頭の 4 バイトを書きかえていくので、きりのいい番地をまたがないように、KEEP だけずらす。2 つぶん: 前の起動のものを読んでいる
/// あいだも、この起動のものを書けるように
pub fn find_kept() {
    let (base, size) = (crate::memlayout::ram_base(), crate::memlayout::phystop() - crate::memlayout::ram_base());
    let pa = base + ((size / 2).min(256 << 20) & !((1 << 20) - 1)) + KEEP;
    if size < 128 << 20 || pa < crate::memlayout::first_free() || !crate::kalloc::reserve_unused(pa, 2 * KEEP) {
        return;
    }
    let mut old: Option<(usize, usize, u64)> = None;
    for pa in [pa, pa + KEEP] {
        let head = crate::memlayout::p2v(pa) as *mut Head;
        let h = unsafe { head.read_volatile() };
        if h.magic == MAGIC {
            if h.len <= KEEP - size_of::<Head>() && sum(unsafe { &(&*body(pa))[..h.len] }) == h.sum && old.is_none_or(|o| o.2 <= h.time) {
                old = Some((pa, h.len, h.time));
            }
            // 読めるのは、この起動のあいだだけ
            unsafe { (&raw mut (*head).magic).write_volatile(0) };
        }
    }
    KEPT.set((if old.is_some_and(|o| o.0 == pa) { pa + KEEP } else { pa }, old));
}

/// 前の起動が落ちたか、固まったときの記録の終わり: 時刻 (エポック秒) と、その文。RAM のもの (長い) がなければ、STORED
pub fn kept() -> Option<(u64, &'static [u8])> {
    KEPT.val().1.map(|(pa, len, time)| (time, unsafe { &(&*body(pa))[..len] })).or(*STORED.get())
}

/// 1 秒ごとに (cpu0): 記録がふえていれば残し、そうでなければ時刻だけ。このまま固まって、番犬や人が起こしなおしたら、次の起動で読める
fn note() {
    static LEN: AtomicUsize = AtomicUsize::new(0);
    let (pa, _) = KEPT.val();
    if pa == 0 || BY.load(Ordering::SeqCst) != 0 {
        return;
    }
    let len = crate::kmsg::len();
    if LEN.swap(len, Ordering::Relaxed) != len {
        return save();
    }
    let time = unsafe { &raw mut (*(crate::memlayout::p2v(pa) as *mut Head)).time };
    unsafe { time.write_volatile(crate::timer::epoch_ns() / 1_000_000_000) };
    crate::arch::flush_dcache(time as usize, 8);
}

/// 手順どおりに止めるとき: 残したものを消し、番犬も止める
pub fn forget() {
    if let Some(pet) = DOG.get() {
        pet(false);
    }
    let (pa, _) = KEPT.val();
    if pa != 0 {
        let magic = crate::memlayout::p2v(pa) as *mut u64;
        unsafe { magic.write_volatile(0) };
        crate::arch::flush_dcache(magic as usize, 8);
    }
}

/// 記録の終わりを残す
pub fn save() {
    let (pa, _) = KEPT.val();
    if pa == 0 {
        return;
    }
    let to = unsafe { &mut *body(pa) };
    let n = crate::kmsg::copy(crate::kmsg::len().saturating_sub(to.len()), to);
    let h = Head { magic: MAGIC, len: n, sum: sum(&to[..n]), time: crate::timer::epoch_ns() / 1_000_000_000 };
    let head = crate::memlayout::p2v(pa) as *mut Head;
    unsafe { head.write_volatile(h) };
    // 起こしなおすと、キャッシュにあるだけのものは消える
    crate::arch::flush_dcache(head as usize, KEEP);
}

/// 記録の終わりを、n バイトずつ f に (netconsole)
pub fn tail(mut f: impl FnMut(&[u8])) {
    const PIECE: usize = 1000;
    static BUF: SpinLock<[u8; PIECE]> = SpinLock::new([0; PIECE]);
    let Some(mut b) = BUF.try_lock() else { return };
    let mut at = crate::kmsg::len().saturating_sub(24 * PIECE);
    loop {
        let n = crate::kmsg::copy(at, &mut b[..]);
        if n == 0 {
            return;
        }
        f(&b[..n]);
        at += n;
    }
}
