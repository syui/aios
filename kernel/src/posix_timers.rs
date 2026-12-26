// setitimer・getitimer と POSIX タイマー (timer_create など) (Linux の CONFIG_POSIX_TIMERS: kernel/time/itimer.c、
// posix-timers.c、posix-cpu-timers.c)。タイマーそのもの (signal::PosixTimer) はプロセスの代表スレッドが持つ (Linux の
// signal_struct の posix_timers)。期限はその時計の ns で、壁と起動からの時計なら、その時刻に鳴らす (timer::Hr。Linux の
// hrtimer)。CPU の時計のものは tick の細かさで。main.rs が syscall::register と timer::every、timer::on_set などでつなぐ
use crate::proc;
use crate::signal::{send_group, send_thread, PosixTimer, SigInfo, NSIG, SIGALRM, SI_KERNEL, SI_TIMER};
use crate::timer::Clock;

type R = Result<i64, i64>;
const EAGAIN: i64 = 11;
const EFAULT: i64 = 14;
const EPERM: i64 = 1;

use crate::proc::put_user as out;

pub const SYSCALLS: &[u64] = {
    use crate::syscall::nr::*;
    &[SETITIMER, GETITIMER, TIMER_CREATE, TIMER_SETTIME, TIMER_GETTIME, TIMER_GETOVERRUN, TIMER_DELETE]
};

pub fn sys(n: u64, a: &[u64; 6]) -> R {
    use crate::syscall::nr::*;
    match n {
        SETITIMER => setitimer(a[0], a[1] as usize, a[2] as usize),
        GETITIMER => getitimer(a[0], a[1] as usize),
        TIMER_CREATE => timer_create(a[0], a[1] as usize, a[2] as usize),
        TIMER_SETTIME => timer_settime(a[0] as i32, a[1], a[2] as usize, a[3] as usize),
        TIMER_GETTIME => timer_gettime(a[0] as i32, a[1] as usize),
        TIMER_GETOVERRUN => timer_getoverrun(a[0] as i32),
        TIMER_DELETE => timer_delete(a[0] as i32),
        _ => Err(-38),
    }
}

fn timespec(ns: u64) -> [u8; 16] {
    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&(ns / 1_000_000_000).to_le_bytes());
    b[8..].copy_from_slice(&(ns % 1_000_000_000).to_le_bytes());
    b
}

const ITIMER_REAL: u64 = 0;
const ITIMER_PROF: u64 = 2;

/// setitimer: ITIMER_REAL は期限が来たら SIGALRM、ITIMER_VIRTUAL はプロセスのユーザーの時間で SIGVTALRM、ITIMER_PROF は
/// ユーザーとシステムの時間で SIGPROF
fn setitimer(which: u64, new: usize, old: usize) -> R {
    // struct itimerval { timeval interval; timeval value; } (usec)。先に新しい値を (Linux の get_itimerval: 秒が負か、usec が
    // 0〜999999 でなければ EINVAL)
    let set = if new != 0 {
        let mut b = [0u8; 32];
        proc::current().pt().copy_in(&mut b, new).ok_or(-EFAULT)?;
        let tv = |o: usize| {
            let (s, us) = (i64::from_le_bytes(b[o..o + 8].try_into().unwrap()), i64::from_le_bytes(b[o + 8..o + 16].try_into().unwrap()));
            if s < 0 || !(0..1_000_000).contains(&us) {
                return Err(crate::why::inval());
            }
            Ok((s as u64).saturating_mul(1_000_000_000).saturating_add(us as u64 * 1000))
        };
        Some((tv(0)?, tv(16)?))
    } else {
        None
    };
    if which > ITIMER_PROF {
        return Err(crate::why::inval());
    }
    if old != 0 {
        getitimer(which, old)?;
    }
    match set {
        Some((interval, value)) if which == ITIMER_REAL => set_real(value, interval),
        Some((interval, value)) => {
            // 時計は tick ごとに見るので、1 tick 足す (早く鳴らさない。Linux の set_cpu_itimer と同じ)
            let l = proc::current_leader();
            let i = which as usize - 1;
            let at = if value == 0 { 0 } else { cpu_times(l)[i].saturating_add(value).saturating_add(crate::timer::TICK_NS) };
            l.cpu_itimers[i] = (at, interval);
        }
        None => {}
    }
    Ok(0)
}

/// ITIMER_VIRTUAL と ITIMER_PROF の時計 (ns): プロセスのユーザーの時間と、システムの時間も足したもの
fn cpu_times(l: &proc::Proc) -> [u64; 2] {
    let (u, s) = proc::user_sys_ns(l, false);
    [u, u + s]
}

/// tick ごと: ITIMER_VIRTUAL と ITIMER_PROF が来ていれば SIGVTALRM と SIGPROF (Linux の check_cpu_itimer)
fn cpu_itimers(l: &mut proc::Proc) {
    if l.cpu_itimers.iter().all(|t| t.0 == 0) {
        return;
    }
    let now = cpu_times(l);
    for (i, sig) in [crate::signal::SIGVTALRM, crate::signal::SIGPROF].into_iter().enumerate() {
        let (at, interval) = l.cpu_itimers[i];
        if at != 0 && now[i] >= at {
            l.cpu_itimers[i].0 = if interval == 0 { 0 } else { at.saturating_add(interval) };
            let _ = send_group(l.tgid, sig, SigInfo { code: SI_KERNEL, ..SigInfo::ZERO });
        }
    }
}

/// ITIMER_REAL を value ns さきに (0 は止める)、それから interval ごとに
pub fn set_real(value: u64, interval: u64) {
    let leader = proc::current_leader();
    real_at(leader, if value == 0 { (0, 0, 0) } else { (crate::timer::uptime_ns().saturating_add(value).max(1), interval, 0) });
}

/// ITIMER_REAL を (期限、間隔、鳴った時刻) に
fn real_at(l: &mut proc::Proc, it: (u64, u64, u64)) {
    l.itimer = it;
    if it.0 == 0 {
        l.itimer_due.cancel();
    } else {
        l.itimer_due.set(Clock::Mono, it.0, real_due, l.tgid as usize);
    }
}

/// ITIMER_REAL の期限が来た: SIGALRM。くり返しは、それを受けとったときに (それまで止まる。無視されて捨てられれば止まったまま:
/// Linux と同じ)
fn real_due(tgid: usize) {
    let Some(l) = proc::find_leader(tgid as u32) else { return };
    let (deadline, interval, _) = l.itimer;
    l.itimer = if interval == 0 { (0, 0, 0) } else { (0, interval, deadline) };
    let _ = send_group(l.tgid, SIGALRM, SigInfo { code: SI_KERNEL, ..SigInfo::ZERO });
}

/// ITIMER_REAL の残り (ns)。SIGALRM が来ていて受けとられていないあいだは 0 (止まっている)。動いていれば、過ぎていても
/// 1 us (Linux の itimer_get_remtime)
pub fn real_left() -> u64 {
    let deadline = proc::current_leader().itimer.0;
    if deadline == 0 { 0 } else { deadline.saturating_sub(crate::timer::uptime_ns()).max(1000) }
}

fn getitimer(which: u64, cur: usize) -> R {
    let l = proc::current_leader();
    let (left, interval) = match which {
        ITIMER_REAL => (real_left(), l.itimer.1),
        1..=ITIMER_PROF => {
            let (at, interval) = l.cpu_itimers[which as usize - 1];
            // もう鳴るはずのものは 1 tick (Linux の get_cpu_itimer)
            let now = cpu_times(l)[which as usize - 1];
            (if at == 0 { 0 } else if at < now { crate::timer::TICK_NS } else { at - now }, interval)
        }
        _ => return Err(crate::why::inval()),
    };
    let tv = |ns: u64| {
        let mut b = [0u8; 16];
        b[..8].copy_from_slice(&(ns / 1_000_000_000).to_le_bytes());
        b[8..].copy_from_slice(&(ns % 1_000_000_000 / 1000).to_le_bytes());
        b
    };
    let mut b = [0u8; 32];
    b[..16].copy_from_slice(&tv(interval));
    b[16..].copy_from_slice(&tv(left));
    out(cur, &b)?;
    Ok(0)
}

fn timer_create(clock: u64, sev: usize, idp: usize) -> R {
    const SIGEV_SIGNAL: i32 = 0;
    const SIGEV_NONE: i32 = 1;
    // カーネルでは SIGEV_SIGNAL と同じ (glibc は SIGEV_THREAD_ID にして自分のスレッドで受ける)
    const SIGEV_THREAD: i32 = 2;
    const SIGEV_THREAD_ID: i32 = 4;
    const EOPNOTSUPP: i64 = 95;
    const CAP_WAKE_ALARM: u32 = 35;
    // 時計 (Linux の clockid_to_kclock): 知らないものは EINVAL、タイマのない時計 (MONOTONIC_RAW、REALTIME_COARSE、
    // MONOTONIC_COARSE、fd の時計) は EOPNOTSUPP。CPU の時計がいないもの、ALARM の時計は CAP_WAKE_ALARM がなければ
    // EPERM は、sigevent を見たあと (Linux の kc->timer_create)
    let clk = clock as i32;
    match clk {
        0..=3 | 7..=9 | 11 => {}
        4..=6 => return Err(-EOPNOTSUPP),
        c if c < 0 && c & 7 == 3 => return Err(-EOPNOTSUPP),
        c if c < 0 => {}
        _ => return Err(crate::why::inval()),
    }
    let (mut signo, mut notify, mut tid) = (SIGALRM, SIGEV_SIGNAL, 0u32);
    let mut value = 0u64;
    if sev != 0 {
        // struct sigevent { sigval value; int signo; int notify; int tid (union) }
        let mut b = [0u8; 20];
        proc::current().pt().copy_in(&mut b, sev).ok_or(-EFAULT)?;
        value = u64::from_le_bytes(b[0..8].try_into().unwrap());
        signo = i32::from_le_bytes(b[8..12].try_into().unwrap());
        notify = i32::from_le_bytes(b[12..16].try_into().unwrap());
        tid = u32::from_le_bytes(b[16..20].try_into().unwrap());
        if !matches!(notify, SIGEV_SIGNAL | SIGEV_NONE | SIGEV_THREAD | SIGEV_THREAD_ID) || (notify != SIGEV_NONE && !(1..NSIG as i32).contains(&signo)) {
            return Err(crate::why::inval());
        }
        // 自分のプロセスのスレッドだけ (Linux の good_sigevent)。番号は自分の PID の namespace のもの
        if notify == SIGEV_THREAD_ID {
            let t = crate::ns::arg_pid(tid as i32 as i64).ok().filter(|&t| t > 0).map(|t| t as u32);
            tid = t.filter(|&t| proc::find_thread(t).is_some_and(|t| t.tgid == proc::current().tgid)).ok_or_else(crate::why::inval)?;
        }
    }
    let c = crate::timer::clock_of(clk, false)?;
    if matches!(clk, 8 | 9) && !crate::cred::current().capable(CAP_WAKE_ALARM) {
        return Err(-EPERM);
    }
    let leader = proc::current_leader();
    // 1 つごとに、期限のシグナルの場所を先に取っておく: シグナルの数の上限まで (Linux の sigqueue_alloc。aios はプロセスごとに見る)
    if leader.timers.len() as u64 >= proc::rlimit(leader, proc::RLIMIT_SIGPENDING)[0] {
        return Err(-EAGAIN);
    }
    // ID は使いまわさずに増やす (Linux の next_posix_timer_id: 使っているものはとばす。INT_MAX のあとは 0 から)。sevp が
    // なければ SIGALRM で、値は 0 (Linux 7.4 と同じ: si_timerid が ID)
    let id = loop {
        let i = leader.timer_next_id;
        leader.timer_next_id = (i + 1) & i32::MAX;
        if !leader.timers.contains_key(&i) {
            break i;
        }
    };
    let timer = PosixTimer {
        id,
        clock: c,
        base: c,
        signo,
        notify,
        tid,
        value,
        clockid: match clk {
            2 => -6,
            3 => -2,
            c => c,
        },
        deadline: 0,
        interval: 0,
        overrun: 0,
        queued: false,
        sig_seq: 0,
        due: crate::timer::Hr::new(),
    };
    leader.timers.insert(id, timer);
    // 番号を書けなければ作らない
    out(idp, &id.to_le_bytes()).inspect_err(|_| drop(leader.timers.remove(&id)))?;
    Ok(0)
}

fn timer_of(id: i32) -> Result<&'static mut PosixTimer, i64> {
    proc::current_leader().timers.get_mut(&id).ok_or_else(crate::why::inval)
}

fn timer_settime(id: i32, flags: u64, new: usize, old: usize) -> R {
    const TIMER_ABSTIME: u64 = 1;
    // 新しい値を先に (Linux の get_itimerspec64 と itimerspec64_valid: おかしければ EINVAL)
    let interval = crate::syscall::read_valid_timespec(new)?;
    let value = crate::syscall::read_valid_timespec(new + 16)?;
    if old != 0 {
        timer_gettime(id, old)?;
    }
    let tgid = proc::current().tgid;
    let t = timer_of(id)?;
    unqueue(tgid, t);
    // 期限は、その時計の ns で覚える (CPU の時計の相手がもういなければ 0 から)。壁の時計の長さは、時計を合わせても変わらない
    // ように起動からの時計で (Linux の common_hrtimer_arm)。壁の時計の時刻は、合わせた時計で鳴る
    let abs = flags & TIMER_ABSTIME != 0;
    t.base = if !abs && t.clockid == 0 { Clock::Mono } else { t.clock };
    t.interval = interval;
    t.deadline = match value {
        0 => 0,
        v if abs => v,
        v => crate::timer::clock_ns(t.base).unwrap_or(0).saturating_add(v),
    };
    t.overrun = 0;
    // もう過ぎていれば、すぐ
    ring(tgid, t);
    Ok(0)
}

/// 来ていてまだ受けとられていないシグナルを捨てる (Linux は受けとるときに捨てる: it_signal_seq)
fn unqueue(tgid: u32, t: &mut PosixTimer) {
    if core::mem::take(&mut t.queued) {
        crate::signal::unqueue(if t.notify == 4 { Err(t.tid) } else { Ok(tgid) }, t.signo, t.sig_seq);
    }
}

/// 期限を待つ (か、待つのをやめる)。知らせないもの (SIGEV_NONE) は、鳴らすことがない (gettime が、いまの目盛りを数える:
/// Linux の common_timer_set)
fn arm(tgid: u32, t: &mut PosixTimer) {
    t.due.cancel();
    if t.deadline == 0 || t.queued || t.notify == NONE {
        return;
    }
    t.due.set(t.base, t.deadline, due, (tgid as usize) << 32 | t.id as usize);
}

/// SIGEV_NONE
const NONE: i32 = 1;

/// 期限が来た (timer::Hr から)
fn due(arg: usize) {
    let (tgid, id) = ((arg >> 32) as u32, arg as u32 as i32);
    if let Some(t) = proc::find_leader(tgid).and_then(|l| l.timers.get_mut(&id)) {
        ring(tgid, t);
    }
}

/// 期限が来ていれば、シグナルを送る。シグナルはタイマーごとに 1 つ: 送ったら受けとられるまで止め (queued)、くり返しは
/// 受けとったときに鳴らしなおす (dequeued)
fn ring(tgid: u32, t: &mut PosixTimer) {
    // (CPU の時計の、もういない相手のものは鳴らない)
    let Ok(now) = crate::timer::clock_ns(t.base) else { return };
    if t.queued || t.deadline == 0 || t.notify == NONE || now < t.deadline {
        return arm(tgid, t);
    }
    // 1 回きりのものは止め、くり返しは鳴った時刻のまま受けとられるのを待つ
    if t.interval == 0 {
        t.deadline = 0;
    }
    t.queued = true;
    t.sig_seq = SIG_SEQ.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    let (notify, tid, signo) = (t.notify, t.tid, t.signo);
    let info = SigInfo { code: SI_TIMER, timerid: t.id, value: t.value, addr: t.sig_seq, ..SigInfo::ZERO };
    if notify != 4 {
        let _ = send_group(tgid, signo, info);
    } else if let Some(th) = proc::find_thread(tid) {
        send_thread(th, signo, info);
    }
}

/// sig を無視するのをやめた (signal::on_heard で置く): 無視されて捨てられたタイマーのくり返しを、いま鳴らす (Linux の
/// posixtimer_sig_unignore)
pub fn heard(p: &mut proc::Proc, sig: i32) {
    let tgid = p.tgid;
    let Some(l) = proc::find_leader(tgid) else { return };
    let lost = |t: &PosixTimer| t.queued && t.signo == sig && t.interval != 0;
    let ids: alloc::vec::Vec<i32> = l.timers.values().filter(|t| lost(t)).map(|t| t.id).collect();
    if ids.is_empty() {
        return;
    }
    // (ブロックしていたものは、無視していても捨てられずに、まだ来ている)
    let mut here: alloc::collections::BTreeSet<u64> = Default::default();
    for t in proc::threads_of(tgid) {
        for shared in [false, true] {
            here.extend(crate::signal::queued(t, shared, sig).map(|i| i.addr));
        }
    }
    for id in ids {
        proc::give_way();
        let Some(t) = l.timers.get_mut(&id) else { continue };
        if lost(t) && !here.contains(&t.sig_seq) {
            t.queued = false;
            ring(tgid, t);
        }
    }
}

fn timer_gettime(id: i32, cur: usize) -> R {
    let t = timer_of(id)?;
    let now = crate::timer::clock_ns(t.base).unwrap_or(0);
    // シグナルが来ているあいだのくり返しと、知らせないもの (SIGEV_NONE) は、間の目盛りで先へ送って見せる (Linux の
    // common_timer_get)
    let past = t.deadline != 0 && t.deadline <= now;
    let next = match t.interval {
        0 if past && t.notify == NONE => 0,
        iv if past && iv != 0 && (t.queued || t.notify == NONE) => forward(t.deadline, iv, now).0,
        _ => t.deadline,
    };
    let left = if next == 0 { 0 } else { next.saturating_sub(now).max(1) };
    let mut b = [0u8; 32];
    b[..16].copy_from_slice(&timespec(t.interval));
    b[16..].copy_from_slice(&timespec(left));
    out(cur, &b)?;
    Ok(0)
}

fn timer_getoverrun(id: i32) -> R {
    Ok(timer_of(id)?.overrun as i64)
}

fn timer_delete(id: i32) -> R {
    unqueue(proc::current().tgid, timer_of(id)?);
    proc::current_leader().timers.remove(&id);
    Ok(0)
}

/// タイマーのシグナルの印 (SigInfo の addr: 0 でない。settime の前に来ていたものと見分ける)
static SIG_SEQ: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);

/// シグナルが受けとられたタイマーのくり返しを鳴らしなおす (Linux の common_hrtimer_rearm と
/// posix_cpu_timer_rearm)。とばした数を返す
fn rearm(tgid: u32, t: &mut PosixTimer) -> u64 {
    t.queued = false;
    let Ok(now) = crate::timer::clock_ns(t.base) else { return 0 };
    if t.interval == 0 || t.deadline == 0 || t.deadline > now {
        return 0;
    }
    let (n, missed) = forward(t.deadline, t.interval, now);
    t.deadline = n;
    arm(tgid, t);
    missed
}

/// シグナルを受けとるとき (signal::on_dequeue で置く。p は受けとるスレッド): POSIX タイマーのものは、タイマーがもう
/// ないか、来たあとに timer_settime されたものなら捨てる (false)。でなければくり返しを鳴らしなおし、とばした数を
/// si_overrun (status) と timer_getoverrun に (Linux の posixtimer_deliver_signal)。SIGALRM なら、止まっている itimer の
/// くり返しを鳴らしなおす (Linux の dequeue_signal)
pub fn dequeued(p: &mut proc::Proc, sig: i32, info: &mut SigInfo) -> bool {
    let l = if p.is_leader() {
        p
    } else {
        match proc::find_leader(p.tgid) {
            Some(l) => l,
            None => return info.code != SI_TIMER || info.addr == 0,
        }
    };
    let (d, iv, fired) = l.itimer;
    if sig == SIGALRM && d == 0 && iv != 0 && fired != 0 {
        let now = crate::timer::uptime_ns();
        let n = if fired <= now { forward(fired, iv, now).0 } else { fired };
        real_at(l, (n, iv, 0));
    }
    if info.code == SI_TIMER && info.addr != 0 {
        let tgid = l.tgid;
        let Some(t) = l.timers.get_mut(&info.timerid) else { return false };
        if !t.queued || t.sig_seq != info.addr {
            return false;
        }
        t.overrun = rearm(tgid, t).min(i32::MAX as u64) as i32;
        info.status = t.overrun;
        info.addr = 0;
    }
    true
}

/// くり返しのタイマの次の期限: deadline からの間隔の目盛りで、now より後のもの (Linux の hrtimer_forward)。とばした数も
fn forward(deadline: u64, interval: u64, now: u64) -> (u64, u64) {
    let missed = (now - deadline) / interval;
    (deadline.saturating_add((missed + 1).saturating_mul(interval)), missed)
}

/// RLIMIT_CPU (Linux の check_process_timers): プロセスの CPU 時間がハードの上限で SIGKILL、ソフトの上限から 1 秒ごとに
/// SIGXCPU (SI_KERNEL)。aios がえらんだちがい (rlimit-cpu-raise): Linux は SIGXCPU を送るたびにソフトの上限を 1 秒上げる
/// (getrlimit で見える。getrlimit(2) の BUGS) が、aios は上限を変えずに、次に送る CPU 時間 (xcpu_at) を覚える
fn rlimit_cpu(p: &mut proc::Proc) {
    let [soft, hard] = proc::rlimit(p, proc::RLIMIT_CPU);
    if soft == proc::RLIM_INFINITY {
        return;
    }
    const S: u64 = 1_000_000_000;
    let cpu = proc::group_cpu_ns(p.tgid);
    let info = SigInfo { code: crate::signal::SI_KERNEL, ..SigInfo::ZERO };
    if hard != proc::RLIM_INFINITY && cpu >= hard.saturating_mul(S) {
        let _ = send_group(p.tgid, crate::signal::SIGKILL, info);
        return;
    }
    let at = if p.xcpu_at == 0 { soft.saturating_mul(S) } else { p.xcpu_at };
    if cpu >= at {
        p.xcpu_at = at.saturating_add(S);
        let _ = send_group(p.tgid, crate::signal::SIGXCPU, info);
    }
}

/// RLIMIT_RTTIME (Linux の task_tick_rt の watchdog と check_thread_timers): FIFO / RR のスレッドが眠らずに走りつづけた時間が
/// ハードの上限で SIGKILL、ソフトの上限から 1 秒ごとに SIGXCPU。rtkit は、これを決めたものにだけ実時間を許す。ソフトの上限を
/// 上げないのは RLIMIT_CPU と同じ (rlimit-cpu-raise)
fn rlimit_rttime(p: &mut proc::Proc) {
    let us = crate::rt::time_us(p);
    if us == 0 {
        return;
    }
    let [soft, hard] = proc::rlimit(p, proc::RLIMIT_RTTIME);
    if soft == proc::RLIM_INFINITY {
        return;
    }
    let info = SigInfo { code: crate::signal::SI_KERNEL, ..SigInfo::ZERO };
    if hard != proc::RLIM_INFINITY && us >= hard {
        let _ = send_group(p.tgid, crate::signal::SIGKILL, info);
        return;
    }
    let at = if p.rt.xcpu == 0 { soft } else { p.rt.xcpu };
    if us >= at {
        p.rt.xcpu = at.saturating_add(1_000_000);
        let _ = send_group(p.tgid, crate::signal::SIGXCPU, info);
    }
}

/// tick ごと (timer::every、cpu0): いま走っているプロセスの RLIMIT_CPU とスレッドの RLIMIT_RTTIME と、CPU の時計の itimer (Linux の run_posix_cpu_timers も、
/// tick のときに走っているものだけ)
pub fn tick() {
    proc::running().for_each(rlimit_rttime);
    for l in proc::running().filter_map(|p| proc::find_leader(p.tgid)) {
        rlimit_cpu(l);
        cpu_itimers(l);
    }
}

/// 壁の時計か TAI が合わせられた: その時計の時刻を待つものの期限を決めなおす
pub fn clock_was_set() {
    for l in proc::all_leader_procs() {
        let tgid = l.tgid;
        for t in l.timers.values_mut().filter(|t| matches!(t.base, Clock::Real | Clock::Tai)) {
            arm(tgid, t);
        }
    }
}
