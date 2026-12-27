// シグナル: 送る、ためる、EL0 へ戻るときにハンドラを呼ぶ (Linux arm64 と同じ rt_sigframe)
use crate::arch::sigframe;
use crate::proc::{self, Proc, Shared};
use crate::trap::TrapFrame;
use alloc::vec::Vec;

pub const NSIG: usize = 65;
/// RT シグナルのはじめ (カーネルの番号: glibc と musl の SIGRTMIN はここから 2 つか 3 つ先)
const SIGRTMIN_: i32 = 32;
/// 1 つのスレッドに並べておく RT シグナルの 2 つめからの数の上限 (Linux は RLIMIT_SIGPENDING: ユーザーごと)
const RT_QUEUE_MAX: usize = 4096;

pub const SIGINT: i32 = 2;
pub const SIGQUIT: i32 = 3;
pub const SIGILL: i32 = 4;
pub const SIGTRAP: i32 = 5;
pub const SIGBUS: i32 = 7;
pub const SIGFPE: i32 = 8;
pub const SIGKILL: i32 = 9;
pub const SIGSEGV: i32 = 11;
pub const SIGPIPE: i32 = 13;
pub const SIGALRM: i32 = 14;
pub const SIGTERM: i32 = 15;
pub const SIGCHLD: i32 = 17;
pub const SIGCONT: i32 = 18;
pub const SIGSTOP: i32 = 19;
pub const SIGURG: i32 = 23;
pub const SIGXCPU: i32 = 24;
pub const SIGXFSZ: i32 = 25;
pub const SIGVTALRM: i32 = 26;
pub const SIGPROF: i32 = 27;
pub const SIGWINCH: i32 = 28;
pub const SIGIO: i32 = 29;
pub const SIGSYS: i32 = 31;

pub const SIG_DFL: u64 = 0;
pub const SIG_IGN: u64 = 1;

const SA_NOCLDWAIT: u64 = 0x2;
const SA_ONSTACK: u64 = 0x0800_0000;
const SA_RESTART: u64 = 0x1000_0000;
const SA_NODEFER: u64 = 0x4000_0000;
const SA_RESETHAND: u64 = 0x8000_0000;
const SA_RESTORER: u64 = 0x0400_0000;

const SS_ONSTACK: i32 = 1;
const SS_DISABLE: i32 = 2;
/// ハンドラに入るときに、別のスタックをやめる (Linux の SS_AUTODISARM。戻るときに uc_stack から戻る): swapcontext で
/// ハンドラから抜けるもののため
const SS_AUTODISARM: i32 = i32::MIN;

// si_code
pub const SI_USER: i32 = 0;
/// SIGTRAP の si_code: perf の sigtrap
pub const TRAP_PERF: i32 = 6;
pub const SI_KERNEL: i32 = 0x80;
pub const SI_TIMER: i32 = -2;
pub const SI_TKILL: i32 = -6;
pub const SEGV_MAPERR: i32 = 1;
pub const SEGV_ACCERR: i32 = 2;
pub const CLD_EXITED: i32 = 1;
pub const CLD_KILLED: i32 = 2;
pub const CLD_STOPPED: i32 = 5;
pub const CLD_CONTINUED: i32 = 6;
/// ptrace で止まった (SIGCHLD の si_code)
pub const CLD_TRAPPED: i32 = 4;
/// PTRACE_SETOPTIONS の印 (Linux の include/uapi/linux/ptrace.h)
pub const PTRACE_O_TRACESYSGOOD: u32 = 1;
pub const PTRACE_O_TRACEEXEC: u32 = 0x10;
pub const PTRACE_O_EXITKILL: u32 = 0x10_0000;
pub const PTRACE_O_TRACEVFORKDONE: u32 = 0x20;
pub const PTRACE_O_TRACESECCOMP: u32 = 0x80;
/// PTRACE_EVENT_VFORK_DONE と PTRACE_EVENT_SECCOMP (status >> 16)
pub const PTRACE_EVENT_VFORK_DONE: i32 = 5;
pub const PTRACE_EVENT_SECCOMP: i32 = 7;
/// PTRACE_INTERRUPT の止まり (status >> 16)
pub const PTRACE_EVENT_STOP: i32 = 128;
pub const SIGTSTP: i32 = 20;
pub const SIGTTIN: i32 = 21;
pub const SIGTTOU: i32 = 22;
const SA_NOCLDSTOP: u64 = 0x1;

const EPERM: i64 = 1;
const ESRCH: i64 = 3;
const EINTR: i64 = 4;
const EAGAIN: i64 = 11;
const EFAULT: i64 = 14;

type R = Result<i64, i64>;

#[derive(Clone, Copy)]
pub struct SigAction {
    pub handler: u64,
    pub flags: u64,
    pub restorer: u64,
    pub mask: u64,
}

impl SigAction {
    pub const DFL: SigAction = SigAction { handler: SIG_DFL, flags: 0, restorer: 0, mask: 0 };
}

pub type SigTable = [SigAction; NSIG];

pub fn new_table() -> Shared<SigTable> {
    Shared::new([SigAction::DFL; NSIG])
}

pub fn copy_table(t: &Shared<SigTable>) -> Shared<SigTable> {
    Shared::new(*t.get())
}

/// 無視しているもののほかは既定にした写し (Linux の flush_signal_handlers: exec と CLONE_CLEAR_SIGHAND。sa_flags と sa_mask は
/// みな消える)
pub fn flushed_table(t: &Shared<SigTable>) -> Shared<SigTable> {
    let mut table = *t.get();
    for a in table.iter_mut() {
        *a = SigAction { handler: if a.handler == SIG_IGN { SIG_IGN } else { SIG_DFL }, ..SigAction::DFL };
    }
    Shared::new(table)
}

/// ためておくシグナルの付帯情報 (siginfo のうち使うもの)
#[derive(Clone, Copy)]
pub struct SigInfo {
    pub code: i32,
    pub pid: u32,
    pub uid: u32,
    pub addr: u64,
    pub status: i32,
    pub value: u64,
    pub timerid: i32,
    /// ためた順の番号 (queue がつける。PTRACE_PEEKSIGINFO がためた順に見せる: Linux の pending の list の順)
    pub seq: u64,
}

impl SigInfo {
    pub const ZERO: SigInfo = SigInfo { code: 0, pid: 0, uid: 0, addr: 0, status: 0, value: 0, timerid: 0, seq: 0 };

    pub fn from(code: i32) -> SigInfo {
        let (pid, uid) = proc::current_ids();
        SigInfo { code, pid, uid, ..SigInfo::ZERO }
    }
}

#[derive(Clone, Copy)]
pub struct AltStack {
    pub sp: u64,
    pub size: u64,
    pub flags: i32,
}

impl AltStack {
    pub const NONE: AltStack = AltStack { sp: 0, size: 0, flags: SS_DISABLE };

    /// sp がこのスタックの中か (Linux の on_sig_stack: SS_AUTODISARM なら、ハンドラの中ではもうやめているので、いつも外)
    fn on(&self, sp: u64) -> bool {
        self.flags & SS_AUTODISARM == 0 && self.has(sp)
    }

    fn has(&self, sp: u64) -> bool {
        sp > self.sp && sp - self.sp <= self.size
    }

    /// sigaltstack と、sigreturn の uc_stack から決める (Linux の do_sigaltstack): 使っているあいだは EPERM、知らない印は
    /// EINVAL、小さければ ENOMEM
    fn set(&mut self, new: AltStack, user_sp: u64) -> Result<(), i64> {
        if self.on(user_sp) {
            return Err(-EPERM);
        }
        match new.flags & !SS_AUTODISARM {
            SS_DISABLE => *self = AltStack { flags: new.flags, ..AltStack::NONE },
            0 | SS_ONSTACK if new.size < crate::arch::abi::MINSIGSTKSZ => return Err(-12),
            0 | SS_ONSTACK => *self = new,
            _ => return Err(crate::why::inval()),
        }
        Ok(())
    }
}

/// POSIX タイマー (timer_create)
pub struct PosixTimer {
    pub id: i32,
    /// 作ったときの時計と、いまの期限の時計 (壁の時計のものは、時刻 (TIMER_ABSTIME) なら壁の時計、長さなら起動からの時計:
    /// Linux の clock_realtime と clock_monotonic の k_clock)。CPU の時計のもの (posix-cpu-timers) は tick ごとに見る
    pub clock: crate::timer::Clock,
    pub base: crate::timer::Clock,
    pub signo: i32,
    /// SIGEV_SIGNAL (0), SIGEV_NONE (1), SIGEV_THREAD_ID (4)
    pub notify: i32,
    pub tid: u32,
    pub value: u64,
    /// /proc/PID/timers の ClockID (CPU の時計の CLOCK_PROCESS_CPUTIME_ID と THREAD は Linux の PROCESS_CLOCK と
    /// THREAD_CLOCK: -6 と -2)
    pub clockid: i32,
    /// 次に鳴る時刻 (base の時計の ns、0 なら止まっている) と、くり返しの間隔 (ns)。シグナルが来ていてまだ受けとられて
    /// いないあいだ (queued) は、鳴った時刻のまま止まっている
    pub deadline: u64,
    pub interval: u64,
    /// さいごに受けとったシグナルの si_overrun (timer_getoverrun。Linux の it_overrun_last)
    pub overrun: i32,
    /// シグナルが来ていて、まだ受けとられていない (Linux の posixtimer の sigqueue: タイマーごとに 1 つだけ。くり返しは
    /// 受けとったときに鳴らしなおす) と、そのシグナルの印 (SigInfo の addr。settime で変わり、古いものは捨てる)
    pub queued: bool,
    pub sig_seq: u64,
    /// 期限を待つところ
    pub due: crate::timer::Hr,
}

/// 落ちたプロセスの知らせ (シリアルにも出る) は 5 秒に 10 こまで。ロボットの子のように、わざと自分に SIGABRT を送って死ぬものが
/// 続くと、シリアルが詰まって遅くなり、CI のログもそれで埋まっていた
fn report_allowed() -> bool {
    static SAY: crate::kmsg::Ratelimit = crate::kmsg::Ratelimit::new();
    SAY.ok("signal: reports of killed processes")
}

const fn bit(sig: i32) -> u64 {
    1 << (sig - 1)
}

pub const UNBLOCKABLE: u64 = bit(SIGKILL) | bit(SIGSTOP);

enum Default {
    Ignore,
    Terminate,
    Stop,
}

/// 止めるシグナル (SIGSTOP, SIGTSTP, SIGTTIN, SIGTTOU)
const STOP_MASK: u64 = bit(SIGSTOP) | bit(SIGTSTP) | bit(SIGTTIN) | bit(SIGTTOU);

fn default_action(sig: i32) -> Default {
    match sig {
        SIGCHLD | SIGCONT | SIGURG | SIGWINCH => Default::Ignore,
        SIGSTOP | SIGTSTP | SIGTTIN | SIGTTOU => Default::Stop,
        _ => Default::Terminate,
    }
}

pub fn action(p: &Proc, sig: i32) -> SigAction {
    p.sigacts.as_ref().map_or(SigAction::DFL, |t| t.get()[sig as usize])
}

/// 送っても何も起きないか (無視、または既定が無視)
fn ignored(p: &Proc, sig: i32) -> bool {
    let a = action(p, sig);
    a.handler == SIG_IGN || (a.handler == SIG_DFL && matches!(default_action(sig), Default::Ignore))
}

/// PID の namespace の 1 番に届かないシグナルか (Linux の SIGNAL_UNKILLABLE): 受けると言っていないもの。KILL と STOP は、中から送られた
/// ものだけ (外からと、カーネルからのものは届く)。中のものが、入れものの 1 番を止めて、みなを終わらせることのないように
fn shielded(t: &Proc, sig: i32, info: &SigInfo) -> bool {
    if !crate::ns::unkillable(t) || action(t, sig).handler != SIG_DFL {
        return false;
    }
    if bit(sig) & UNBLOCKABLE == 0 {
        return true;
    }
    // 送った人は、いまのプロセス (si_code が 0 以下で、タイマーでないもの)
    let from_outside = info.code <= 0 && info.code != SI_TIMER && !crate::ns::sees(t);
    !(info.code == SI_KERNEL || from_outside)
}

/// かならず受けさせるもの (フォールトなど) で終わる 1 番は、もう守らない (Linux の force_sig_info_to_task)
fn unshield(t: &Proc, sig: i32) {
    if t.ptracer == 0 && action(t, sig).handler == SIG_DFL {
        crate::ns::make_killable(t);
    }
}

/// ブロックしているか無視しているか (端末が SIGTTIN / SIGTTOU の代わりに EIO を返す)
pub fn blocked_or_ignored(p: &Proc, sig: i32) -> bool {
    p.sig_mask & bit(sig) != 0 || action(p, sig).handler == SIG_IGN
}

/// 来ていて (ブロックしていない)、ハンドラがなく既定で終わるシグナルがあるか (Linux の complete_signal の sig_fatal:
/// それは SIGKILL と同じく、cgroup.freeze で凍っていても終わらせる。ptrace されていれば tracer に見せるので SIGKILL だけ)
pub fn fatal_pending(p: &Proc) -> bool {
    let pend = (p.sig_pending | p.sig_shared) & !p.sig_mask;
    if p.ptracer != 0 {
        return pend & bit(SIGKILL) != 0;
    }
    (1..NSIG as i32).any(|s| pend & bit(s) != 0 && action(p, s).handler == SIG_DFL && matches!(default_action(s), Default::Terminate) && (s == SIGKILL || !crate::ns::unkillable(p)))
}

/// いま受け取れるシグナルがあるか (sleep を中断する)。cgroup.freeze で凍らせるように言われたものも (Linux の
/// cgroup_freeze_task の signal_wake_up: システムコールから出て、シグナルの道で凍る)
pub fn deliverable(p: &Proc) -> bool {
    (p.sig_pending | p.sig_shared) & !p.sig_mask != 0 || p.pt_interrupt || (p.freezing && !p.frozen)
}

/// フォールトなど、来たら先に受けとるもの (Linux の SYNCHRONOUS_MASK)
const SYNCHRONOUS: u64 = bit(SIGSEGV) | bit(SIGBUS) | bit(SIGILL) | bit(SIGTRAP) | bit(SIGFPE) | bit(SIGSYS);

/// 来ているもののうち allowed の中で次に受けとるものを取り出す (Linux の dequeue_signal と next_signal): スレッドに
/// 来たもの (sig_pending) をプロセスに来たもの (sig_shared) より先に。それぞれの中では同期のもの (フォールト) を先に、
/// あとは番号の小さいものから
fn dequeue(p: &mut Proc, allowed: u64) -> Option<(i32, SigInfo)> {
    loop {
        let (sig, mut info) = dequeue_one(p, allowed)?;
        // タイマーのもの (posix_timers が置く: Linux の posixtimer_deliver_signal と、SIGALRM で itimer を鳴らしなおす
        // dequeue_signal)。false なら捨てて次へ
        if sig == SIGALRM || (info.code == SI_TIMER && info.addr != 0) {
            let f = ON_DEQUEUE.load(core::sync::atomic::Ordering::Acquire);
            if f != 0 {
                // SAFETY: on_dequeue が DequeueHook だけを置く
                let f: DequeueHook = unsafe { core::mem::transmute::<usize, DequeueHook>(f) };
                if !f(p, sig, &mut info) {
                    continue;
                }
            }
        }
        return Some((sig, info));
    }
}

/// シグナルを受けとるときに呼ぶもの (タイマーのシグナル: SI_TIMER で addr が 0 でないものと SIGALRM)。false なら捨てる
pub type DequeueHook = fn(&mut Proc, i32, &mut SigInfo) -> bool;
static ON_DEQUEUE: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// main.rs が posix_timers のものを置く
pub fn on_dequeue(f: DequeueHook) {
    ON_DEQUEUE.store(f as usize, core::sync::atomic::Ordering::Release);
}

/// SIG_IGN だったシグナルを無視しなくなったときに呼ぶもの (posix_timers)
pub type HeardHook = fn(&mut Proc, i32);
static ON_HEARD: crate::cell::Early<Option<HeardHook>> = crate::cell::Early::new(None);

/// main.rs が posix_timers のものを置く
pub fn on_heard(f: HeardHook) {
    ON_HEARD.set(Some(f));
}

/// 異常で落ちるプロセスを覚えるもの (crash.rs)
pub type FatalHook = fn(&mut Proc, &TrapFrame, i32, &SigInfo);
static ON_FATAL: crate::cell::Early<Option<FatalHook>> = crate::cell::Early::new(None);

/// main.rs が crash のものを置く
pub fn on_fatal(f: FatalHook) {
    ON_FATAL.set(Some(f));
}

/// いまのプロセスが、seccomp の決まりでシステムコール nr のところで殺される (シグナルとしては届かない): 覚える
pub fn seccomp_killed(tf: &TrapFrame, nr: u64) {
    if report_allowed()
        && let Some(f) = ON_FATAL.get()
    {
        // SYS_SECCOMP (1)
        let info = SigInfo { code: 1, addr: tf.pc(), status: nr as i32, ..SigInfo::from(1) };
        f(proc::current(), tf, SIGSYS, &info);
    }
}

fn dequeue_one(p: &mut Proc, allowed: u64) -> Option<(i32, SigInfo)> {
    for shared in [false, true] {
        let set = if shared { p.sig_shared } else { p.sig_pending } & allowed;
        if set != 0 {
            let s = if set & SYNCHRONOUS != 0 { set & SYNCHRONOUS } else { set };
            let sig = s.trailing_zeros() as i32 + 1;
            // 同じ RT シグナルがまだ並んでいれば、次のものを先頭にして印は残す (Linux の collect_signal)
            let next = p.sig_more.iter().position(|e| e.0 == shared && e.1 == sig).map(|i| p.sig_more.remove(i).2);
            return Some(if shared {
                let info = p.sig_shared_info.as_ref().map_or(SigInfo::ZERO, |i| i[sig as usize]);
                match next {
                    Some(n) => p.sig_shared_info.get_or_insert_with(|| alloc::boxed::Box::new([SigInfo::ZERO; NSIG]))[sig as usize] = n,
                    None => p.sig_shared &= !bit(sig),
                }
                (sig, info)
            } else {
                let info = p.sig_info[sig as usize];
                match next {
                    Some(n) => p.sig_info[sig as usize] = n,
                    None => p.sig_pending &= !bit(sig),
                }
                (sig, info)
            });
        }
    }
    None
}

// ---- プロセスに来たものを預かるスレッド ----
// プロセスに来たシグナル (Linux の signal->shared_pending) は、送ったときに選んだスレッドが sig_shared に預かる。受けとれる
// (ブロックしていないか、sigtimedwait で待っている) スレッドが 1 つでもいれば、いつもそういうスレッドが持っているように、
// マスクが変わるたびに動かす: ブロックを外したものはほかのスレッドから引きとり (claim)、ブロックしたものと終わるものは
// 受けとれるほかのスレッドへわたす (retarget)。だれも受けとれないものは、預かったまま待つ (代表の sig_held に印)

/// t がいま sig を受けとれるか (Linux の wants_signal: sigwaitinfo などで待つあいだは blocked から外している。終わりはじめた
/// ものは受けとらない)
fn wants(t: &Proc, sig: i32) -> bool {
    !t.exiting && !t.killed && (t.sig_mask & bit(sig) == 0 || t.sigwait & bit(sig) != 0)
}

/// ほかのスレッドと分けていない (スレッドを作れば sigacts を分ける: CLONE_THREAD には CLONE_SIGHAND が要る)
fn alone(p: &Proc) -> bool {
    p.sigacts.as_ref().is_none_or(|t| t.private())
}

/// from の預かる sig を to に (並びごと、ためた順に)。ふつうのシグナルがどちらにもあれば、to のものだけ残す (タイマーのものは、みな)
fn move_shared(from: &mut Proc, to: &mut Proc, sig: i32) {
    let b = bit(sig);
    let take = |p: &mut Proc, v: &mut Vec<SigInfo>| {
        if p.sig_shared & b != 0 {
            v.push(p.sig_shared_info.as_ref().map_or(SigInfo::ZERO, |i| i[sig as usize]));
            v.extend(p.sig_more.extract_if(.., |e| e.0 && e.1 == sig).map(|e| e.2));
            p.sig_shared &= !b;
        }
    };
    let mut v = Vec::new();
    take(to, &mut v);
    let had = v.len();
    take(from, &mut v);
    if sig < SIGRTMIN_ && had > 0 {
        let mut n = 0;
        v.retain(|i| {
            n += 1;
            n <= had || i.code == SI_TIMER && i.addr != 0
        });
    }
    v.sort_by_key(|i| i.seq);
    let mut v = v.into_iter();
    let Some(first) = v.next() else { return };
    to.sig_shared_info.get_or_insert_with(|| alloc::boxed::Box::new([SigInfo::ZERO; NSIG]))[sig as usize] = first;
    to.sig_shared |= b;
    to.sig_more.extend(v.map(|i| (true, sig, i)));
}

/// だれも受けとれずに預かっているかもしれないもの (代表の sig_held) に set を足す。signalfd で待つものを起こす
fn hold(tgid: u32, set: u64) {
    if let Some(l) = proc::find_leader(tgid) {
        l.sig_held |= set;
    }
    proc::wakeup(fd_chan(tgid));
    proc::poll_wake(fd_chan(tgid));
}

/// from の預かる set を、受けとれるほかのスレッドへ (Linux の retarget_shared_pending)。gone は from が終わるとき: 受けとれる
/// ものがいなければ、つづくスレッドのだれか (みな終わるところなら代表) に預ける
fn retarget(from: &mut Proc, set: u64, gone: bool) {
    let set = set & from.sig_shared;
    if set == 0 || alone(from) {
        return;
    }
    let me = from.pid;
    let mut ths = proc::threads_of(from.tgid);
    ths.retain(|t| t.pid != me);
    let mut held = 0;
    for sig in (1..NSIG as i32).filter(|&s| set & bit(s) != 0) {
        if let Some(t) = ths.iter_mut().find(|t| wants(t, sig)) {
            move_shared(from, t, sig);
            proc::interrupt(t);
            continue;
        }
        held |= bit(sig);
        if gone {
            let i = ths.iter().position(|t| !t.exiting && !t.killed).or_else(|| ths.iter().position(|t| t.is_leader()));
            if let Some(i) = i {
                move_shared(from, ths[i], sig);
            }
        }
    }
    if held != 0 {
        hold(from.tgid, held);
    }
}

/// ほかのスレッドが受けとれずに預かっている set を p に (p がそれを受けとれるようになったか、signalfd で読む)
fn claim(p: &mut Proc, set: u64) {
    if alone(p) {
        return;
    }
    // ふだんは代表の印を見るだけ
    let Some(l) = proc::find_leader(p.tgid) else { return };
    if l.sig_held & set == 0 {
        return;
    }
    let mut held = 0;
    for t in proc::threads_of(p.tgid) {
        if t.pid != p.pid {
            let take = t.sig_shared & t.sig_mask & set;
            for sig in (1..NSIG as i32).filter(|&s| take & bit(s) != 0) {
                move_shared(t, p, sig);
            }
        }
        held |= t.sig_shared & t.sig_mask;
    }
    l.sig_held = held | p.sig_shared & p.sig_mask;
}

/// プロセスに来てたまっているもの (どのスレッドが預かっていても)
fn shared_set(p: &Proc) -> u64 {
    if alone(p) { p.sig_shared } else { proc::threads_of(p.tgid).iter().fold(0, |a, t| a | t.sig_shared) }
}

/// p (いまのスレッド) のブロックするシグナルを変える (Linux の set_current_blocked)。sig_mask はここでだけ変える
fn set_mask(p: &mut Proc, new: u64) {
    let old = core::mem::replace(&mut p.sig_mask, new);
    if p.sig_shared & new & !old != 0 {
        retarget(p, new & !old, false);
    }
    if old & !new != 0 {
        claim(p, old & !new);
    }
}

/// スレッドが終わりはじめる (Linux の exit_signals): もう何も受けとらない。預かっていたものはほかのスレッドへ
pub fn exiting(p: &mut Proc) {
    p.exiting = true;
    p.sigwait = 0;
    p.saved_mask = None;
    p.sig_mask = !0;
    discard_own(p);
    retarget(p, !0, true);
}

/// スレッドあてのものを捨てる
fn discard_own(p: &mut Proc) {
    p.sig_pending = 0;
    p.sig_more.retain(|e| e.0);
}

/// たまっている sig を捨てる (スレッドに来たものもプロセスに来たものも)
fn discard(p: &mut Proc, mask: u64) {
    p.sig_pending &= !mask;
    p.sig_shared &= !mask;
    if !p.sig_more.is_empty() {
        p.sig_more.retain(|e| mask & bit(e.1) == 0);
    }
}

/// t にたまっている sig (shared ならプロセスに来て、t が預かっているもの)
pub fn queued(t: &Proc, shared: bool, sig: i32) -> impl Iterator<Item = &SigInfo> {
    let (set, first) = if shared { (t.sig_shared, t.sig_shared_info.as_deref()) } else { (t.sig_pending, Some(&t.sig_info)) };
    let first = first.filter(|_| set & bit(sig) != 0).map(|i| &i[sig as usize]);
    first.into_iter().chain(t.sig_more.iter().filter(move |e| e.0 == shared && e.1 == sig).map(|e| &e.2))
}

/// タイマーの出した sig (印 seq) が、まだ受けとられていなければ捨てる: プロセス (Ok) かスレッド (Err) に来たもの
pub fn unqueue(to: Result<u32, u32>, sig: i32, seq: u64) {
    let mine = |i: &SigInfo| i.code == SI_TIMER && i.addr == seq;
    let shared = to.is_ok();
    let ths = to.map_or_else(|tid| proc::find_thread(tid).into_iter().collect(), proc::threads_of);
    for t in ths {
        if (if shared { t.sig_shared } else { t.sig_pending }) & bit(sig) == 0 {
            continue;
        }
        let at = t.sig_more.iter().position(|e| e.0 == shared && e.1 == sig && mine(&e.2));
        let first = if shared { t.sig_shared_info.as_ref().is_some_and(|i| mine(&i[sig as usize])) } else { mine(&t.sig_info[sig as usize]) };
        if let Some(i) = at {
            t.sig_more.remove(i);
        } else if first {
            // (ほかの sig を先に取りださないように、sig だけ。つづくものが頭になる)
            let set = if shared { (core::mem::take(&mut t.sig_pending), 0) } else { (0, core::mem::take(&mut t.sig_shared)) };
            dequeue_one(t, bit(sig));
            t.sig_pending |= set.0;
            t.sig_shared |= set.1;
        } else {
            continue;
        }
        return;
    }
}

/// ためている順のシグナルの列 (PTRACE_PEEKSIGINFO: Linux の pending の list)。shared ならプロセスに来たもの (スレッド
/// グループのみなが預かっているもの)、でなければスレッド t に来たもの
pub fn pending_list(t: &Proc, shared: bool) -> alloc::vec::Vec<(i32, SigInfo)> {
    let mut v = alloc::vec::Vec::new();
    let mut take = |p: &Proc| {
        let (set, first) = if shared { (p.sig_shared, p.sig_shared_info.as_deref()) } else { (p.sig_pending, Some(&p.sig_info)) };
        for sig in 1..NSIG as i32 {
            if set & bit(sig) != 0 {
                v.push((sig, first.map_or(SigInfo::ZERO, |i| i[sig as usize])));
            }
        }
        v.extend(p.sig_more.iter().filter(|e| e.0 == shared).map(|e| (e.1, e.2)));
    };
    if shared {
        for th in proc::threads_of(t.tgid) {
            take(th);
        }
    } else {
        take(t);
    }
    v.sort_by_key(|e| e.1.seq);
    v
}

/// ためた順の番号
static SEQ: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);

/// /proc/PID/status のシグナルの行 (SigQ、SigPnd、ShdPnd、SigBlk、SigIgn、SigCgt: Linux の task_sig)。leader は見る
/// スレッド、shared はスレッドグループのみなのプロセスに来たもの。SigQ の上限は RLIMIT_SIGPENDING のソフト (Linux と同じ)
/// 無視するシグナルとハンドラのあるシグナル (/proc/PID/status の SigIgn と SigCgt、stat の sigignore と sigcatch)
pub fn ign_cgt(p: &Proc) -> (u64, u64) {
    let (mut ign, mut cgt) = (0u64, 0u64);
    for sig in 1..NSIG as i32 {
        match action(p, sig).handler {
            SIG_DFL => {}
            SIG_IGN => ign |= bit(sig),
            _ => cgt |= bit(sig),
        }
    }
    (ign, cgt)
}

pub fn status_text(p: &Proc, shared: u64, queued: u32) -> alloc::string::String {
    let (ign, cgt) = ign_cgt(p);
    alloc::format!(
        "SigQ:\t{}/{}\nSigPnd:\t{:016x}\nShdPnd:\t{:016x}\nSigBlk:\t{:016x}\nSigIgn:\t{:016x}\nSigCgt:\t{:016x}\n",
        queued,
        crate::proc::rlimit(p, crate::proc::RLIMIT_SIGPENDING)[0],
        p.sig_pending,
        shared,
        p.sig_mask,
        ign,
        cgt
    )
}

// ---- 送る ----

/// スレッド t に送る
pub fn send_thread(t: &mut Proc, sig: i32, info: SigInfo) {
    queue(t, sig, info, false);
}

/// t にためる (shared ならプロセスに来たものとして: send_group が選んだスレッドに預ける)
fn queue(t: &mut Proc, sig: i32, info: SigInfo, shared: bool) {
    // カーネルのスレッド (proc::kthread) は受けとらない (Linux の kthread と同じ: 送れるが何も起きない)
    if t.kthread {
        return;
    }
    // init は、ハンドラを登録したシグナルしか受け取らない (SIGKILL も効かない)
    if t.tgid == 1 && action(t, sig).handler == SIG_DFL {
        return;
    }
    // カーネルが自分に出したフォールトなど
    if info.code > 0 && bit(sig) & SYNCHRONOUS != 0 {
        unshield(t, sig);
    }
    let shielded = shielded(t, sig, &info);
    if sig == SIGKILL {
        if !shielded {
            proc::kill_group(t.tgid, sig);
        }
        return;
    }
    // SIGCONT は無視されていても、止まっているグループを動かす。
    // 止めるシグナルが来たら、たまっている SIGCONT は捨てる (逆も)
    if sig == SIGCONT {
        continue_group(t.tgid);
    } else if bit(sig) & STOP_MASK != 0 {
        discard(t, bit(SIGCONT));
    }
    let b = bit(sig);
    // ブロックされていない無視されるシグナルは捨てる
    // 無視するものは捨てる (ptrace されていれば tracer に見せる: Linux の sig_ignored)
    if t.sig_mask & b == 0 && (shielded || ignored(t, sig)) && t.ptracer == 0 {
        return;
    }
    // もう来ているなら、はじめのものの情報を残す (Linux の legacy_queue: ふつうのシグナルは 2 つめを捨てる)。スレッドに
    // 来たものとプロセスに来たものは別にたまる
    // RT シグナル (32 から) は来た数だけならべる (Linux の __send_signal: legacy_queue でないもの)。タイマーのものは、ふつうの
    // シグナルでもタイマーごとに 1 つずつ (Linux の posixtimer_send_sigqueue。数はタイマーの数まで)
    let info = SigInfo { seq: SEQ.fetch_add(1, core::sync::atomic::Ordering::Relaxed), ..info };
    let more = sig >= SIGRTMIN_ && t.sig_more.len() < RT_QUEUE_MAX || info.code == SI_TIMER && info.addr != 0;
    if shared {
        if t.sig_shared & b == 0 {
            t.sig_shared_info.get_or_insert_with(|| alloc::boxed::Box::new([SigInfo::ZERO; NSIG]))[sig as usize] = info;
        } else if more {
            t.sig_more.push((true, sig, info));
        }
        t.sig_shared |= b;
    } else {
        if t.sig_pending & b == 0 {
            t.sig_info[sig as usize] = info;
        } else if more {
            t.sig_more.push((false, sig, info));
        }
        t.sig_pending |= b;
    }
    GEN.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    if t.sig_mask & b == 0 || t.sigwait & b != 0 {
        proc::interrupt(t);
    } else {
        // ブロックしたまま来たもの: signalfd を読む・待つもの (read は wakeup、poll と epoll は poll_wake) を起こす
        if shared {
            hold(t.tgid, b);
        } else {
            proc::wakeup(fd_chan(t.tgid));
            proc::poll_wake(fd_chan(t.tgid));
        }
    }
}

/// シグナルが来るたびに進む版 (signalfd の epoll の event_gen)
pub static GEN: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

static FD_CHAN: u8 = 0;

/// プロセス (tgid) にブロックしたシグナルが来るのを待つチャンネル (signalfd。ほかのものとぶつかっても、起きた側が
/// 見なおすだけ)
pub fn fd_chan(tgid: u32) -> usize {
    (&raw const FD_CHAN as usize) ^ ((tgid as usize) << 16)
}

/// いまのスレッドかプロセスに来ている mask のシグナルを 1 つとり出す (番号の小さいものから。signalfd の read)
pub fn take(mask: u64) -> Option<(i32, SigInfo)> {
    let p = proc::current();
    let set = mask & !UNBLOCKABLE;
    claim(p, set);
    dequeue(p, set)
}

/// いまのスレッドかプロセスに mask のシグナルが来ているか
pub fn pending_in(mask: u64) -> bool {
    let p = proc::current();
    let set = mask & !UNBLOCKABLE;
    // ほかのスレッドが預かっているものは、代表に印があるときだけ見る
    (p.sig_pending | p.sig_shared) & set != 0
        || !alone(p) && proc::find_leader(p.tgid).is_some_and(|l| l.sig_held & set != 0) && shared_set(p) & set != 0
}

/// signalfd の read の形 (struct signalfd_siginfo、128 バイト)。どの欄を埋めるかは Linux の signalfd_copyinfo と
/// siginfo_layout と同じく si_code で決める: カーネルの出すもの (0 < code < SI_KERNEL) はシグナルごと、SI_TIMER は
/// タイマー、ほかの負のもの (sigqueue、tgkill など) は pid・uid と値、のこり (kill) は pid と uid
pub fn signalfd_info(sig: i32, i: &SigInfo) -> [u8; 128] {
    let mut b = [0u8; 128];
    put(&mut b, 0, &(sig as u32).to_le_bytes());
    put(&mut b, 8, &i.code.to_le_bytes());
    let pid = crate::ns::local_or_0(i.pid).to_le_bytes();
    match i.code {
        // SIGIO の知らせ (fasync.rs): ssi_fd と ssi_band
        c if crate::fasync::poll_layout(sig, c) => {
            put(&mut b, 20, &i.status.to_le_bytes());
            put(&mut b, 28, &(i.addr as u32).to_le_bytes());
        }
        c if c > SI_USER && c < SI_KERNEL => match sig {
            SIGCHLD => {
                put(&mut b, 12, &pid);
                put(&mut b, 16, &i.uid.to_le_bytes());
                put(&mut b, 40, &i.status.to_le_bytes());
            }
            // seccomp の TRAP: si_errno (timerid に)、ssi_syscall、ssi_call_addr、ssi_arch
            SIGSYS => {
                put(&mut b, 4, &i.timerid.to_le_bytes());
                put(&mut b, 84, &i.status.to_le_bytes());
                put(&mut b, 88, &i.addr.to_le_bytes());
                put(&mut b, 96, &crate::syscall::AUDIT_ARCH.to_le_bytes());
            }
            SIGSEGV | SIGBUS | SIGILL | SIGFPE | SIGTRAP => put(&mut b, 72, &i.addr.to_le_bytes()),
            _ => {
                put(&mut b, 12, &pid);
                put(&mut b, 16, &i.uid.to_le_bytes());
            }
        },
        SI_TIMER => {
            put(&mut b, 24, &i.timerid.to_le_bytes());
            put(&mut b, 32, &i.status.to_le_bytes());
            put(&mut b, 44, &(i.value as i32).to_le_bytes());
            put(&mut b, 48, &i.value.to_le_bytes());
        }
        c if c < 0 => {
            put(&mut b, 12, &pid);
            put(&mut b, 16, &i.uid.to_le_bytes());
            put(&mut b, 44, &(i.value as i32).to_le_bytes());
            put(&mut b, 48, &i.value.to_le_bytes());
        }
        _ => {
            put(&mut b, 12, &pid);
            put(&mut b, 16, &i.uid.to_le_bytes());
        }
    }
    b
}

/// seccomp の TRAP: 自分のスレッドに SIGSYS を送る。ブロックか無視していたら受け取れないので終わる (Linux と同じ)
pub fn force_sigsys(nr: u64, pc: u64, errno: u16) {
    let p = proc::current();
    if p.sig_mask & bit(SIGSYS) != 0 || ignored(p, SIGSYS) {
        proc::die(SIGSYS);
    }
    // SYS_SECCOMP (1)
    let info = SigInfo { code: 1, addr: pc, status: nr as i32, timerid: errno as i32, ..SigInfo::from(1) };
    send_thread(p, SIGSYS, info);
}

/// プロセス (スレッドグループ) に送る。受け取れるスレッドを選ぶ
pub fn send_group(tgid: u32, sig: i32, info: SigInfo) -> Result<(), i64> {
    let b = bit(sig);
    let mut threads = proc::threads_of(tgid);
    if threads.is_empty() {
        return Err(-ESRCH);
    }
    // 受けとれるスレッド (代表を先に)。いなければ、もう同じものを預かっているもの (ふつうのシグナルは 1 つだけたまる)、
    // でなければまだ終わっていないもの
    let find = |f: &dyn Fn(&Proc) -> bool| threads.iter().position(|t| f(t));
    let pick = find(&|t| t.pid == tgid && wants(t, sig))
        .or_else(|| find(&|t| wants(t, sig)))
        .or_else(|| find(&|t| t.sig_shared & b != 0))
        .or_else(|| find(&|t| !t.exiting))
        .unwrap_or(0);
    // プロセスに来たもの (Linux の shared_pending): 選んだスレッドに預け、スレッドに来たものよりあとで受けとる
    queue(threads.swap_remove(pick), sig, info, true);
    Ok(())
}

/// 終わった子のことを親 (代表スレッド) に sig (ふつうは SIGCHLD) で知らせる。代表がブロックしていない無視されるシグナル (ハンドラの
/// ない SIGCHLD はふつうこれ) なら、send_group も代表を選んで捨てるので、スレッドを集めずに捨てる (子が終わるたびに)
pub fn send_chld(parent: &Proc, sig: i32, info: SigInfo) {
    let b = bit(sig);
    if parent.state != proc::State::Zombie && parent.sig_mask & b == 0 && ignored(parent, sig) && parent.ptracer == 0 {
        return;
    }
    let _ = send_group(parent.tgid, sig, info);
}

/// 送り主が送ってよいか (Linux の check_kill_permission: uid が合うか CAP_KILL、でなければ EPERM。それから
/// security_task_kill: landlock の scope (相手が層の外なら EPERM。同じスレッドグループはよい)、それから LSM のフック
/// (AppArmor の signal の決まりで、だめなら EACCES))
pub fn can_signal(target: &Proc, sig: i32) -> Result<(), i64> {
    // audit が見る (auditd に送られるもの: AUDIT_SIGNAL_INFO)
    crate::security::audit_signal_info(target.tgid, sig);
    let me = proc::current();
    let (a, b) = (&me.cred, &target.cred);
    // 同じプロセスのスレッドどうしはいつでも。SIGCONT は同じセッションになら送れる (止めたジョブを続けさせるシェル)
    let near = me.tgid == target.tgid || sig == SIGCONT && me.sid == target.sid;
    if !(near || a.euid == b.suid || a.euid == b.uid || a.uid == b.suid || a.uid == b.uid || a.capable(crate::cred::CAP_KILL)) {
        return Err(-EPERM);
    }
    crate::security::task_kill(target, sig)
}

/// 例外など、今のスレッドに必ず届けるもの (ブロックや無視は外す)
pub fn force(sig: i32, info: SigInfo) {
    let p = proc::current();
    let b = bit(sig);
    let a = action(p, sig);
    if p.sig_mask & b != 0 || a.handler == SIG_IGN {
        if let Some(t) = p.sigacts.as_ref() {
            t.get()[sig as usize].handler = SIG_DFL;
        }
        set_mask(p, p.sig_mask & !b);
    }
    unshield(p, sig);
    p.sig_pending |= b;
    p.sig_info[sig as usize] = info;
}

/// ハンドラを呼ばずに sig で終わらせる (Linux の force_exit_sig)
pub fn force_exit(sig: i32) {
    if let Some(t) = proc::current().sigacts.as_ref() {
        t.get()[sig as usize].handler = SIG_DFL;
    }
    force(sig, SigInfo::from(SI_KERNEL));
}

/// プロセスグループ全体に送る
pub fn send_pgrp(pgid: u32, sig: i32, info: SigInfo) -> usize {
    let mut n = 0;
    for tgid in proc::leaders_in_pgrp(pgid) {
        if send_group(tgid, sig, info).is_ok() {
            n += 1;
        }
    }
    n
}

/// 親に子の停止 / 再開を知らせる (SIGCHLD と wait の起床)
fn notify_parent(tgid: u32, code: i32, sig: i32) {
    let Some(child) = proc::find_leader(tgid) else { return };
    let (ppid, uid) = (child.ppid, child.cred.uid);
    let Some(parent) = proc::find_leader(ppid) else { return };
    let quiet = code == CLD_STOPPED && action(parent, SIGCHLD).flags & SA_NOCLDSTOP != 0;
    proc::wakeup(parent as *mut Proc as usize);
    if !quiet {
        let _ = send_group(ppid, SIGCHLD, SigInfo { code, pid: tgid, uid, status: sig, ..SigInfo::ZERO });
    }
}

/// スレッドグループを止める (既定の動作が Stop のシグナルを受けたとき)
fn stop_group(tgid: u32, sig: i32) {
    let Some(l) = proc::find_leader(tgid) else { return };
    if l.stopped {
        return;
    }
    proc::set_stopped(l, true);
    l.stop_report = sig;
    l.cont_report = false;
    // 他のスレッドも、ユーザーに戻る前に止まるよう起こす
    let me = proc::current().pid;
    for th in proc::threads_of(tgid) {
        if th.pid != me {
            proc::interrupt(th);
        }
    }
    notify_parent(tgid, CLD_STOPPED, sig);
}

/// 止まっているスレッドグループを動かす (SIGCONT)
fn continue_group(tgid: u32) {
    for th in proc::threads_of(tgid) {
        discard(th, STOP_MASK);
    }
    // PTRACE_LISTEN で待っているものは、もう一度知らせる (Linux の ptrace_trap_notify)
    for th in proc::threads_of(tgid) {
        if core::mem::take(&mut th.pt_listen) {
            th.pt_retrap = true;
            proc::wakeup(proc::pt_chan(th));
        }
    }
    let Some(l) = proc::find_leader(tgid) else { return };
    if !l.stopped {
        return;
    }
    proc::set_stopped(l, false);
    l.stop_report = 0;
    l.cont_report = true;
    proc::wakeup(proc::stop_chan(l));
    notify_parent(tgid, CLD_CONTINUED, SIGCONT);
}

/// SIGCHLD を無視することに (PID の namespace の 1 番が終わるところ: 中のものがひとりでに片づくように)
pub fn ignore_chld(p: &Proc) {
    if let Some(t) = p.sigacts.as_ref() {
        t.get()[SIGCHLD as usize].handler = SIG_IGN;
    }
}

/// SIGCHLD を無視していれば、子はゾンビにならずに消える
pub fn parent_reaps_automatically(parent: &Proc) -> bool {
    let a = action(parent, SIGCHLD);
    a.handler == SIG_IGN || a.flags & SA_NOCLDWAIT != 0
}

// ---- 届ける ----

/// 待ちが割り込まれたシステムコールを、戻る前にやり直させる印。restartable は Linux の ERESTARTSYS (ハンドラが
/// 動くなら SA_RESTART のときだけ)、always は ERESTARTNOINTR (ハンドラが動いてもいつも。futex の LOCK_PI)
pub struct Restart {
    /// ハンドラを呼ばなければ、やりなおす (止めて SIGCONT でつづけたとき、無視するシグナルで起こされたとき)
    pub restartable: bool,
    /// SA_RESTART のハンドラのあとも、やりなおす (Linux の ERESTARTSYS)
    pub sa: bool,
    /// いつもやりなおす (Linux の ERESTARTNOINTR)
    pub always: bool,
    /// 待っていた期限 (起動からの ns、0 は無し): ハンドラを呼ばずにやりなおすなら、この期限のまま (proc::timeout_at)
    pub at: u64,
}

/// siginfo_t の大きさ
const FRAME_INFO: usize = 128;

fn put(buf: &mut [u8], off: usize, v: &[u8]) {
    buf[off..off + v.len()].copy_from_slice(v);
}

fn siginfo_bytes(sig: i32, i: &SigInfo) -> [u8; FRAME_INFO] {
    let mut b = [0u8; FRAME_INFO];
    put(&mut b, 0, &sig.to_le_bytes());
    put(&mut b, 8, &i.code.to_le_bytes());
    // 形は si_code で (Linux の siginfo_layout): カーネルの出すもの (0 < code < SI_KERNEL) はシグナルごと、kill や
    // sigqueue で送られたものは pid と uid (と値)
    let kernel = i.code > SI_USER && i.code < SI_KERNEL;
    match sig {
        // SIGIO の知らせ (fasync.rs の send_sigio。Linux の SIL_POLL): si_band と si_fd
        _ if crate::fasync::poll_layout(sig, i.code) => {
            put(&mut b, 16, &i.addr.to_le_bytes());
            put(&mut b, 24, &i.status.to_le_bytes());
        }
        // フォルトの番地。Linux の siginfo は共用体で、ptrace の知らせ (si_code が SIGTRAP の 5 など) は同じところに
        // si_pid と si_uid を書く: 番地がなくて pid があればそちら
        // perf の sigtrap (TRAP_PERF 6): si_addr、si_perf_data (value)、si_perf_type (status)、si_perf_flags (0)
        SIGTRAP if i.code == TRAP_PERF => {
            put(&mut b, 16, &i.addr.to_le_bytes());
            put(&mut b, 24, &i.value.to_le_bytes());
            put(&mut b, 32, &i.status.to_le_bytes());
        }
        SIGSEGV | SIGBUS | SIGILL | SIGFPE | SIGTRAP if kernel && (i.addr != 0 || i.pid == 0) => put(&mut b, 16, &i.addr.to_le_bytes()),
        SIGSEGV | SIGBUS | SIGILL | SIGFPE | SIGTRAP if kernel => {
            put(&mut b, 16, &crate::ns::local_or_0(i.pid).to_le_bytes());
            put(&mut b, 20, &i.uid.to_le_bytes());
        }
        // seccomp の TRAP: si_errno、si_call_addr、si_syscall、si_arch
        SIGSYS if kernel => {
            put(&mut b, 4, &i.timerid.to_le_bytes());
            put(&mut b, 16, &i.addr.to_le_bytes());
            put(&mut b, 24, &i.status.to_le_bytes());
            put(&mut b, 28, &crate::syscall::AUDIT_ARCH.to_le_bytes());
        }
        SIGCHLD => {
            put(&mut b, 16, &crate::ns::local_or_0(i.pid).to_le_bytes());
            put(&mut b, 20, &i.uid.to_le_bytes());
            put(&mut b, 24, &i.status.to_le_bytes());
        }
        _ if i.code == SI_TIMER => {
            put(&mut b, 16, &i.timerid.to_le_bytes());
            put(&mut b, 20, &i.status.to_le_bytes());
            put(&mut b, 24, &i.value.to_le_bytes());
        }
        _ => {
            put(&mut b, 16, &crate::ns::local_or_0(i.pid).to_le_bytes());
            put(&mut b, 20, &i.uid.to_le_bytes());
            put(&mut b, 24, &i.value.to_le_bytes());
        }
    }
    b
}

/// ハンドラのための rt_sigframe (形は arch の sigframe.rs) をユーザーのスタックに積み、レジスタを向ける
fn setup_frame(p: &mut Proc, tf: &mut TrapFrame, sig: i32, info: &SigInfo, a: &SigAction) -> Result<(), ()> {
    let s = p.altstack;
    let on = s.on(tf.sp());
    let alt = a.flags & SA_ONSTACK != 0 && s.size != 0 && !on;
    let sp = sigframe::place(if alt { s.sp.wrapping_add(s.size) } else { tf.sp() }, alt);
    // 別のスタックからあふれるなら積まない (Linux の x86 の get_sigframe: SIGSEGV)
    if sigframe::CHECK_ALTSTACK && (on || alt) && !s.has(sp) {
        return Err(());
    }
    let uc = sigframe::Uc { stack: (s.sp, s.flags, s.size), mask: p.saved_mask.take().unwrap_or(p.sig_mask), fault: info.addr };
    let restorer = if a.flags & SA_RESTORER != 0 { Some(a.restorer) } else { None };
    let f = sigframe::build(tf, sp, &siginfo_bytes(sig, info), &uc, restorer);
    p.pt().copy_out(sp as usize, &f).ok_or(())?;
    sigframe::enter(tf, sp, sig, a.handler, restorer);
    if s.flags & SS_AUTODISARM != 0 {
        p.altstack = AltStack::NONE;
    }
    let mut m = p.sig_mask | a.mask;
    if a.flags & SA_NODEFER == 0 {
        m |= bit(sig);
    }
    set_mask(p, m & !UNBLOCKABLE);
    if a.flags & SA_RESETHAND != 0 {
        if let Some(t) = p.sigacts.as_ref() {
            t.get()[sig as usize] = SigAction::DFL;
        }
    }
    // getrusage の ru_nsignals: ハンドラに渡したシグナル (BSD の postsig と同じ。Linux は数えない)
    p.nsignals += 1;
    Ok(())
}

/// EL0 へ戻る前に: たまっているシグナルを処理する。
/// interrupted はシステムコールが待ちを割り込まれて EINTR を返したところ
/// ユーザーへ戻るたびに通る。届けるものも、やり直すものも、戻すマスクもなければ (ふだん) 見るだけ
#[inline]
pub fn deliver(tf: &mut TrapFrame, interrupted: Option<Restart>) {
    let p = proc::current();
    if (p.sig_pending | p.sig_shared) & !p.sig_mask == 0 && interrupted.is_none() && !p.no_restart && p.saved_mask.is_none() && !proc::any_stopped() && !p.pt_interrupt && !p.freezing {
        return;
    }
    deliver_now(tf, interrupted);
}

#[cold]
fn deliver_now(tf: &mut TrapFrame, interrupted: Option<Restart>) {
    // 他のスレッドがグループを止めたなら、ここで止まる
    proc::stop_while_stopped();
    // cgroup.freeze で凍らされたなら、とけるまでここで眠る
    proc::freeze_while_frozen();
    let p = proc::current();
    // 他のスレッドの execve を引きついだばかり: 割り込まれたのは前のプログラムのシステムコールなので、やり直さない
    let mut interrupted = if core::mem::take(&mut p.no_restart) { None } else { interrupted };
    // PTRACE_INTERRUPT を受けた: PTRACE_EVENT_STOP で止まる (Linux の do_jobctl_trap)
    if core::mem::take(&mut p.pt_interrupt) && p.ptracer != 0 {
        traced_stop(tf, SIGTRAP);
    }
    let mut handled = false;
    loop {
        // SIGKILL が来ていれば、ほかのシグナルのハンドラは呼ばずに終わる (止まっているあいだに来たものも: Linux の
        // get_signal は SIGNAL_GROUP_EXIT を見て、たまっているものより先に終わる)
        proc::check_killed();
        let Some((sig, info)) = dequeue(p, !p.sig_mask) else { break };
        // ptrace されていれば、受けとる前に止まって tracer に見せる (シグナルの知らせの止まり: Linux の ptrace_signal)。
        // tracer が続けさせたときのシグナルにする (0 なら捨てる、ちがう番号なら tracer が送ったものとして)
        let (sig, info) = if p.ptracer != 0 && sig != SIGKILL {
            let ns = ptrace_stop(tf, sig << 8 | 0x7f, Some((sig, info)), 0, false);
            proc::check_killed();
            if ns == 0 {
                continue;
            }
            // PTRACE_SETSIGINFO で書きかえたかもしれない (番号も)
            let (sig, info) = proc::current().pt_info.unwrap_or((sig, info));
            if ns != sig {
                let info = SigInfo { code: SI_USER, pid: crate::ns::local_or_0(p.ptracer), uid: proc::find_leader(p.ptracer).map_or(0, |t| crate::ns::show_uid(t.cred.uid)), ..SigInfo::ZERO };
                if p.sig_mask & bit(ns) != 0 {
                    send_thread(p, ns, info);
                    continue;
                }
                (ns, info)
            } else {
                (sig, info)
            }
        } else {
            (sig, info)
        };
        let a = action(p, sig);
        match a.handler {
            SIG_IGN => continue,
            // ブロックしているあいだに来たものと、tracer の入れたもの
            SIG_DFL if bit(sig) & UNBLOCKABLE == 0 && crate::ns::unkillable(p) => continue,
            SIG_DFL => match default_action(sig) {
                Default::Ignore => continue,
                Default::Terminate => {
                    // 異常で落ちたもの (Linux が core を吐く種類) は知らせる (調べもの用)。5 秒に 10 こまで
                    if matches!(sig, 4..=8 | 11 | 31) && report_allowed() {
                        // SIGILL 4, SIGTRAP 5, SIGABRT 6, SIGBUS 7, SIGFPE 8, SIGSEGV 11, SIGSYS 31
                        if let Some(f) = ON_FATAL.get() {
                            f(p, tf, sig, &info);
                        }
                        let n = p.comm.iter().position(|&c| c == 0).unwrap_or(16);
                        let (pc, addr, ec) = p.last_fault;
                        // カーネルがフォールトで出したもの (si_code が正: SEGV_MAPERR、BUS_ADRERR、ILL_ILLOPC など) だけ、落ちた
                        // ところをくわしく。プロセスが送ったもの (kill、tkill、abort の raise: 0 以下) には落ちたところがないので、
                        // だれが送ったかと、abort の文 (レジスタの指す文字列) だけ
                        let fault = info.code > 0;
                        if let Some((name, off)) = p.mm.as_ref().filter(|_| fault).and_then(|_| p.mm().pt.name_at(pc as usize)) {
                            println!("pid {}: pc {:#x} is {} + {:#x}", p.pid, pc, crate::home::plain(name.text()), off);
                        }
                        if p.mm.as_ref().is_some() {
                            for (r, v) in crate::trap::NOTE_REGS.iter().zip(p.last_regs) {
                                let mut b = [0u8; 160];
                                if v > 0x1000 && p.mm().pt.copy_in(&mut b, v as usize).is_some() {
                                    let n = b.iter().position(|&c| c == 0).unwrap_or(b.len());
                                    if n >= 4 && b[..n].iter().all(|&c| (0x20..0x7f).contains(&c) || c == b'\n') {
                                        println!("pid {}: {} -> \"{}\"", p.pid, r, core::str::from_utf8(&b[..n]).unwrap_or(""));
                                    }
                                }
                            }
                        }
                        if let Some((name, off)) = p.mm.as_ref().filter(|_| fault).and_then(|_| p.mm().pt.name_at(p.last_lr as usize)) {
                            println!("pid {}: lr {:#x} is {} + {:#x}", p.pid, p.last_lr, crate::home::plain(name.text()), off);
                        }
                        if fault && p.mm.as_ref().is_some() {
                            // 落ちたアドレスとスタックがどこか (スタックのあふれと、外を読んだのを見分ける)
                            let pt = &p.mm().pt;
                            println!("pid {}: addr {:#x} is {}", p.pid, addr, pt.region_text(addr as usize));
                            println!("pid {}: sp {:#x} is {}", p.pid, p.last_sp, pt.region_text(p.last_sp as usize));
                            if let Some(why) = crate::trap::fault_text(p.last_esr) {
                                println!("pid {}: {}", p.pid, why);
                            }
                            // そのページにかかわった最近の mmap / mprotect / munmap (-N は N 回前)
                            for l in pt.hist_text(addr as usize).iter().rev().take(12).rev() {
                                println!("pid {}: addr page: {}", p.pid, l);
                            }
                        }
                        let comm = core::str::from_utf8(&p.comm[..n]).unwrap_or("?");
                        if fault {
                            println!(
                                "pid {} ({}): killed by signal {} (fault: pc {:#x} addr {:#x} ec {:#x}, last syscall {})",
                                p.pid, comm, sig, pc, addr, ec, p.last_sys.0
                            );
                        } else if info.pid == p.tgid {
                            println!("pid {} ({}): killed by signal {} sent by itself (last syscall {})", p.pid, comm, sig, p.last_sys.0);
                        } else {
                            println!("pid {} ({}): killed by signal {} sent by pid {} (last syscall {})", p.pid, comm, sig, info.pid, p.last_sys.0);
                        }
                    }
                    proc::die(sig)
                }
                Default::Stop => {
                    // 孤児のプロセスグループでは、SIGSTOP のほかの止めるシグナルは捨てる (Linux の get_signal)
                    if sig != SIGSTOP && proc::pgrp_orphaned(p.pgid) {
                        continue;
                    }
                    stop_group(p.tgid, sig);
                    if p.ptracer != 0 {
                        traced_stop(tf, sig);
                        continue;
                    }
                    proc::stop_while_stopped();
                    // 止まっているあいだに凍らされていれば、続けさせられてもそのまま凍る (Linux の get_signal の
                    // relock: do_signal_stop から戻ると do_freezer_trap)
                    proc::freeze_while_frozen();
                    continue;
                }
            },
            _ => {
                if let Some(r) = &interrupted {
                    if r.always || (r.sa && a.flags & SA_RESTART != 0) {
                        restart(p, tf);
                    }
                }
                let step = p.pt_step;
                crate::arch::regs::before_handler(p);
                if crate::rseq::signal(p, tf).is_err() || setup_frame(p, tf, sig, &info, &a).is_err() {
                    // ハンドラのわくを置けない (スタックのあふれなど): これも知らせる
                    if report_allowed() {
                        if let Some(f) = ON_FATAL.get() {
                            f(p, tf, SIGSEGV, &info);
                        }
                        println!("pid {} ({}): killed by signal {} (no room on the stack for the handler of signal {}, sp {:#x})", p.pid, p.comm(), SIGSEGV, sig, tf.sp());
                    }
                    proc::die(SIGSEGV);
                }
                handled = true;
                // システムコールのやり直しは 1 つめのハンドラだけ (Linux の do_signal の forget_syscall)
                interrupted = None;
                // 1 命令ずつ進めているなら、ハンドラの 1 命令目で止まる (Linux の signal_setup_done の ptrace_notify(SIGTRAP):
                // si_code は SIGTRAP)
                if step && p.ptracer != 0 {
                    let info = SigInfo { code: SIGTRAP, pid: p.pid, uid: crate::ns::show_uid(p.cred.uid), ..SigInfo::ZERO };
                    ptrace_stop(tf, SIGTRAP << 8 | 0x7f, Some((SIGTRAP, info)), 0, false);
                    proc::check_killed();
                }
                // ユーザーに戻る前に、ハンドラのマスクでまだ受けられるものがあれば続けて受ける (Linux の
                // exit_to_user_mode_loop が TIF_SIGPENDING のあいだ do_signal をくり返す): ハンドラならその上に
                // わくを重ね (あとのものが先に動く)、終わらせるものならハンドラを動かさずに終わる
                continue;
            }
        }
    }
    // ハンドラを呼ばなかったなら、sigsuspend / ppoll などで一時的に変えたマスクを戻す
    if !handled {
        if let Some(m) = p.saved_mask.take() {
            set_mask(p, m);
        }
    }
    // ハンドラが呼ばれずに割り込みが終わったなら、黙ってやり直す (待っていた期限はそのまま: aios がえらんだちがい
    // (stop-eintr))
    if !handled {
        if let Some(r) = interrupted {
            if r.restartable || r.always {
                restart(p, tf);
                p.restart_at = r.at;
                // svc をもう一度: 1 命令ずつなら SPSR.SS を 1 に (Linux の do_signal の user_rewind_single_step)
                crate::hwdebug::rewind(p, tf);
            }
        }
    }
    // もどしたマスクで受けられるようになったもの (ppoll の sigmask で止めているあいだに来たもの) は、いま受ける
    if (p.sig_pending | p.sig_shared) & !p.sig_mask != 0 {
        deliver_now(tf, None);
    }
}

// ---- ptrace の止まり (Linux の kernel/signal.c の ptrace_stop、ptrace_signal、kernel/ptrace.c の ptrace_report_syscall) ----

/// ptrace で止まる: status (wait に知らせるもの)、siginfo (番号と中身)、GETEVENTMSG の値 msg を置き、tracer を起こして SIGCHLD
/// (CLD_TRAPPED。グループの止まり (group) は CLD_STOPPED) を送り、続けさせられるまで眠る (proc::ptrace_sleep)。続けさせたときに
/// 入れるシグナル (0 はなし)。SIGKILL なら 0
fn ptrace_stop(tf: &mut TrapFrame, status: i32, info: Option<(i32, SigInfo)>, msg: u64, group: bool) -> i32 {
    let p = proc::current();
    let tracer = p.ptracer;
    if tracer == 0 || p.killed {
        return 0;
    }
    p.pt_status = status;
    p.pt_reported = false;
    p.pt_info = info;
    p.pt_msg = msg;
    p.pt_resume = None;
    p.pt_tf = tf as *mut TrapFrame;
    // tracer への SIGCHLD (Linux の do_notify_parent_cldstop: 番号はスレッドの。SA_NOCLDSTOP なら送らない)。グループの
    // 止まり (traced_stop) は CLD_STOPPED
    let code = if group { CLD_STOPPED } else { CLD_TRAPPED };
    let info = SigInfo { code, pid: p.pid, uid: crate::ns::show_uid(p.cred.uid), status: status >> 8 & 0x7f, ..SigInfo::ZERO };
    if let Some(t) = proc::find_leader(tracer) {
        proc::wakeup(t as *mut Proc as usize);
        if action(t, SIGCHLD).flags & SA_NOCLDSTOP == 0 {
            let _ = send_group(tracer, SIGCHLD, info);
        }
    }
    proc::ptrace_sleep();
    let p = proc::current();
    p.pt_status = 0;
    p.pt_tf = core::ptr::null_mut();
    if p.killed {
        return 0;
    }
    // tracer が見ないまま (wait せずに) いなくなったら、止まったときのシグナルはそのまま (Linux の ptrace_stop の exit_code: wait が
    // 0 にするまで残る)
    let unseen = if p.ptracer == 0 && !p.pt_reported { status >> 8 & 0xff } else { 0 };
    p.pt_resume.take().unwrap_or(if unseen < NSIG as i32 { unseen } else { 0 })
}

/// ptrace されているもののグループの止まり (Linux の do_signal_stop と do_jobctl_trap): tracer に知らせて、続けさせられる
/// まで止まる。SEIZE したものは PTRACE_EVENT_STOP で (グループが止まっていればそのシグナル、もう動いていれば SIGTRAP)、
/// でなければシグナルの番号で。PTRACE_LISTEN されたら止まったまま SIGCONT を待ち、来たらまた知らせる
fn traced_stop(tf: &mut TrapFrame, sig: i32) {
    loop {
        let p = proc::current();
        if p.ptracer == 0 || p.killed {
            return;
        }
        let stopped = proc::find_leader(p.tgid).is_some_and(|l| l.stopped);
        let s = if p.pt_seized && !stopped { SIGTRAP } else { sig };
        let code = if p.pt_seized { s | PTRACE_EVENT_STOP << 8 } else { s };
        let info = SigInfo { code, pid: p.pid, uid: crate::ns::show_uid(p.cred.uid), ..SigInfo::ZERO };
        p.pt_listen = false;
        // SEIZE していなければ、siginfo はない (GETSIGINFO が EINVAL: tracer はこれでシグナルの止まりと見わける。ptrace(2))
        let info = p.pt_seized.then_some((s, info));
        ptrace_stop(tf, code << 8 | 0x7f, info, 0, true);
        proc::check_killed();
        if !core::mem::take(&mut proc::current().pt_retrap) {
            return;
        }
    }
}

/// tracer が PTRACE_SETSIGINFO で渡した siginfo_t (128 バイト) を、番号と中身に (siginfo_bytes の逆)
pub fn siginfo_from(b: &[u8; 128]) -> (i32, SigInfo) {
    let i32_at = |o: usize| i32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    let u64_at = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
    let sig = i32_at(0);
    let mut i = SigInfo { code: i32_at(8), ..SigInfo::ZERO };
    let kernel = i.code > SI_USER && i.code < SI_KERNEL;
    let pid = |o: usize| crate::ns::to_global(i32_at(o) as u32).unwrap_or(0);
    match sig {
        _ if crate::fasync::poll_layout(sig, i.code) => {
            i.addr = u64_at(16);
            i.status = i32_at(24);
        }
        SIGSEGV | SIGBUS | SIGILL | SIGFPE | SIGTRAP if kernel => i.addr = u64_at(16),
        SIGSYS if kernel => {
            i.timerid = i32_at(4);
            i.addr = u64_at(16);
            i.status = i32_at(24);
        }
        SIGCHLD => {
            i.pid = pid(16);
            i.uid = i32_at(20) as u32;
            i.status = i32_at(24);
        }
        _ if i.code == SI_TIMER => {
            i.timerid = i32_at(16);
            i.status = i32_at(20);
            i.value = u64_at(24);
        }
        _ => {
            i.pid = pid(16);
            i.uid = i32_at(20) as u32;
            i.value = u64_at(24);
        }
    }
    (sig, i)
}

/// システムコールの入口と出口の止まりの GETEVENTMSG の値 (PTRACE_EVENTMSG_SYSCALL_ENTRY、EXIT)
pub const EVENTMSG_ENTRY: u64 = 1;
pub const EVENTMSG_EXIT: u64 = 2;

/// PTRACE_SYSCALL と SYSEMU の止まり (システムコールの入口と出口: entry.rs)。SIGTRAP (TRACESYSGOOD なら | 0x80)。続けさせたときの
/// シグナルは送る (Linux の ptrace_report_syscall)
pub fn ptrace_syscall(tf: &mut TrapFrame, entry: bool) {
    let p = proc::current();
    if p.ptracer == 0 {
        (p.pt_syscall, p.pt_sysemu) = (false, false);
        return;
    }
    let saved = crate::arch::regs::syscall_stop(tf, entry);
    let sig = SIGTRAP | if p.pt_opts & PTRACE_O_TRACESYSGOOD != 0 { 0x80 } else { 0 };
    let info = SigInfo { code: sig, pid: p.pid, uid: crate::ns::show_uid(p.cred.uid), ..SigInfo::ZERO };
    let ns = ptrace_stop(tf, sig << 8 | 0x7f, Some((SIGTRAP, info)), if entry { EVENTMSG_ENTRY } else { EVENTMSG_EXIT }, false);
    crate::arch::regs::syscall_resume(tf, saved);
    proc::check_killed();
    if ns != 0 {
        let p = proc::current();
        let info = SigInfo { code: SI_USER, pid: crate::ns::local_or_0(p.ptracer), ..SigInfo::ZERO };
        send_thread(p, ns, info);
    }
}

/// PTRACE_EVENT_* で止まる (fork、exec、exit: GETEVENTMSG の値 msg)。続けさせたときのシグナルは見ない
pub fn ptrace_event(event: i32, msg: u64) {
    let p = proc::current();
    if p.ptracer == 0 {
        return;
    }
    let code = event << 8 | SIGTRAP;
    let tf = p.tf() as *mut TrapFrame;
    // si_pid と si_uid は止まったスレッドの (Linux の ptrace_do_notify)
    let info = SigInfo { code, pid: p.pid, uid: crate::ns::show_uid(p.cred.uid), ..SigInfo::ZERO };
    ptrace_stop(unsafe { &mut *tf }, code << 8 | 0x7f, Some((SIGTRAP, info)), msg, false);
}

/// siginfo_t (128 バイト) を、ptrace の PTRACE_GETSIGINFO に
pub fn siginfo_of(sig: i32, info: &SigInfo) -> [u8; 128] {
    let b = siginfo_bytes(sig, info);
    let mut out = [0u8; 128];
    out.copy_from_slice(&b[..128]);
    out
}

fn restart(p: &Proc, tf: &mut TrapFrame) {
    tf.restart_syscall(p.orig_x0);
}

// ---- システムコール ----

use crate::proc::put_user as out;

fn read_u64(va: usize) -> Result<u64, i64> {
    let mut b = [0u8; 8];
    proc::current().pt().copy_in(&mut b, va).ok_or(-EFAULT)?;
    Ok(u64::from_le_bytes(b))
}

pub fn rt_sigaction(sig: usize, act: usize, oact: usize) -> R {
    let p = proc::current();
    // struct k_sigaction { handler, flags, restorer, mask }。写すのは表を見る前 (眠ることがある。Linux も番号より先に写す)
    let new = if act != 0 {
        let mut b = [0u8; 32];
        p.pt().copy_in(&mut b, act).ok_or(-EFAULT)?;
        let v = |i: usize| u64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().unwrap());
        Some(SigAction { handler: v(0), flags: v(1), restorer: v(2), mask: v(3) & !UNBLOCKABLE })
    } else {
        None
    };
    if sig == 0 || sig >= NSIG || (new.is_some() && (sig == SIGKILL as usize || sig == SIGSTOP as usize)) {
        return Err(crate::why::inval());
    }
    let table = p.sigacts.as_ref().ok_or_else(|| crate::why::inval())?.get();
    let old = table[sig];
    if let Some(new) = new {
        table[sig] = new;
        // 無視になったものは、たまっていても捨てる (Linux と同じく、スレッドグループのみなの分も)
        if ignored(p, sig as i32) {
            for t in proc::threads_of(p.tgid) {
                discard(t, bit(sig as i32));
            }
        } else if old.handler == SIG_IGN && let Some(f) = ON_HEARD.get() {
            f(p, sig as i32);
        }
    }
    if oact != 0 {
        let mut b = [0u8; 32];
        put(&mut b, 0, &old.handler.to_le_bytes());
        put(&mut b, 8, &old.flags.to_le_bytes());
        put(&mut b, 16, &old.restorer.to_le_bytes());
        put(&mut b, 24, &old.mask.to_le_bytes());
        out(oact, &b)?;
    }
    Ok(0)
}

pub fn rt_sigprocmask(how: u64, set: usize, oset: usize) -> R {
    const SIG_BLOCK: u64 = 0;
    const SIG_UNBLOCK: u64 = 1;
    const SIG_SETMASK: u64 = 2;
    let p = proc::current();
    let old = p.sig_mask;
    if set != 0 {
        let s = read_u64(set)?;
        let new = match how {
            SIG_BLOCK => old | s,
            SIG_UNBLOCK => old & !s,
            SIG_SETMASK => s,
            _ => return Err(crate::why::inval()),
        };
        set_mask(p, new & !UNBLOCKABLE);
    }
    if oset != 0 {
        out(oset, &old.to_le_bytes())?;
    }
    Ok(0)
}

pub fn rt_sigpending(set: usize) -> R {
    let p = proc::current();
    out(set, &((p.sig_pending | shared_set(p)) & p.sig_mask).to_le_bytes())?;
    Ok(0)
}

/// マスクを一時的にかえて、シグナルが来るまで眠る
pub fn rt_sigsuspend(set: usize) -> R {
    let new = read_u64(set)? & !UNBLOCKABLE;
    let p = proc::current();
    p.saved_mask = Some(p.sig_mask);
    set_mask(p, new);
    loop {
        // 殺されるとき (killed: ほかのスレッドの exit_group、PID の namespace の 1 番の終わり) は、シグナルがなくても出る
        if deliverable(proc::current()) || proc::sleep_until(0, 0).is_err() {
            return Err(-EINTR);
        }
    }
}

/// ppoll / pselect6 / epoll_pwait の sigmask: 待つあいだだけマスクを set にする (0 ならそのまま)。
/// 前のマスクは saved_mask にとっておき、システムコールのあとの deliver が戻す
/// (シグナルで起きたなら、ハンドラから戻るとき (sigreturn) に戻る)
pub fn wait_mask(set: usize) -> Result<(), i64> {
    if set == 0 {
        return Ok(());
    }
    let new = read_u64(set)? & !UNBLOCKABLE;
    let p = proc::current();
    p.saved_mask = Some(p.saved_mask.unwrap_or(p.sig_mask));
    set_mask(p, new);
    Ok(())
}

/// pselect6 の 6 番目の引数 ({ sigset_t *ss; size_t len; }) から sigset のアドレスを
pub fn pselect_mask(arg: usize) -> Result<usize, i64> {
    if arg == 0 { Ok(0) } else { read_u64(arg).map(|v| v as usize) }
}

/// set のどれかがたまるまで待って、それを取り出す
pub fn rt_sigtimedwait(set: usize, info: usize, timeout: usize) -> R {
    const EAGAIN_: i64 = EAGAIN;
    let set = read_u64(set)? & !UNBLOCKABLE;
    let deadline = if timeout == 0 {
        0
    } else {
        proc::timeout_at(crate::syscall::read_valid_timespec(timeout)?)
    };
    let done = |p: &mut Proc| {
        // 待つのをやめた: 預かったままのもの (set の 2 つめからも) は、ほかの受けとれるスレッドへ
        p.sigwait = 0;
        if p.sig_shared & set & p.sig_mask != 0 {
            retarget(p, set & p.sig_mask, false);
        }
    };
    claim(proc::current(), set);
    loop {
        let p = proc::current();
        if let Some((sig, si)) = dequeue(p, set) {
            done(p);
            if info != 0 {
                out(info, &siginfo_bytes(sig, &si))?;
            }
            return Ok(sig as i64);
        }
        if timeout != 0 && crate::timer::uptime_ns() >= deadline {
            done(p);
            return Err(-EAGAIN_);
        }
        p.sigwait = set;
        if let Err(e) = proc::sleep_until_ns(0, deadline) {
            // 待っていたものが来て起きた (ブロックしていないものなら、割り込みとして戻る) なら、それを受けとる
            let p = proc::current();
            if (p.sig_pending | p.sig_shared) & set == 0 || p.killed {
                done(p);
                return Err(e);
            }
        }
    }
}

/// ハンドラから戻る: rt_sigframe の ucontext を戻す
pub fn rt_sigreturn(tf: &mut TrapFrame) -> R {
    let p = proc::current();
    let mut f = alloc::vec![0u8; sigframe::READ];
    if p.pt().copy_in(&mut f, sigframe::at(tf)).is_none() {
        // die は戻らないので、先に片づける (残すともれる)
        drop(f);
        proc::die(SIGSEGV);
    }
    let mask = sigframe::restore(tf, &f) & !UNBLOCKABLE;
    // uc_stack も (Linux の restore_altstack: だめでもそのまま)
    let (at, sz, fl) = (sigframe::STACK, sigframe::STACK + 16, sigframe::STACK + 8);
    let u = |o: usize| u64::from_le_bytes(f[o..o + 8].try_into().unwrap());
    let _ = p.altstack.set(AltStack { sp: u(at), size: u(sz), flags: u(fl) as i32 }, tf.sp());
    set_mask(p, mask);
    Ok(tf.ret() as i64)
}

pub fn sigaltstack(ss: usize, old: usize) -> R {
    let p = proc::current();
    let user_sp = p.tf().sp();
    let a = p.altstack;
    // Linux と同じ順: 新しいものを読み (EFAULT)、決めて、もとのものを書く
    if ss != 0 {
        let mut b = [0u8; 24];
        p.pt().copy_in(&mut b, ss).ok_or(-EFAULT)?;
        let u = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
        p.altstack.set(AltStack { sp: u(0), size: u(16), flags: u(8) as i32 }, user_sp)?;
    }
    if old != 0 {
        let mut b = [0u8; 24];
        put(&mut b, 0, &a.sp.to_le_bytes());
        let flags = if a.size == 0 { SS_DISABLE } else if a.on(user_sp) { SS_ONSTACK } else { 0 } | a.flags & SS_AUTODISARM;
        put(&mut b, 8, &flags.to_le_bytes());
        put(&mut b, 16, &a.size.to_le_bytes());
        out(old, &b)?;
    }
    Ok(0)
}

/// kill(pid, sig): pid > 0 はそのプロセス、0 は自分のグループ、-1 は送れる全員、< -1 はグループ -pid。
/// Linux の順: 相手がいなければ ESRCH、いればシグナルの番号 (EINVAL)、それから許可 (EPERM)
pub fn kill(pid: i64, sig: i32) -> R {
    let bad_sig = !(0..NSIG as i32).contains(&sig);
    let info = SigInfo::from(SI_USER);
    // まだ回収されていないもの (ゾンビ) もいる: 送れて (0)、何も起きない (Linux と同じ)
    let targets: Vec<u32> = if pid > 0 {
        vec_of(pid as u32)
    } else if pid == 0 {
        proc::leaders_in_pgrp_any(proc::current().pgid)
    } else if pid == -1 {
        // 自分から見えるもの (PID の namespace の中からは、中のものだけ) のうち、自分と 1 番のほかみな
        let me = proc::current();
        proc::live().filter(|t| t.is_leader() && t.tgid != me.tgid && crate::ns::nr_in(t, &me.pid_ns).is_some_and(|n| n > 1)).map(|t| t.tgid).collect()
    } else {
        proc::leaders_in_pgrp_any((-pid) as u32)
    };
    let mut sent = 0;
    let mut denied = None;
    for tgid in targets {
        let Some(leader) = proc::find_leader_any(tgid) else { continue };
        if bad_sig {
            return Err(crate::why::inval());
        }
        if let Err(e) = can_signal(leader, sig) {
            denied = Some(e);
            continue;
        }
        if sig != 0 && leader.state != proc::State::Zombie {
            send_group(tgid, sig, info)?;
        }
        sent += 1;
    }
    // -1 は、だれかいれば、みな許しがなくても 0 (Linux の kill_something_info)
    if sent > 0 || (pid == -1 && denied.is_some()) {
        Ok(0)
    } else if let Some(e) = denied {
        Err(e)
    } else {
        Err(-ESRCH)
    }
}

fn vec_of(t: u32) -> Vec<u32> {
    let mut v = Vec::new();
    v.push(t);
    v
}

/// tkill / tgkill: スレッドに送る (tgid が 0 なら確かめない)
/// Linux の do_send_specific の順: スレッドがいなければ ESRCH、シグナルの番号 (EINVAL)、許可 (EPERM)。
/// 番号が 0 以下なのは syscall.rs が先に EINVAL にする
pub fn tgkill(tgid: u32, tid: u32, sig: i32) -> R {
    send_specific(tgid, tid, sig, SigInfo::from(SI_TKILL))
}

/// rt_sigqueueinfo (tgid が 0: pid のプロセスへ) と rt_tgsigqueueinfo (tgid の中のスレッド pid へ)。siginfo_t を
/// ユーザーから読む (si_signo は sig にする)。カーネルの印 (si_code が 0 以上と SI_TKILL) を名のれるのは、自分の
/// スレッドへだけ (EPERM。Linux の do_rt_sigqueueinfo)。番号は送るほうの PID の namespace のもの
pub fn rt_sigqueueinfo(tgid: i64, pid: i64, sig: i32, uinfo: usize) -> R {
    let mut b = [0u8; 128];
    proc::current().pt().copy_in(&mut b, uinfo).ok_or(-EFAULT)?;
    if tgid != 0 && (tgid <= 0 || pid <= 0) {
        return Err(crate::why::inval());
    }
    let w = |o: usize| i32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    let code = w(8);
    let me = proc::current().pid;
    let target = if pid > 0 { crate::ns::to_global(pid as u32) } else { None };
    if (code >= 0 || code == SI_TKILL) && target != Some(me) {
        return Err(-EPERM);
    }
    let value = u64::from_le_bytes(b[24..32].try_into().unwrap());
    let info = match code {
        SI_TIMER => SigInfo { code, timerid: w(16), status: w(20), value, ..SigInfo::ZERO },
        c if c > SI_USER && c < SI_KERNEL => match sig {
            SIGCHLD => SigInfo { code, pid: crate::ns::to_global(w(16) as u32).unwrap_or(0), uid: w(20) as u32, status: w(24), ..SigInfo::ZERO },
            SIGSEGV | SIGBUS | SIGILL | SIGFPE | SIGTRAP => SigInfo { code, addr: u64::from_le_bytes(b[16..24].try_into().unwrap()), ..SigInfo::ZERO },
            SIGSYS => SigInfo { code, timerid: w(4), addr: u64::from_le_bytes(b[16..24].try_into().unwrap()), status: w(24), ..SigInfo::ZERO },
            _ => SigInfo { code, pid: crate::ns::to_global(w(16) as u32).unwrap_or(0), uid: w(20) as u32, ..SigInfo::ZERO },
        },
        _ => SigInfo { code, pid: crate::ns::to_global(w(16) as u32).unwrap_or(0), uid: w(20) as u32, value, ..SigInfo::ZERO },
    };
    let target = target.ok_or(-ESRCH)?;
    if tgid != 0 {
        let g = crate::ns::to_global(tgid as u32).ok_or(-ESRCH)?;
        return send_specific(g, target, sig, info);
    }
    send_pid_info(target, false, sig, info)
}

fn send_specific(tgid: u32, tid: u32, sig: i32, info: SigInfo) -> R {
    let t = proc::find_thread(tid).ok_or(-ESRCH)?;
    if tgid != 0 && t.tgid != tgid {
        return Err(-ESRCH);
    }
    if !(0..NSIG as i32).contains(&sig) {
        return Err(crate::why::inval());
    }
    can_signal(t, sig)?;
    if sig != 0 {
        send_thread(t, sig, info);
    }
    Ok(0)
}

/// pidfd_send_signal (Linux の kill_pid_info_type): pid の Proc (回収されるまでのゾンビも) に、thread ならそのスレッド
/// だけ、でなければそのスレッドグループに info で。いなければ ESRCH、番号 (EINVAL)、許可 (EPERM) の順。ゾンビには 0
pub fn send_pid_info(pid: u32, thread: bool, sig: i32, info: SigInfo) -> R {
    let t = proc::find_any(pid).ok_or(-ESRCH)?;
    if !(0..NSIG as i32).contains(&sig) {
        return Err(crate::why::inval());
    }
    can_signal(t, sig)?;
    if sig == 0 || t.state == proc::State::Zombie {
        return Ok(0);
    }
    if thread {
        send_thread(t, sig, info);
        Ok(0)
    } else {
        let tgid = t.tgid;
        send_group(tgid, sig, info).map(|_| 0)
    }
}

/// プロセスグループ pgid のみなに info で (Linux の __kill_pgrp_info: ひとつでも送れれば 0、だれもいなければ ESRCH、
/// みな許されなければ最後のわけ)
pub fn send_pgrp_info(pgid: u32, sig: i32, info: SigInfo) -> R {
    if !(0..NSIG as i32).contains(&sig) {
        return Err(crate::why::inval());
    }
    let mut res = Err(-ESRCH);
    let mut sent = false;
    for tgid in proc::leaders_in_pgrp_any(pgid) {
        let Some(l) = proc::find_leader_any(tgid) else { continue };
        match can_signal(l, sig) {
            Ok(()) => {
                if sig != 0 && l.state != proc::State::Zombie {
                    send_group(tgid, sig, info)?;
                }
                sent = true;
            }
            Err(e) => res = Err(e),
        }
    }
    if sent { Ok(0) } else { res }
}

// ---- プロセスグループとセッション ----

/// setpgid(pid, pgid): Linux の順で (負の pgid は呼ぶ前に EINVAL: syscall.rs)。自分か自分の子 (まだ回収していないものも)
/// でなければ ESRCH、子がちがうセッションなら EPERM、exec したあとの子は EACCES、セッションリーダーは EPERM、
/// pgid が自分の番号でなければ、同じセッションにそのグループがなければ EPERM
pub fn setpgid(pid: u32, pgid: u32) -> R {
    const EACCES: i64 = 13;
    let me = proc::current_leader();
    let (my_tgid, my_sid) = (me.tgid, me.sid);
    let target = if pid == 0 { my_tgid } else { pid };
    let pgid = if pgid == 0 { target } else { pgid };
    let t = proc::find_leader_any(target).ok_or(-ESRCH)?;
    if t.tgid != my_tgid {
        if t.ppid != my_tgid {
            return Err(-ESRCH);
        }
        if t.sid != my_sid {
            return Err(-EPERM);
        }
        if t.execed {
            return Err(-EACCES);
        }
    }
    if t.sid == t.tgid {
        return Err(-EPERM); // セッションリーダーは動かせない
    }
    if pgid != target && !proc::leaders_in_pgrp_any(pgid).into_iter().any(|g| proc::find_leader_any(g).is_some_and(|l| l.sid == my_sid)) {
        return Err(-EPERM);
    }
    for th in proc::threads_of(target) {
        th.join_pgrp(pgid);
    }
    if let Some(l) = proc::find_leader_any(target) {
        l.join_pgrp(pgid);
    }
    Ok(0)
}

/// getpgid / getsid: まだ回収されていないもの (ゾンビ) も答える
pub fn getpgid(pid: u32) -> R {
    let t = if pid == 0 { proc::current_leader() } else { proc::find_leader_any(pid).ok_or(-ESRCH)? };
    Ok(t.pgid as i64)
}

pub fn getsid(pid: u32) -> R {
    let t = if pid == 0 { proc::current_leader() } else { proc::find_leader_any(pid).ok_or(-ESRCH)? };
    Ok(t.sid as i64)
}

pub fn setsid() -> R {
    let me = proc::current();
    let tgid = me.tgid;
    if proc::leaders_in_pgrp(tgid).iter().any(|&t| t != tgid) || me.pgid == tgid {
        return Err(-EPERM);
    }
    // 走る順番の組も新しく (Linux の sched_autogroup_create_attach)
    let auto = crate::sched::Auto::new(me.slot(), crate::ns::payer(&me.cred));
    for th in proc::threads_of(tgid) {
        th.join_pgrp(tgid);
        th.sid = tgid;
        let old = th.auto.replace(auto.clone());
        proc::regroup(th);
        drop(old);
    }
    Ok(tgid as i64)
}
