// timerfd (timerfd_create / timerfd_settime / timerfd_gettime)。決めた時刻に読めるようになる fd。
// read で、前に読んでから何回期限が来たか (u64) が返る。interval があればくりかえす: Linux と同じく、期限が来たら、読まれるまで
// 次を鳴らさず (expired)、読むときに、そのあいだに何回来たかを数える。くりかえしの短いタイマを何万も動かしておいて、機械を
// 割り込みで埋めることはできない。
// 期限が来たかは、読むとき・poll のとき・その期限 (timer::Hr。Linux の hrtimer) に見る。
// 期限は、その時計の ns で覚える (Linux の hrtimer の base): 壁の時計 (と TAI) の時刻 (TFD_TIMER_ABSTIME) は、時計を合わせたら
// 合わせた時計で来る。TFD_TIMER_CANCEL_ON_SET もあれば、合わせられたことを read の ECANCELED で知らせる (systemd や cron)。
// CPU の時計 (CLOCK_PROCESS_CPUTIME_ID と CLOCK_THREAD_CPUTIME_ID: 作ったプロセスかスレッドのもの) も使える (tick の
// 細かさで): aios がえらんだちがい (timerfd-cputime)。Linux は EINVAL (timerfd_create(2) の BUGS:
// timer_create はできるのに)。シグナルなしで、epoll などで CPU を使いすぎたことを待てる
use crate::cell::{Bkl, RefCell};
use crate::file::{self, Kind};
use crate::proc;
use crate::timer::{Clock, Hr, clock_ns};
use alloc::collections::BTreeMap;
use alloc::rc::{Rc, Weak};
use alloc::vec::Vec;

const EAGAIN: i64 = 11;
const EFAULT: i64 = 14;
const ECANCELED: i64 = 125;

const CLOCK_REALTIME: u64 = 0;
const CLOCK_MONOTONIC: u64 = 1;
const CLOCK_BOOTTIME: u64 = 7;
const CLOCK_REALTIME_ALARM: u64 = 8;
const CLOCK_BOOTTIME_ALARM: u64 = 9;
const CLOCK_TAI: u64 = 11;
const TFD_TIMER_ABSTIME: u64 = 1;
const TFD_TIMER_CANCEL_ON_SET: u64 = 2;
const TFD_CLOEXEC: u64 = 0o2000000;
const TFD_NONBLOCK: u64 = 0o4000;

pub struct TimerFd {
    /// 作ったときの時計と、いまの期限 (next) の時計: 壁の時計の長さ (時刻でない) は、時計を合わせても変わらないように
    /// 起動からの時計 (Linux の hrtimer_setup)
    clock: Clock,
    base: Clock,
    /// 時計の番号と、さいごの settime の印 (TFD_TIMER_ABSTIME と TFD_TIMER_CANCEL_ON_SET。/proc/PID/fdinfo)
    clockid: u8,
    settime_flags: u8,
    /// 時計を合わせられたら知らせる (Linux の might_cancel)。さいごに見た、合わせた数 (timer::sets) と、合わせられたことを
    /// まだ知らせていないか (Linux の moffs と、それが KTIME_MAX)
    cancel: bool,
    seen: u64,
    canceled: bool,
    /// 自分 (chan) と、期限 (timer::Hr。落とすと、やめる)
    me: usize,
    due: Hr,
    /// 次の期限 (base の時計の ns。0 なら止まっている)。expired なら、もう来た期限
    next: u64,
    /// 期限が来て、まだ読まれていない (Linux の timerfd_ctx::expired): 次の期限は、読むときに (forward)
    expired: bool,
    interval: u64,
    /// まだ読まれていない期限の数
    ticks: u64,
    generation: u64,
}

pub type TimerRef = Rc<RefCell<TimerFd>>;

type Weakly = Weak<RefCell<TimerFd>>;

/// 時計を合わせたら見なおすもの: 壁の時計と TAI の時刻を待つもの
static WALL: Bkl<BTreeMap<usize, Weakly>> = Bkl::new(BTreeMap::new());

impl Drop for TimerFd {
    fn drop(&mut self) {
        WALL.get().remove(&self.me);
    }
}

/// 期限を待つ (か、待つのをやめる) ように、のせなおす
fn arm(t: &TimerRef) {
    let mut tm = t.borrow_mut();
    tm.due.cancel();
    tm.me = chan(t);
    let live = tm.next != 0 && !tm.expired;
    if tm.cancel || live && matches!(tm.base, Clock::Real | Clock::Tai) {
        WALL.get().insert(tm.me, Rc::downgrade(t));
    } else {
        WALL.get().remove(&tm.me);
    }
    if live {
        let (c, at, me) = (tm.base, tm.next, tm.me);
        tm.due.set(c, at, due, me);
    }
}

pub fn chan(t: &TimerRef) -> usize {
    Rc::as_ptr(t) as usize
}

/// 期限が来ていたら ticks を増やす。増えたら true。時計を合わせられたのも、ここで気づく (Linux の
/// timerfd_clock_was_set: 起こすために ticks を増やす)
fn update(t: &mut TimerFd) -> bool {
    let set = t.cancel && !t.canceled && t.seen != crate::timer::sets(t.clock);
    if set {
        t.canceled = true;
        t.ticks += 1;
        t.generation += 1;
    }
    // (CPU の時計の相手がもういなければ、もう鳴らない)
    if t.next == 0 || t.expired || !clock_ns(t.base).is_ok_and(|n| n >= t.next) {
        return set;
    }
    t.ticks += 1;
    t.expired = true;
    t.generation += 1;
    true
}

/// 来た期限の次へ (Linux の hrtimer_forward_now): くりかえすなら、いままでに来たほかの期限も数えて、次を待つ。なければ止まる
fn forward(t: &mut TimerFd) {
    if !core::mem::take(&mut t.expired) {
        return;
    }
    if t.interval == 0 {
        t.next = 0;
        return;
    }
    let more = clock_ns(t.base).map_or(0, |n| n.saturating_sub(t.next) / t.interval);
    t.ticks += more;
    t.next += (more + 1) * t.interval;
}

/// 時計を合わせられたことを、まだ知らせていなければ知らせた (Linux の timerfd_canceled)
fn take_canceled(t: &mut TimerFd) -> bool {
    if !t.cancel || !t.canceled {
        return false;
    }
    (t.canceled, t.seen) = (false, crate::timer::sets(t.clock));
    true
}

fn wake(t: &TimerRef) {
    proc::wakeup(chan(t));
    proc::poll_wake(chan(t));
}

pub fn create(clock: u64, flags: u64) -> Result<i64, i64> {
    const CLOCK_PROCESS_CPUTIME_ID: u64 = 2;
    const CLOCK_THREAD_CPUTIME_ID: u64 = 3;
    const CAP_WAKE_ALARM: u32 = 35;
    const EPERM: i64 = 1;
    if !matches!(clock, CLOCK_REALTIME | CLOCK_MONOTONIC | CLOCK_BOOTTIME | CLOCK_REALTIME_ALARM | CLOCK_BOOTTIME_ALARM | CLOCK_TAI | CLOCK_PROCESS_CPUTIME_ID | CLOCK_THREAD_CPUTIME_ID)
        || flags & !(TFD_CLOEXEC | TFD_NONBLOCK) != 0
    {
        return Err(crate::why::inval());
    }
    // ALARM の時計は CAP_WAKE_ALARM (Linux と同じ)
    if matches!(clock, CLOCK_REALTIME_ALARM | CLOCK_BOOTTIME_ALARM) && !crate::cred::current().capable(CAP_WAKE_ALARM) {
        return Err(-EPERM);
    }
    // CLOCK_TAI は Linux 7.5 から。aios がえらんだちがい (timerfd-cputime): CPU の時計 (作ったプロセスかスレッドのもの)
    let clock_of = crate::timer::clock_of(clock as i32, false)?;
    let t = Rc::new(RefCell::new(TimerFd {
        clock: clock_of,
        base: clock_of,
        clockid: clock as u8,
        settime_flags: 0,
        cancel: false,
        seen: 0,
        canceled: false,
        me: 0,
        due: Hr::new(),
        next: 0,
        expired: false,
        interval: 0,
        ticks: 0,
        generation: 0,
    }));
    let fl = file::O_RDWR | if flags & TFD_NONBLOCK != 0 { file::O_NONBLOCK } else { 0 };
    let fd = proc::current().files().add(file::new(Kind::Ops(Rc::new(TimerFile(t))), fl), flags & TFD_CLOEXEC != 0, 0)?;
    Ok(fd as i64)
}

fn timer_of(fd: u64) -> Result<TimerRef, i64> {
    let f = file::fget(fd)?;
    let k = f.borrow();
    match k.kind.ops::<TimerFile>() {
        Some(t) => Ok(t.0.clone()),
        _ => Err(crate::why::inval()),
    }
}

/// struct timespec (秒, ns) の ns
fn ts_ns(b: &[u8]) -> Result<u64, i64> {
    let s = i64::from_le_bytes(b[0..8].try_into().unwrap());
    let ns = i64::from_le_bytes(b[8..16].try_into().unwrap());
    if s < 0 || !(0..1_000_000_000).contains(&ns) {
        return Err(crate::why::inval());
    }
    Ok((s as u64).saturating_mul(1_000_000_000).saturating_add(ns as u64))
}

fn put_ts(b: &mut [u8], ns: u64) {
    b[0..8].copy_from_slice(&(ns / 1_000_000_000).to_le_bytes());
    b[8..16].copy_from_slice(&(ns % 1_000_000_000).to_le_bytes());
}

/// struct itimerspec { it_interval, it_value } の今の値
fn current_spec(t: &TimerFd) -> [u8; 32] {
    let mut b = [0u8; 32];
    put_ts(&mut b[0..16], t.interval);
    if t.next != 0 && !t.expired {
        let n = clock_ns(t.base).unwrap_or(0);
        put_ts(&mut b[16..32], t.next.saturating_sub(n).max(1));
    }
    b
}

/// /proc/PID/fdinfo の行 (Linux の timerfd_show): 時計、まだ読まれていない期限の数、settime の印、のこりと間隔
pub fn fdinfo(t: &TimerRef) -> alloc::string::String {
    update(&mut t.borrow_mut());
    let tm = t.borrow();
    let b = current_spec(&tm);
    let w = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
    alloc::format!(
        "clockid: {}\nticks: {}\nsettime flags: 0{:o}\nit_value: ({}, {})\nit_interval: ({}, {})\n",
        tm.clockid,
        tm.ticks,
        tm.settime_flags,
        w(16),
        w(24),
        w(0),
        w(8)
    )
}

/// timerfd_settime: Linux の順 (新しい値を写す (EFAULT)、flags か値がおかしい (EINVAL)、fd (EBADF、timerfd でなければ
/// EINVAL))。前の CANCEL_ON_SET のあいだに時計を合わせられて、まだ知らせていなければ ECANCELED (新しい期限は動いている)
pub fn settime(fd: u64, flags: u64, new: usize, old: usize) -> Result<i64, i64> {
    let pt = proc::current().pt();
    let mut b = [0u8; 32];
    pt.copy_in(&mut b, new).ok_or(-EFAULT)?;
    if flags & !(TFD_TIMER_ABSTIME | TFD_TIMER_CANCEL_ON_SET) != 0 {
        return Err(crate::why::inval());
    }
    let (interval, value) = (ts_ns(&b[0..16])?, ts_ns(&b[16..32])?);
    let t = timer_of(fd)?;
    let abs = flags & TFD_TIMER_ABSTIME != 0;
    let (prev, canceled) = {
        let mut tm = t.borrow_mut();
        update(&mut tm);
        forward(&mut tm);
        let prev = current_spec(&tm);
        // 時計を合わせたら知らせるのは、壁の時計と TAI の時刻だけ
        tm.cancel = abs && flags & TFD_TIMER_CANCEL_ON_SET != 0 && matches!(tm.clock, Clock::Real | Clock::Tai);
        if tm.cancel && !tm.canceled {
            tm.seen = crate::timer::sets(tm.clock);
        }
        (tm.ticks, tm.expired) = (0, false);
        tm.interval = interval;
        tm.base = if !abs && tm.clockid as u64 == CLOCK_REALTIME { Clock::Mono } else { tm.clock };
        tm.next = match value {
            0 => 0,
            v if abs => v,
            v => clock_ns(tm.base).unwrap_or(0).saturating_add(v),
        };
        tm.generation += 1;
        let canceled = value != 0 && take_canceled(&mut tm);
        if !canceled {
            tm.settime_flags = (flags & 3) as u8;
        }
        (prev, canceled)
    };
    // もう過ぎていれば、すぐ知らせる
    let due = update(&mut t.borrow_mut());
    arm(&t);
    if due {
        wake(&t);
    }
    if canceled {
        return Err(-ECANCELED);
    }
    if old != 0 {
        pt.copy_out(old, &prev).ok_or(-EFAULT)?;
    }
    Ok(0)
}

pub fn gettime(fd: u64, cur: usize) -> Result<i64, i64> {
    let t = timer_of(fd)?;
    // (Linux の do_timerfd_gettime も、来た期限の次を待ちはじめる)
    let again = {
        let mut tm = t.borrow_mut();
        update(&mut tm);
        let again = tm.expired;
        forward(&mut tm);
        again
    };
    if again {
        arm(&t);
    }
    let b = current_spec(&t.borrow());
    proc::current().pt().copy_out(cur, &b).ok_or(-EFAULT)?;
    Ok(0)
}

pub fn read(t: &TimerRef, dst: &mut [u8], nonblock: bool) -> Result<usize, i64> {
    if dst.len() < 8 {
        return Err(crate::why::inval());
    }
    loop {
        {
            let mut tm = t.borrow_mut();
            update(&mut tm);
            // 時計を合わせられた: 来た期限の数は捨てる (決めなおすのは呼ぶ人)
            let canceled = take_canceled(&mut tm);
            let again = tm.expired;
            if canceled || tm.ticks > 0 {
                forward(&mut tm);
                let n = core::mem::take(&mut tm.ticks);
                drop(tm);
                if again {
                    arm(t);
                }
                if canceled {
                    return Err(-ECANCELED);
                }
                dst[..8].copy_from_slice(&n.to_le_bytes());
                return Ok(8);
            }
        }
        if nonblock {
            return Err(-EAGAIN);
        }
        // 期限が来るか (hr)、settime まで。来た期限を読むのは 1 人だけなので、待っていたほかの人はまた眠る
        proc::sleep(chan(t))?;
    }
}

pub fn readiness(t: &TimerRef) -> (bool, bool, bool) {
    let mut tm = t.borrow_mut();
    update(&mut tm);
    (tm.ticks > 0, false, false)
}

pub fn generation(t: &TimerRef) -> u64 {
    t.borrow().generation
}

/// 期限が来た (timer::hr_run から。me は、生きているタイマの chan: 落ちるときに Hr がやめる)
fn due(me: usize) {
    // SAFETY: me は arm が Rc::as_ptr で作ったもので、TimerFd が落ちれば Hr も落ちて、ここは呼ばれない
    let t: TimerRef = unsafe {
        let p = me as *const RefCell<TimerFd>;
        Rc::increment_strong_count(p);
        Rc::from_raw(p)
    };
    update(&mut t.borrow_mut());
    wake(&t);
    // (壁の時計が少しおくれて、まだ来ていなかった)
    if !t.borrow().expired {
        arm(&t);
    }
}

/// 期限を待つところを決めなおし、来ていれば起こす
fn look(m: &mut BTreeMap<usize, Weakly>) {
    let all: Vec<TimerRef> = m.values().filter_map(|w| w.upgrade()).collect();
    for t in all {
        let due = update(&mut t.borrow_mut());
        arm(&t);
        if due {
            wake(&t);
        }
    }
}

/// 壁の時計か TAI が合わせられた
pub fn clock_was_set() {
    look(WALL.get());
}

/// システムコール (main.rs が syscall::register で置く。Linux の fs/timerfd.c)
pub const SYSCALLS: &[u64] = {
    use crate::syscall::nr::*;
    &[TIMERFD_CREATE, TIMERFD_SETTIME, TIMERFD_GETTIME]
};

pub fn sys(n: u64, a: &[u64; 6]) -> Result<i64, i64> {
    use crate::syscall::nr::*;
    match n {
        TIMERFD_CREATE => create(a[0], a[1]),
        TIMERFD_SETTIME => settime(a[0], a[1], a[2] as usize, a[3] as usize),
        TIMERFD_GETTIME => gettime(a[0], a[1] as usize),
        _ => Err(-38),
    }
}

/// timerfd の fd の中身 (file::Kind::Ops。Linux の timerfd_fops)
pub struct TimerFile(pub TimerRef);

impl file::FileOps for TimerFile {
    fn describe(&self) -> alloc::string::String {
        "anon_inode:[timerfd]".into()
    }
    fn noop_seek(&self) -> bool {
        true
    }
    fn class(&self) -> usize {
        8
    }
    fn stream(&self) -> bool {
        true
    }
    fn read(&self, dst: &mut [u8], nonblock: bool) -> Result<usize, i64> {
        read(&self.0, dst, nonblock)
    }
    /// 読むのは read_iter だけ (書くのは EINVAL)、RWF_NOWAIT で読める (Linux の timerfd_fops と FMODE_NOWAIT)
    fn can_rw(&self) -> (bool, bool) {
        (true, false)
    }
    fn rw_iter(&self, write: bool) -> Option<bool> {
        (!write).then_some(true)
    }
    fn nowait(&self) -> bool {
        true
    }
    fn fdinfo(&self) -> Result<alloc::string::String, i64> {
        Ok(fdinfo(&self.0))
    }
    fn event_gen(&self) -> u64 {
        generation(&self.0)
    }
    fn readiness(&self) -> (bool, bool, bool) {
        readiness(&self.0)
    }
    fn poll_fixed(&self) -> bool {
        true
    }
    fn poll_keys(&self) -> Option<alloc::vec::Vec<usize>> {
        Some(alloc::vec![chan(&self.0)])
    }
}
