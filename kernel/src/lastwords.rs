// カーネルが落ちたとき (panic) の最後: ほかの CPU を止め、落ちたわけを出し、記録 (kmsg) の終わりを LAN に流し、起こしなおす。
// 画面を GPU のドライバが持っていて、シリアルの口もない PC では、println の字はどこにも出ない。Linux と同じ名前で頼む:
//   panic=N             N 秒たったら起こしなおす (負なら、すぐ。言わなければ止まったまま)
//   netconsole=[PORT]@[IP]/[eth0],[PORT]@IP/[MAC]
//                       落ちたときに、記録の終わりを UDP で送る (Linux の oops_only。送るのは net.rs: register)
//   softlockup_panic=1  大きなロックを 20 秒はなさない CPU があれば、落ちたことにする (そうでなければ、知らせるだけ)
// panic と softlockup_panic は、動いているあいだも /proc/sys/kernel の同じ名前で変えられる
use crate::spinlock::SpinLock;
use core::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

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
        }
        Err(by) if by == me => {}
        Err(_) => crate::halt(),
    }
}

/// ほかの CPU が落ちていれば、止まる
fn stop_if_dying() {
    let by = BY.load(Ordering::SeqCst);
    if by != 0 && by != crate::smp::id() + 1 {
        crate::halt();
    }
}

/// 止められた CPU がいたところ: プロセスの番号、命令の番地と、呼んだところの番地 (0 でおわる)
const DEPTH: usize = 14;
static WHERE: [[AtomicUsize; DEPTH]; crate::smp::MAXCPU] = [const { [const { AtomicUsize::new(0) }; DEPTH] }; crate::smp::MAXCPU];

/// NMI で呼ばれた (pc と fp はそのときのもの)。ほかの CPU が落ちたので止まれというものなら、どこにいたかを書いて止まる
pub fn nmi(pc: usize, fp: usize) {
    let by = BY.load(Ordering::SeqCst);
    if by == 0 || by == crate::smp::id() + 1 {
        return;
    }
    let w = &WHERE[crate::smp::id()];
    w[0].store(crate::proc::try_current().map_or(0, |p| p.pid as usize), Ordering::Relaxed);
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
        print!("NMI backtrace for cpu {} PID: {}: {:#x}", cpu, w[0].load(Ordering::Relaxed), pc);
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
        match STEP.fetch_add(1, Ordering::SeqCst) {
            0 => say(),
            1 => others(),
            2 => {
                if let Some(n) = wait_secs() {
                    println!("Rebooting in {} seconds..", n);
                }
            }
            3 => {
                if let Some(send) = SEND.get() {
                    send();
                }
            }
            4 => {
                if let Some(n) = wait_secs() {
                    spin_ns(n * 1_000_000_000);
                    crate::arch::power::restart();
                }
            }
            _ => crate::halt(),
        }
    }
}

/// kernel.panic と kernel.softlockup_panic に書いた値 (i64::MIN なら、まだだれも書いていない: コマンドラインのもの)
static PANIC: AtomicI64 = AtomicI64::new(i64::MIN);
static LOCKUP: AtomicI64 = AtomicI64::new(i64::MIN);

fn knob(set: &AtomicI64, arg: &str) -> i64 {
    match set.load(Ordering::Relaxed) {
        i64::MIN => crate::dtb::arg(arg).and_then(|v| v.parse::<i32>().ok()).unwrap_or(0) as i64,
        n => n,
    }
}

/// /proc/sys/kernel/panic (秒。負なら、すぐ。0 なら止まったまま)
pub fn panic_timeout() -> i64 {
    knob(&PANIC, "panic")
}

pub fn set_panic_timeout(n: i32) {
    PANIC.store(n as i64, Ordering::Relaxed);
}

/// /proc/sys/kernel/softlockup_panic
pub fn softlockup_panic() -> bool {
    knob(&LOCKUP, "softlockup_panic") == 1
}

pub fn set_softlockup_panic(on: bool) {
    LOCKUP.store(on as i64, Ordering::Relaxed);
}

/// panic のあと起こしなおすまでの秒数 (負なら 0)。言われていないか 0 なら None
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

/// 大きなロックの番を待っている CPU の見張り (smp::lock)。番が進んでいれば、はじめから数えなおす
pub struct Watch {
    serving: usize,
    since: u64,
}

/// これだけ番が進まなければ、止まっている (Linux の softlockup の 2 * watchdog_thresh)
const STUCK_NS: u64 = 20_000_000_000;
/// もう知らせた番 + 1
static TOLD: AtomicUsize = AtomicUsize::new(0);
/// NMI で聞かれている CPU + 1 (trap_fatal が、わけを書く)
static ASKED: AtomicUsize = AtomicUsize::new(0);

impl Watch {
    pub const fn new() -> Watch {
        Watch { serving: usize::MAX, since: 0 }
    }

    /// ときどき呼ぶ。serving は、いまの番、holder は、ロックを持っている CPU (番号 + 1)
    pub fn look(&mut self, serving: usize, holder: usize) {
        let now = crate::timer::uptime_ns();
        if serving != self.serving {
            *self = Watch { serving, since: now };
            return;
        }
        if now - self.since < STUCK_NS || holder == 0 || TOLD.swap(serving + 1, Ordering::SeqCst) == serving + 1 {
            return;
        }
        let cpu = holder - 1;
        if !softlockup_panic() {
            println!("watchdog: BUG: soft lockup - CPU#{} stuck for {}s!", cpu, STUCK_NS / 1_000_000_000);
            return;
        }
        // 止まっている CPU に、どこにいるかを聞く (println は、その CPU がロックを持っているかもしれないので、あとで)
        ASKED.store(holder, Ordering::SeqCst);
        crate::irq::send_nmi(cpu);
        spin_ns(2_000_000_000);
        stop_if_dying();
        panic!("watchdog: BUG: soft lockup - CPU#{} stuck for {}s and does not answer an NMI", cpu, STUCK_NS / 1_000_000_000);
    }
}

/// この CPU は、止まっているのではと聞かれたか
pub fn asked() -> bool {
    ASKED.load(Ordering::SeqCst) == crate::smp::id() + 1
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
