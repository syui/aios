// 時計と tick。カウンタとタイマは arch の cpu.rs: aarch64 は generic timer の EL1 仮想タイマ (PPI 11 = INTID 27) とそのカウンタ
// (CNTVCT。Mac の Hypervisor (HVF) では物理タイマは使えない。EL2 から来たときは CNTVOFF = 0)、x86_64 は TSC と LAPIC のタイマ
use crate::arch::{counter, timer_arm, timer_off};
use core::sync::atomic::{AtomicI64, AtomicU64, Ordering};

pub const IRQ: u32 = crate::irq::TIMER;
pub const HZ: u64 = 100;

/// 前の割り込みのときの tick (cpu0 だけが使う)
static TICKS: AtomicU64 = AtomicU64::new(0);

pub fn freq() -> u64 {
    crate::arch::counter_freq()
}

/// CPU ごとの次の tick (カウンタの値) と、perf の時計のサンプルの期限 (0 はなし)。Linux の perf_swevent_hrtimer の
/// hrtimer のかわり: 期限が次の tick より前なら、そのときにも鳴らす (tick にはしない)
static NEXT_TICK: [AtomicU64; crate::smp::MAXCPU] = [const { AtomicU64::new(0) }; crate::smp::MAXCPU];
static HR: [AtomicU64; crate::smp::MAXCPU] = [const { AtomicU64::new(0) }; crate::smp::MAXCPU];
/// CPU ごとの、走っているものの番の終わり (0 はなし: 待つものがいない) と、タイマに入れてある時刻
static TURN: [AtomicU64; crate::smp::MAXCPU] = [const { AtomicU64::new(0) }; crate::smp::MAXCPU];
static ARMED: [AtomicU64; crate::smp::MAXCPU] = [const { AtomicU64::new(0) }; crate::smp::MAXCPU];

/// 次の tick と、perf の期限と、番の終わりの、いちばん早いものでタイマを鳴らす
fn program(cpu: usize) {
    let at = [&HR[cpu], &TURN[cpu]].iter().map(|t| t.load(Ordering::Relaxed)).filter(|&t| t != 0).fold(NEXT_TICK[cpu].load(Ordering::Relaxed), u64::min);
    ARMED[cpu].store(at, Ordering::Relaxed);
    timer_arm(at);
}

/// この CPU で走っているものの番は、ns ののちに終わる (0 はなし)。タイマがそれより早く鳴ることになっていれば、入れなおすのは鳴って
/// から: 切りかえのたびに書くと、VM の中では高い (Linux の hrtick のかわり)
pub fn turn(ns: u64) {
    let cpu = crate::smp::id();
    if ns == 0 {
        TURN[cpu].store(0, Ordering::Relaxed);
        return;
    }
    let at = counter() + ns / 1000 * freq() / 1_000_000;
    TURN[cpu].store(at, Ordering::Relaxed);
    if at < ARMED[cpu].load(Ordering::Relaxed) {
        program(cpu);
    }
}

/// この CPU で走っているものの番の終わりを、決めてあるか
pub fn has_turn() -> bool {
    TURN[crate::smp::id()].load(Ordering::Relaxed) != 0
}

/// この CPU のタイマの時刻が、もう過ぎているか (割り込みを止めて動くカーネルの中で: 鳴ったのに、まだ受けていない)
pub fn late() -> bool {
    let cpu = crate::smp::id();
    let now = counter();
    [&HR[cpu], &TURN[cpu], &NEXT_TICK[cpu]].iter().any(|t| {
        let t = t.load(Ordering::Relaxed);
        t != 0 && now >= t
    })
}

fn rearm() {
    rearm_from(counter());
}

fn rearm_from(now: u64) {
    let cpu = crate::smp::id();
    NEXT_TICK[cpu].store(now + freq() / HZ, Ordering::Relaxed);
    program(cpu);
}

/// perf: ns ののちに、この CPU のタイマを鳴らす (perf の時計のサンプル。もっと早い期限があればそのまま)。
/// カウンタの目盛りは切り上げる: 切り捨てると、鳴ったときの uptime_ns がまだ期限の数 ns 前で、hr_run が期限の来て
/// いないものとして見すごし、次の tick まで鳴らなかった (100 us の itimer が眠っているあいだに 10 ms あいた)
pub fn hr_arm(ns: u64) {
    let cpu = crate::smp::id();
    let now = counter();
    let at = now + (ns as u128 * freq() as u128).div_ceil(1_000_000_000) as u64;
    // 過ぎていても、まだ割り込みで見ていないもの (割り込みを止めたカーネルの中で過ぎた) は、あとの期限で上書きしない
    // (見たものは tick が 0 にする)。前は上書きしていて、itimer を鳴らしなおしたすぐあとに nanosleep で眠ると、その
    // itimer の期限が消えて cpu0 の次の tick まで鳴らなかった
    let cur = HR[cpu].load(Ordering::Relaxed);
    if cur == 0 || at < cur {
        HR[cpu].store(at.max(1), Ordering::Relaxed);
    }
    program(cpu);
}

/// 壁の時計と起動からの時計の差 (ns: CLOCK_REALTIME = これ + 起動からの時間。Linux の tk の offs_real)。はじめは起動した
/// ときの時刻: RTC (arch の rtc.rs) があればそこから、なければ (ラズパイには RTC がない) カーネルを作った時刻から。
/// settimeofday、clock_settime、adjtimex の ADJ_SETOFFSET で変わる (set_realtime。負にもなりうるので足すのは wrapping)
static REAL_OFF: AtomicU64 = AtomicU64::new(0);

/// 起動の時刻を RTC から読んだか (読めなければカーネルを作った時刻: main.rs が EFI の GetTime で合わせなおす)
static RTC: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

pub fn has_rtc() -> bool {
    RTC.load(Ordering::Relaxed)
}

pub fn init() {
    let rtc = crate::arch::rtc::read();
    RTC.store(rtc.is_some(), Ordering::Relaxed);
    let epoch = rtc.unwrap_or_else(|| env!("AIOS_BUILD_EPOCH").parse().unwrap_or(0));
    REAL_OFF.store((epoch * 1_000_000_000).saturating_sub(uptime_ns()), Ordering::Relaxed);
    COARSE.fetch_max(uptime_ns(), Ordering::Relaxed);
    crate::irq::enable(IRQ);
    crate::vdso::allow_counter();
    rearm();
}

/// 起動してからの時間 (ns)
// [lockless]
pub fn uptime_ns() -> u64 {
    crate::arch::counter_ns(counter())
}

// ---- 粗い時計 (Linux の ktime_get_coarse と current_time) ----
// ファイルの時刻 (ext4 の秒、パイプ) と、ext4 の「そろそろ書き出すか」は、時計 (cntvct) を読まずに、tick (割り込み) の
// ときに覚えた時刻を使う。QEMU の TCG では cntvct を読むたびに QEMU の大きなロック (BQL) を取るので、いくつもの CPU が
// 同時に読むと 1 回が 110 ns から 1.1 µs (4 つ) になり、読むところで 1 つずつになる (ext4 の作る・消すは 1 回に 7 度
// 読んでいた)。本当の機械でも、読むたびに isb と 20〜40 サイクル。Linux もファイルの時刻は tick の時刻 (current_time)。
// 細かい時計でつけた時刻 (utimensat の NOW、tmpfs) は床 (FLOOR) に覚え、粗い時刻はそれより前にならない (Linux の
// multigrain の floor と同じ: ちがうファイル、ちがう道でつけた時刻が逆になってはいけない)

/// いちばん新しい tick か、CPU が眠りから起きた時刻 (起動からの ns。どの CPU のものでも、大きいほうに)
static COARSE: AtomicU64 = AtomicU64::new(0);
/// 細かい時計で inode につけた、いちばん新しい時刻 (UNIX ns)
static FLOOR: AtomicU64 = AtomicU64::new(0);

/// tick の時刻 (起動からの ns)。時計を読まない。tick 1 つ (10 ms) ほど遅れる
// [lockless]
pub fn coarse_uptime_ns() -> u64 {
    COARSE.load(Ordering::Relaxed)
}

/// 粗い時計を進める。ユーザーが vDSO で読むものはあとから: 読んだ時刻のあとにつけるファイルの時刻が、それより前にならないように
fn coarse_at(ns: u64) {
    COARSE.fetch_max(ns, Ordering::SeqCst);
    crate::vdsoelf::tick(ns);
}

/// CLOCK_MONOTONIC_COARSE (ns)。vDSO と同じ語から: COARSE はそれより先に進むので、まぜて読むと戻って見える
// [lockless]
pub fn coarse_mono_ns() -> u64 {
    crate::vdsoelf::ticked().unwrap_or_else(coarse_uptime_ns)
}

/// CLOCK_REALTIME_COARSE と time(2) (UNIX ns)
// [lockless]
pub fn coarse_real_ns() -> u64 {
    REAL_OFF.load(Ordering::Relaxed).wrapping_add(coarse_mono_ns())
}

/// 粗い時計の UNIX ns: ファイルの時刻に (細かい時計でつけたものより前にはならない)
// [lockless]
pub fn coarse_epoch_ns() -> u64 {
    REAL_OFF.load(Ordering::Relaxed).wrapping_add(coarse_uptime_ns()).max(FLOOR.load(Ordering::Relaxed))
}

/// 粗い時計の tick (ticks() と同じ数え方。時計を読まない)
// [lockless]
pub fn coarse_ticks() -> u64 {
    coarse_uptime_ns() / (1_000_000_000 / HZ)
}

/// 細かい時計で inode につける時刻 (UNIX ns): 床に覚えて、あとの粗い時刻がこれより前にならないように
pub fn stamp_ns() -> u64 {
    let t = epoch_ns();
    FLOOR.fetch_max(t, Ordering::Relaxed);
    t
}

/// 壁の時計と起動からの時計の差 (ns。vDSO の vvar に入れる)
pub fn real_off() -> u64 {
    REAL_OFF.load(Ordering::Relaxed)
}

// [lockless]
pub fn epoch_ns() -> u64 {
    REAL_OFF.load(Ordering::Relaxed).wrapping_add(uptime_ns())
}

/// 日時 (UTC) を 1970 からの秒に (日の数は Howard Hinnant の days_from_civil)。範囲の外は None
pub fn epoch_of(y: i64, m: i64, d: i64, hh: u64, mm: u64, ss: u64) -> Option<u64> {
    if !(1970..=9999).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) || hh > 23 || mm > 59 || ss > 59 {
        return None;
    }
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days as u64 * 86_400 + hh * 3600 + mm * 60 + ss)
}

/// 壁の時計を ns (UNIX) に合わせる (Linux の do_settimeofday64)。細かい時計でつけた時刻の床も同じだけ動かす (Linux の
/// multigrain の床は起動からの時計で持つので、壁の時計を戻すといっしょに戻る)。vDSO の vvar にも。壁の時計の時刻で待って
/// いるものは、合わせた時計で待ちなおす (was_set)。adjtime の残りは捨てる
pub fn set_realtime(ns: u64) {
    slew(0);
    let new = ns.wrapping_sub(uptime_ns());
    let old = REAL_OFF.swap(new, Ordering::SeqCst);
    let delta = new.wrapping_sub(old);
    let _ = FLOOR.try_update(Ordering::SeqCst, Ordering::SeqCst, |f| Some(if f == 0 { 0 } else { f.wrapping_add(delta) }));
    crate::vdso::set_real_off(new);
    REAL_SETS.fetch_add(1, Ordering::Relaxed);
    was_set();
}

/// TAI (CLOCK_TAI) と UTC の差 (ns。うるう秒の数: いまは 37 秒)。はじめは 0 で、adjtimex の ADJ_TAI が置く (Linux の
/// tk->tai_offset)
static TAI_OFF: AtomicU64 = AtomicU64::new(0);

pub fn set_tai(sec: u64) {
    if TAI_OFF.swap(sec * 1_000_000_000, Ordering::SeqCst) != sec * 1_000_000_000 {
        TAI_SETS.fetch_add(1, Ordering::Relaxed);
        was_set();
    }
}

// [lockless]
pub fn tai_ns() -> u64 {
    epoch_ns().wrapping_add(TAI_OFF.load(Ordering::Relaxed))
}

/// 壁の時計と、TAI の差を合わせた数 (timerfd の TFD_TIMER_CANCEL_ON_SET が、合わせられたことに気づく)
static REAL_SETS: AtomicU64 = AtomicU64::new(0);
static TAI_SETS: AtomicU64 = AtomicU64::new(0);

pub fn sets(c: Clock) -> u64 {
    match c {
        Clock::Real => REAL_SETS.load(Ordering::Relaxed),
        Clock::Tai => REAL_SETS.load(Ordering::Relaxed) + TAI_SETS.load(Ordering::Relaxed),
        _ => 0,
    }
}

/// 壁の時計か TAI を合わせたあと (Linux の clock_was_set): その時計の時刻で待っているものの期限を見なおす。大きなロックの
/// 中で呼ぶ
fn was_set() {
    crate::proc::clock_was_set();
    for h in &ON_SET {
        let f = h.load(Ordering::Acquire);
        if f == 0 {
            break;
        }
        // SAFETY: on_set が fn() だけを置く
        let f: fn() = unsafe { core::mem::transmute::<usize, fn()>(f) };
        f();
    }
}

/// 待つ期限: その時計の時刻 at (ns)。壁の時計と TAI のものは、時計を合わせると動く (proc::sleep_due)
#[derive(Clone, Copy, PartialEq)]
pub struct Due {
    pub clock: Clock,
    pub at: u64,
}

/// 時計 c の時刻 at は、起動からの何 ns か (起動より前なら 1: もう過ぎている)。CPU の時計は None
pub fn mono_of(c: Clock, at: u64) -> Option<u64> {
    let off = match c {
        Clock::Real => REAL_OFF.load(Ordering::Relaxed),
        Clock::Tai => REAL_OFF.load(Ordering::Relaxed).wrapping_add(TAI_OFF.load(Ordering::Relaxed)),
        Clock::Mono => 0,
        Clock::Cpu { .. } => return None,
    };
    Some((at as i128 - off as i64 as i128).clamp(1, u64::MAX as i128) as u64)
}

/// 壁の時計を少しずつ動かす残り (ns。adjtime)。1 秒に 500 µs まで (Linux の MAX_TICKADJ) なので、1 回の tick で 5 µs
static SLEW: AtomicI64 = AtomicI64::new(0);
/// さいごに動かしたとき (起動からの ns)
static SLEWED: AtomicU64 = AtomicU64::new(0);

/// 残り (ns)
pub fn slew_left() -> i64 {
    SLEW.load(Ordering::Relaxed)
}

/// 残りを ns にする (前の残りは捨てる: Linux の ADJ_OFFSET_SINGLESHOT)
pub fn slew(ns: i64) {
    SLEWED.store(uptime_ns(), Ordering::Relaxed);
    SLEW.store(ns, Ordering::Relaxed);
}

/// tick ごと (cpu0) に、たったぶんだけ (長く鳴らなかったあとでも、0.1 秒ぶんまで)
fn slew_some() {
    let left = SLEW.load(Ordering::Relaxed);
    if left == 0 {
        return;
    }
    let now = uptime_ns();
    let most = (now.saturating_sub(SLEWED.swap(now, Ordering::Relaxed)).min(100_000_000) / 2000) as i64;
    let d = left.clamp(-most, most);
    // あいだに slew で決めなおされていたら、つぎの tick で
    if SLEW.compare_exchange(left, left - d, Ordering::Relaxed, Ordering::Relaxed).is_ok() {
        let new = REAL_OFF.fetch_add(d as u64, Ordering::SeqCst).wrapping_add(d as u64);
        crate::vdso::set_real_off(new);
        // 少しずつ動いているあいだは、1 秒ごとに、壁の時計を待つものの期限も
        if ticks() % HZ == 0 || left == d {
            was_set();
        }
    }
}

// ---- 時計 (clock_gettime / clock_getres / timer_create の clockid: Linux の posix_clocks と posix-cpu-timers) ----

/// 1 tick の ns (Linux の TICK_NSEC)。aios のタイマは tick の境めで鳴るので、壁と起動からの時計の細かさはこれ
pub const TICK_NS: u64 = 1_000_000_000 / HZ;

/// clockid の中身
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Clock {
    /// 壁の時計 (REALTIME 0、REALTIME_COARSE 5、REALTIME_ALARM 8)
    Real,
    /// TAI (11): 壁の時計に、うるう秒 (set_tai) を足したもの
    Tai,
    /// 起動からの時計 (MONOTONIC 1、MONOTONIC_RAW 4、MONOTONIC_COARSE 6、BOOTTIME 7、BOOTTIME_ALARM 9: 眠らないので同じ)
    Mono,
    /// CPU の時計: スレッドのものか (でなければプロセス)、本当の番号 (tid か tgid)、PROF (0) / VIRT (1) / SCHED (2)
    Cpu { thread: bool, pid: u32, which: u8 },
}

/// clockid をほどく (Linux の clockid_to_kclock と pid_for_clock)。PROCESS_CPUTIME_ID (2) と THREAD_CPUTIME_ID (3) は
/// 自分、負のものは CPU の時計 (~pid << 3 | スレッド 4 | which) で、pid 0 は自分。スレッドの時計は同じスレッド
/// グループのものだけ、プロセスの時計はスレッドグループの代表 (gettime なら自分のスレッドの番号も)。知らない時計、
/// いないもの、which が 3 (と fd の時計) は EINVAL
pub fn clock_of(clk: i32, gettime: bool) -> Result<Clock, i64> {
    const EINVAL: i64 = 22;
    let me = crate::proc::current();
    match clk {
        0 | 5 | 8 => Ok(Clock::Real),
        11 => Ok(Clock::Tai),
        1 | 4 | 6 | 7 | 9 => Ok(Clock::Mono),
        2 => Ok(Clock::Cpu { thread: false, pid: me.tgid, which: 2 }),
        3 => Ok(Clock::Cpu { thread: true, pid: me.pid, which: 2 }),
        c if c < 0 => {
            let which = (c & 3) as u8;
            let thread = c & 4 != 0;
            if which == 3 {
                return Err(-EINVAL);
            }
            let upid = !(c >> 3) as u32;
            if upid == 0 {
                return Ok(Clock::Cpu { thread, pid: if thread { me.pid } else { me.tgid }, which });
            }
            let g = crate::ns::to_global(upid).ok_or(-EINVAL)?;
            if thread {
                let t = crate::proc::find_thread(g).ok_or(-EINVAL)?;
                if t.tgid != me.tgid {
                    return Err(-EINVAL);
                }
                return Ok(Clock::Cpu { thread, pid: g, which });
            }
            if gettime && g == me.pid {
                return Ok(Clock::Cpu { thread, pid: me.tgid, which });
            }
            crate::proc::find_leader_any(g).ok_or(-EINVAL)?;
            Ok(Clock::Cpu { thread, pid: g, which })
        }
        _ => Err(-EINVAL),
    }
}

/// 時計のいまの値 (ns)。CPU の時計: SCHED と PROF は走った時間、VIRT はユーザーで走った時間。もういなければ EINVAL
pub fn clock_ns(c: Clock) -> Result<u64, i64> {
    const EINVAL: i64 = 22;
    Ok(match c {
        Clock::Real => epoch_ns(),
        Clock::Tai => tai_ns(),
        Clock::Mono => uptime_ns(),
        Clock::Cpu { thread: true, pid, which } => {
            let t = crate::proc::find_thread(pid).ok_or(-EINVAL)?;
            if which == 1 { crate::proc::user_sys_ns(t, true).0 } else { crate::proc::cpu_ns(t) }
        }
        Clock::Cpu { thread: false, pid, which } => {
            let l = crate::proc::find_leader_any(pid).ok_or(-EINVAL)?;
            if which == 1 { crate::proc::user_sys_ns(l, false).0 } else { crate::proc::group_cpu_ns(pid) }
        }
    })
}

/// 時計の細かさ (ns: Linux の hrtimer_resolution と LOW_RES_NSEC): 壁と起動からの時計は 1 (眠りの期限は timer::hr_arm で
/// その時刻に鳴らす)、COARSE (clk 5、6) は tick、CPU の SCHED は 1、ほかの CPU の時計は tick
pub fn clock_res(c: Clock, clk: i32) -> u64 {
    match c {
        Clock::Cpu { which: 2, .. } => 1,
        Clock::Real | Clock::Tai | Clock::Mono if !matches!(clk, 5 | 6) => 1,
        _ => TICK_NS,
    }
}

/// 起動してからの tick (HZ 分の 1 秒)。割り込みの回数ではなく、カウンタ (CNTVCT) から計算する。
/// 割り込みは遅れたりまとまったりする (Mac の HVF では特に) ので、数えると時計が遅れる
pub fn ticks() -> u64 {
    uptime_ns() / (1_000_000_000 / HZ)
}

/// いまから ns たったときの期限 (tick)。その tick になれば、かならず ns たっている: 早く起きない (Linux の hrtimer と
/// 同じきまり。aios は tick の境め (10 ms ごと) で起きるので、そこまで遅れる)。前の ticks() + 切り上げた tick の数は、
/// tick の途中から待つと 1 tick 近く早く起きた。0 はいま (待たない)
pub fn ticks_after(ns: u64) -> u64 {
    if ns == 0 {
        return ticks();
    }
    uptime_ns().saturating_add(ns).div_ceil(1_000_000_000 / HZ)
}

/// cpu0 を見張る間 (Linux の softlockup の sample_period: 2 * watchdog_thresh / 5)
const WATCH_SECS: u64 = 4;

/// 仕事がなくて眠る CPU (cpu0 以外) はタイマを止める (起こすのは IPI。時刻や期限は cpu0 が見る)。
/// 眠っている CPU が 1 秒に 100 回起きると、QEMU (TCG / HVF) の中で取りあいになって遅くなる。
/// cpu1 だけは WATCH_SECS おきに起きる: cpu0 が大きなロックをはなさないまま止まり、ほかがみな眠っていると、ロックを
/// 待つものがなく、だれも気づかない (lastwords.rs の Watch は、ロックを待つものが見る)
pub fn idle(on: bool) {
    turn(0);
    if crate::smp::id() == 0 {
        return;
    }
    crate::lastwords::beat(on);
    if on {
        // 精しい期限 (眠りの期限、itimer や POSIX タイマー、perf) があれば、tick は止めてもそのときだけ鳴らす。もう
        // 過ぎていても (割り込みを止めていたカーネルの中で来た) 鳴らしたまま: wfi がすぐ起きて hr_run が見る。前は
        // 過ぎていればタイマを止めていて、その期限は cpu0 の次の tick まで見られず、100 us の itimer が 10 ms あいた
        let cpu = crate::smp::id();
        let h = HR[cpu].load(Ordering::Relaxed);
        if h != 0 {
            timer_arm(h);
            return;
        }
        // 周波数の頼みが高いままなら、低くなるまで 2 tick おきに起きて見なおす (arch の pstate.rs)
        if crate::arch::pstate::high() {
            timer_arm(counter() + freq() * 2 / HZ);
        } else if cpu == 1 {
            timer_arm(counter() + WATCH_SECS * freq());
        } else {
            timer_off();
        }
    } else {
        // 粗い時計も、起きたところで (Linux の tick_irq_enter と tick_nohz_update_jiffies: 眠っていた CPU は、どれでも
        // 進める)。眠っては少しだけ動く CPU には tick が来ないので、cpu0 が割り込みを止めたまま長くいると (端末に字を
        // 出すなど)、動いているのに時計が止まり、30 ms ずつあけて書いたファイルの mtime が同じになった
        let now = counter();
        coarse_at(crate::arch::counter_ns(now));
        rearm_from(now);
        crate::arch::pstate::update();
    }
}

/// 2 つめからの CPU: 自分のタイマを動かす
pub fn init_cpu() {
    crate::irq::enable(IRQ);
    crate::vdso::allow_counter();
    rearm();
}

/// タイマの割り込み (CPU ごと)。時刻を進めるなどは cpu0 だけ。tick でなく、perf の期限か番の終わりだけで鳴ったなら false
pub fn tick() -> bool {
    let cpu = crate::smp::id();
    let now = counter();
    crate::lastwords::watch_others();
    for t in [&HR[cpu], &TURN[cpu]] {
        if now >= t.load(Ordering::Relaxed) {
            t.store(0, Ordering::Relaxed);
        }
    }
    let next = NEXT_TICK[cpu].load(Ordering::Relaxed);
    if next != 0 && now < next {
        program(cpu);
        return false;
    }
    crate::lastwords::beat(false);
    crate::proc::account_tick();
    crate::arch::pstate::update();
    // 粗い時計 (どの CPU でも: cpu0 が長く割り込みを止めていても進む)
    coarse_at(uptime_ns());
    if crate::smp::id() != 0 {
        rearm();
        return true;
    }
    // 前の割り込みから何 tick も進んでいることがある (期限は <= で比べるので、飛んでもよい)
    let now = ticks();
    let prev = TICKS.swap(now, Ordering::Relaxed);
    slew_some();
    if now / HZ != prev / HZ {
        crate::proc::every_second();
    }
    // 置いたもの (timerfd の期限、割り込みの来なかったディスクの要求、5 tick ごとの TCP の再送など)
    for (p, f) in &EVERY {
        let f = f.load(Ordering::Acquire);
        if f == 0 {
            break;
        }
        // 1 は割り込みのたびに (tick が進んでいなくても)
        let p = p.load(Ordering::Relaxed);
        if p <= 1 || now / p != prev / p {
            // SAFETY: every が fn() だけを置く
            let f: fn() = unsafe { core::mem::transmute::<usize, fn()>(f) };
            f();
        }
    }
    rearm();
    true
}

// ---- 精しい期限 (Linux の hrtimer) ----
// 期限を待つもの (眠り、timerfd、POSIX タイマー、itimer、キーのくり返し) をみな、期限の順に 1 本に並べて、来たものだけを、早いもの
// から呼ぶ。前は、割り込みのたびに、期限つきで眠っているものと、動いているタイマをみな見ていた (かかる時間が、動かしたタイマの数の
// 2 乗で増えるので、ふつうの人が 1 万こ動かすと、ほかの人の速さが 60 分の 1 になった)。
// 期限は、それを決めた CPU のタイマ (hr_arm) で鳴らす。どの CPU のタイマの割り込みでも、期限が来ていれば呼ぶ (hr_run)。
// CPU の時計のものも同じ並びに、時計ごとにまとまって入る: tick のときに走っているものの時計だけを見る (cpu_run)

/// (時計、その時刻 (ns)、入れた順) の順。時計は Mono か Cpu だけ
type Key = (Clock, u64, u64);
type Queue = alloc::collections::BTreeMap<Key, (fn(usize), usize)>;
static QUEUE: crate::cell::Bkl<Queue> = crate::cell::Bkl::new(Queue::new());

/// 1 つの期限 (Linux の struct hrtimer)。落とすと、やめる
pub struct Hr(Option<Key>);

impl Hr {
    pub const fn new() -> Hr {
        Hr(None)
    }

    /// 時計 c の at ns に f(arg) を呼ぶ (前に決めたものはやめる)。もう過ぎていれば、すぐ (CPU の時計は、相手がつぎに走っている tick に)。
    /// 壁の時計と TAI は、いまの差で起動からの時計にする: 合わせられたら、決めたほうが決めなおす (on_set)
    pub fn set(&mut self, c: Clock, at: u64, f: fn(usize), arg: usize) {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        self.cancel();
        let (c, at) = mono_of(c, at).map_or((c, at), |m| (Clock::Mono, m));
        let key = (c, at, SEQ.fetch_add(1, Ordering::Relaxed));
        self.0 = Some(key);
        QUEUE.get().insert(key, (f, arg));
        if c == Clock::Mono {
            hr_arm(at.saturating_sub(uptime_ns()));
        }
    }

    /// 起動からの at ns に。前に決めたもののほうが早ければ、そのまま
    pub fn sooner(&mut self, at: u64, f: fn(usize), arg: usize) {
        if self.0.is_none_or(|k| at < k.1 || !QUEUE.get().contains_key(&k)) {
            self.set(Clock::Mono, at, f, arg);
        }
    }

    pub fn cancel(&mut self) {
        if let Some(k) = self.0.take() {
            QUEUE.get().remove(&k);
        }
    }
}

impl Drop for Hr {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// 1 度に呼ぶ数。何万こが同じ時刻に来ても、割り込みの中で大きなロックを長く持たないように
const BATCH: usize = 128;

/// 時計 c の期限の来たものを呼ぶ (BATCH こまで)。つぎの期限
fn run(c: Clock, now: impl Fn() -> u64) -> Option<u64> {
    for n in 0.. {
        let (&k, &(f, arg)) = QUEUE.get().range((c, 0, 0)..).next().filter(|e| e.0.0 == c)?;
        if n == BATCH || k.1 > now() {
            return Some(k.1);
        }
        QUEUE.get().remove(&k);
        f(arg);
    }
    None
}

/// タイマの割り込みから (どの CPU でも): 期限の来たものを呼び、次の期限でこの CPU のタイマを鳴らす。この CPU のタイマ (HR) は
/// 期限を 1 つしか持たないので、ほかの期限で鳴ったときは、そのぶんを忘れている。1 tick より近ければここで鳴らしなおす (遠いものは、
/// 近くなってから cpu0 の tick が)。呼びきれなかったら、ロックを待つものを先に通してから
pub fn hr_run() {
    const REST: u64 = 20_000;
    let now = uptime_ns();
    let Some(at) = run(Clock::Mono, || now) else { return };
    let d = if at > now { at - now } else { REST };
    if d < TICK_NS {
        hr_arm(d);
    }
}

/// tick ごと (timer::every、cpu0): いま走っているスレッドとそのプロセスの、CPU の時計の期限 (Linux の run_posix_cpu_timers も、tick の
/// ときに走っているものだけ)
pub fn cpu_run() {
    if !QUEUE.get().last_key_value().is_some_and(|(k, _)| k.0 > Clock::Mono) {
        return;
    }
    for p in crate::proc::running() {
        for which in 0..3 {
            for (thread, pid) in [(true, p.pid), (false, p.tgid)] {
                let c = Clock::Cpu { thread, pid, which };
                run(c, || clock_ns(c).unwrap_or(0));
            }
        }
    }
}

/// 壁の時計か TAI を合わせたときに呼ぶもの: その時計の時刻を待つものの期限を見なおす (Linux の clock_was_set)
const NR_SET: usize = 4;
static ON_SET: [core::sync::atomic::AtomicUsize; NR_SET] = [const { core::sync::atomic::AtomicUsize::new(0) }; NR_SET];

/// f を、時計を合わせたときに呼ぶものとして置く (起動のとき)
pub fn on_set(f: fn()) {
    let Some(h) = ON_SET.iter().find(|h| h.load(Ordering::Relaxed) == 0) else { panic!("timer: more than {} clock hooks", NR_SET) };
    h.store(f as usize, Ordering::Release);
}

/// tick ごと (cpu0) に呼ぶもの (Linux では装置やプロトコルがそれぞれ回す timer_list: CPU の時計の itimer と POSIX タイマーと timerfd、割り込みの来なかった
/// ディスクの要求、TCP の再送など)。(何 tick ごとか, 呼ぶもの)。置いた順に呼ぶ。起動のとき (や modprobe のとき) に every で
const NR_EVERY: usize = 16;
static EVERY: [(AtomicU64, core::sync::atomic::AtomicUsize); NR_EVERY] = [const { (AtomicU64::new(0), core::sync::atomic::AtomicUsize::new(0)) }; NR_EVERY];
static EVERY_LOCK: crate::spinlock::SpinLock<()> = crate::spinlock::SpinLock::new(());

/// period tick ごとに f を呼ぶ (1 なら tick ごと)
pub fn every(period: u64, f: fn()) {
    let g = EVERY_LOCK.lock();
    let Some((p, h)) = EVERY.iter().find(|e| e.1.load(Ordering::Relaxed) == 0) else { panic!("timer: more than {} tick hooks", NR_EVERY) };
    p.store(period, Ordering::Relaxed);
    h.store(f as usize, Ordering::Release);
    drop(g);
}
