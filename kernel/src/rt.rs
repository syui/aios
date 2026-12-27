// rt.rs: SCHED_FIFO と SCHED_RR (Linux の kernel/sched/rt.c)。ふつうのもの (sched.rs) より、いつも先に走る。
//
// 優先度の高いものから。同じなら列の順: 起きたもの、sched_yield、100 ms を使いきった RR はうしろへ、割りこまれたものは前へ。
// 走れるようになったら、何もしていない CPU へ、なければ、いちばん低いものを走らせている CPU にすぐ割りこむ (place)。
// FIFO / RR のあいだは sched.rs の組に入らず、cpu.weight と cpu.max も効かない。まちがって回りつづけても、CPU ごとに 1 秒のうち
// 50 ms は、ふつうのものに渡す (Share)
use crate::cell::Bkl;
use crate::proc::{self, Proc, State};
use crate::sched;
use crate::smp::MAXCPU;
use crate::timer::uptime_ns;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

/// スレッドごとの
pub struct Rt {
    /// PI の futex を持っていて、待っているもののいちばん高い優先度まで上げられている (0 は無し。futex.rs の adjust)
    pub boost: u8,
    /// 待っている列での場所 (99 - 優先度、順番)
    at: Option<(u8, i64)>,
    /// RR が使った tick
    used: u32,
    /// 眠りから起きたときの cpu_ns (RLIMIT_RTTIME は、眠らずに走りつづけた時間) と、次に SIGXCPU を送る時間 (us。0 はソフトの上限)
    woke: u64,
    pub xcpu: u64,
}

impl Rt {
    pub const NEW: Rt = Rt { boost: 0, at: None, used: 0, woke: 0, xcpu: 0 };
}

/// 待っているもの: (99 - 優先度、順番、スレッド)。前のほうから走る
static Q: Bkl<Vec<(u8, i64, u16)>> = Bkl::new(Vec::new());

/// いまの優先度: FIFO / RR の 1 から 99 (PI で上げられていれば、それも)。0 はふつうのもの
pub fn prio(p: &Proc) -> u8 {
    (if matches!(p.policy, 1 | 2) { p.rt_priority } else { 0 }).max(p.rt.boost)
}

/// i を列に。front なら、同じ優先度のどれよりも前
fn put(i: usize, front: bool) {
    static ENDS: Bkl<(i64, i64)> = Bkl::new((0, 0));
    let e = ENDS.get();
    let seq = if front {
        e.0 -= 1;
        e.0
    } else {
        e.1 += 1;
        e.1
    };
    let at = (99 - prio(proc::at_slot(i)), seq);
    proc::rt_ent(i).at = Some(at);
    let t = (at.0, at.1, i as u16);
    // (列の場所は、いまのプロセスの使うメモリに数えない)
    let _nobody = crate::heap::as_tag(0);
    let q = Q.get();
    q.insert(q.partition_point(|x| *x < t), t);
}

/// i を列から出す。いたら true
pub fn forget(i: usize) -> bool {
    let Some((r, seq)) = proc::rt_ent(i).at.take() else { return false };
    let q = Q.get();
    if let Ok(k) = q.binary_search(&(r, seq, i as u16)) {
        q.remove(k);
    }
    true
}

/// この CPU で走ってよいもののうち、いちばん前
fn first(cpu: usize) -> Option<usize> {
    Q.get().iter().map(|t| t.2 as usize).find(|&i| proc::sched_cpus(i) >> cpu & 1 != 0)
}

/// cpu で走ってよいものの、いちばん高い優先度 (いなければ 0)
pub fn top(cpu: usize) -> u8 {
    first(cpu).map_or(0, |i| prio(proc::at_slot(i)))
}

// ---- proc.rs から ----

/// i が走れるようになった (眠りから起きた、作られた)
pub fn ready(i: usize) {
    let p = proc::at_slot(i);
    if prio(p) == 0 {
        return sched::ready(i);
    }
    let r = proc::rt_ent(i);
    (r.woke, r.xcpu) = (p.cpu_ns, 0);
    put(i, false);
}

/// 走っている i が、ns 使った
pub fn ran(i: usize, ns: u64) {
    if prio(proc::at_slot(i)) == 0 {
        SHARE[crate::smp::id()].ran.fetch_add(ns, Relaxed);
        sched::ran(i, ns);
    }
}

/// CPU からおりた i が、さいごに ns 使った。again ならまだ走れる。gave なら自分からゆずった: うしろへ
pub fn off(i: usize, ns: u64, again: bool, gave: bool) {
    if prio(proc::at_slot(i)) == 0 {
        SHARE[crate::smp::id()].ran.fetch_add(ns, Relaxed);
        sched::off(i, ns, again, gave);
    } else if again {
        put(i, !gave);
    }
}

/// cpu で次に走らせるもの: FIFO / RR の前のもの、なければふつうのもの (ふつうのものに渡しているあいだは、逆)
pub fn pick(cpu: usize) -> Option<usize> {
    let share = &SHARE[cpu];
    let mut next = if share.fair_turn() { sched::pick(cpu) } else { None };
    if next.is_none() {
        share.until.store(0, Relaxed);
        next = first(cpu).filter(|&i| forget(i)).or_else(|| sched::pick(cpu));
    }
    if next.is_none() {
        share.since.store(0, Relaxed);
    }
    // まだ待っている FIFO / RR のうち、ほかの CPU でも走れるいちばん前のものは、もっと低いものを走らせている CPU へ (Linux の
    // push_rt_tasks)
    if let Some(t) = Q.get().iter().find(|t| proc::sched_cpus(t.2 as usize) & !(1 << cpu) != 0) {
        place(proc::at_slot(t.2 as usize), &mut (1 << cpu));
    }
    next
}

/// cpu で走れるものが待っている
pub fn waiting(cpu: usize) -> bool {
    first(cpu).is_some() || sched::waiting(cpu)
}

/// 走れるようになった p を走らせる CPU を決める (Linux の select_task_rq_rt と push_rt_task): 何も走らせていない CPU があれば起こし、
/// なければ、いちばん低いものを走らせている CPU にゆずらせる (ふつうのもの、低い優先度の順。同じなら、前に走った CPU。どれも
/// 同じか高ければ待つ)。used は、もうほかのものに割りあてた CPU (いっしょに起こされたものが、同じ CPU に集まらないように)。
/// FIFO / RR でなければ、眠っている CPU を起こすだけ
pub fn place(p: &Proc, used: &mut u64) {
    let r = prio(p);
    if r == 0 {
        crate::smp::wake_idle_in(1, p.affinity, p.cpu);
        return;
    }
    let mut low: Option<(u8, bool, usize)> = None;
    for cpu in (0..crate::smp::online()).filter(|c| p.affinity & !*used & 1 << c != 0) {
        let Some(q) = proc::on_cpu(cpu) else {
            // 眠っているか、いま選ぶところ
            *used |= 1 << cpu;
            crate::smp::wake(cpu);
            return;
        };
        let key = (prio(q), cpu != p.cpu, cpu);
        if q.state == State::Running && key.0 < r && !(key.0 == 0 && SHARE[cpu].fair_turn()) && low.is_none_or(|l| key < l) {
            low = Some(key);
        }
    }
    if let Some((_, _, cpu)) = low {
        *used |= 1 << cpu;
        proc::resched(cpu);
        crate::smp::PREEMPTS.fetch_add(1, Relaxed);
    }
}

/// p の優先度が old から変わった (sched_setscheduler と PI。Linux の __sched_setscheduler と rt_mutex_setprio のおしまい):
/// 待っていれば、上がったら列のうしろへ、下がったら前へ入れなおし、走れる CPU をさがす。走っていて下がったなら、待っている
/// ものを見なおす
pub fn changed(p: &mut Proc, old: u8) {
    let (i, new) = (p.slot(), prio(p));
    if new == old {
        return;
    }
    let running = p.state == State::Running;
    if old == 0 {
        // ふつうのものの列から出る。ここまでの分は、そちらに
        proc::charge_fair(p, true);
        sched::leave(i);
        (p.rt.woke, p.rt.xcpu) = (proc::cpu_ns(p), 0);
    }
    if new == 0 && running {
        proc::charge_fair(p, false);
        sched::rejoin(i);
    }
    if p.state == State::Runnable {
        forget(i);
        if new == 0 { sched::ready(i) } else { put(i, new < old) }
        place(p, &mut 0);
    } else if running && new < old {
        proc::resched(p.cpu);
    }
}

/// タイマの割り込みから: 走っている p (FIFO / RR) が、ゆずるか
pub fn tick(p: &mut Proc) -> bool {
    let cpu = crate::smp::id();
    if SHARE[cpu].starved(sched::waiting(cpu)) {
        return true;
    }
    // FIFO は自分からゆずるまで。RR は、使いきったら同じ優先度のもののうしろへ (Linux の task_tick_rt)
    if p.policy != 2 {
        return false;
    }
    p.rt.used += 1;
    if p.rt.used < RR_TICKS.load(Relaxed) as u32 {
        return false;
    }
    p.rt.used = 0;
    p.yielded = top(cpu) == prio(p);
    p.yielded
}

/// ふつうのものが走っている cpu で、FIFO / RR のものが順番を待っているか
pub fn over_fair(cpu: usize) -> bool {
    first(cpu).is_some() && !SHARE[cpu].fair_turn()
}

/// RLIMIT_RTTIME: FIFO / RR のスレッドが、眠らずに走りつづけた時間 (us)。ふつうのものは 0
pub fn time_us(p: &Proc) -> u64 {
    if prio(p) == 0 || p.state != State::Running { 0 } else { proc::cpu_ns(p).saturating_sub(p.rt.woke) / 1000 }
}

/// RR が続けて走れる tick (Linux の RR_TIMESLICE の 100 ms。/proc/sys/kernel/sched_rr_timeslice_ms)
pub static RR_TICKS: AtomicUsize = AtomicUsize::new(RR_DEFAULT);
pub const RR_DEFAULT: usize = crate::timer::HZ as usize / 10;

// ---- ふつうのものの分 ----

/// FIFO / RR が CPU を放さなくても、ふつうのものに 1 秒のうち 50 ms は渡す (Linux の fair server: dl_server)。でないと、
/// 1 つのプログラムのまちがいで、シェルも、それを止める人も走れなくなる。CPU ごとに: ふつうのものが待っていて、950 ms の
/// あいだに 50 ms 走れていなければ、のこりを渡す
struct Share {
    /// 数えはじめ (0 は、待っているふつうのものがない)、それからふつうのものが走った ns、渡しているあいだのおしまい (0 は渡していない)
    since: AtomicU64,
    ran: AtomicU64,
    until: AtomicU64,
}
static SHARE: [Share; MAXCPU] = [const { Share { since: AtomicU64::new(0), ran: AtomicU64::new(0), until: AtomicU64::new(0) } }; MAXCPU];
const SHARE_PERIOD: u64 = 1_000_000_000;
const SHARE_NS: u64 = 50_000_000;

impl Share {
    /// ふつうのものに渡しているあいだか
    fn fair_turn(&self) -> bool {
        let until = self.until.load(Relaxed);
        until != 0 && uptime_ns() < until
    }

    /// tick: FIFO / RR が走っている。ふつうのものに渡しはじめるなら true
    fn starved(&self, waiting: bool) -> bool {
        let (now, since, ran) = (uptime_ns(), self.since.load(Relaxed), self.ran.load(Relaxed));
        if !waiting {
            self.since.store(0, Relaxed);
            return false;
        }
        if since == 0 || ran >= SHARE_NS {
            self.since.store(now, Relaxed);
            self.ran.store(0, Relaxed);
            return false;
        }
        if now.saturating_sub(since) < SHARE_PERIOD - SHARE_NS {
            return false;
        }
        self.since.store(0, Relaxed);
        self.until.store(now + SHARE_NS - ran, Relaxed);
        true
    }
}
