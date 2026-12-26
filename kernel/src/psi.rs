// psi.rs: 待ちの目もり (PSI。Linux の kernel/sched/psi.c と doc の accounting/psi)。/proc/pressure/{cpu,io,memory} と cgroup の
// cpu.pressure、io.pressure、memory.pressure、cgroup.pressure。
//
// CPU の空きを待つもの、ディスクを待つもの (proc::as_io)、メモリの回収を待つもの (proc::memstall) の数を、変わるたびに数えて、
// 待たされた時間の割合を出す。some は、仕事のあるもの (か CPU) のうち、だれかが待たされている分。full は、だれも進まない分。
//
//   threads = min(仕事のあるスレッド, CPU の数)
//      some = min(待っているもの / threads, 1)
//      full = (threads - min(進んでいるもの, threads)) / threads
//
// Linux は CPU ごとに数えて、あとから均してこの式に近づける (順番の列が CPU ごとなので)。aios の順番の列はみんなで 1 つで、
// 状態が変わるのは大きなロックの中だけなので、式のとおりに数える。
//
// 平均 (avg10、avg60、avg300) は 2 秒ごと。しらせ (書いた "some 150000 1000000": 1 秒のうち 150 ms 待たされたら poll の
// POLLPRI) は、CAP_SYS_RESOURCE のある人が書いたものは窓の 1/10 ごと、ほかの人のもの (窓は 2 秒の倍数だけ) は平均といっしょに見る
use crate::cell::Bkl;
use crate::proc::{Proc, State};
use crate::timer::{Clock, Hr, uptime_ns};
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::Cell;

const EBUSY: i64 = 16;
const ENODEV: i64 = 19;

/// スレッドのようす (Linux の TSK_*): ディスクを待っている、回収の中、走れる、走っている
const IOWAIT: u8 = 1;
const MEMSTALL: u8 = 2;
const RUNNING: u8 = 4;
const ONCPU: u8 = 8;

/// 目もりの番号 (Linux の enum psi_res)。もののありか (total など) では 2 つずつ (some、full)
const CPU: usize = 2;
/// /proc/pressure の名前 (目もりの番号の順: 0 は io、1 は memory)
pub const NAMES: [&str; 3] = ["io", "memory", "cpu"];
const STATES: usize = 6;

/// 平均を出す間 (Linux の PSI_FREQ: HZ が 250 のときの 2 * HZ + 1)
const PERIOD: u64 = 2_004_000_000;
/// Linux の EXP_10s、EXP_60s、EXP_300s (1/exp(2s/10s) など。11 ビットの固定小数点)
const EXP: [u64; 3] = [1677, 1981, 2034];
const FIXED_1: u64 = 1 << 11;
/// しらせの窓の上限 (Linux の WINDOW_MAX_US) と、窓を分ける数 (UPDATES_PER_WINDOW)
const WINDOW_MAX_US: u32 = 10_000_000;
const UPDATES: u64 = 10;
/// しらせを見る間の、いちばん短いもの (Linux の 1 jiffy。HZ が 250)
const JIFFY: u64 = 4_000_000;

/// 1 / n (16 ビットの固定小数点)。threads は CPU の数まで
const RECIP: [u32; 65] = {
    let mut t = [0; 65];
    let mut i = 1;
    while i < 65 {
        t[i] = 65536 / i as u32;
        i += 1;
    }
    t
};

/// 数える組 (Linux の psi_group): 機械ぜんたい (SYS) か、cgroup 1 つ
pub struct Group {
    /// 上の cgroup (None なら、上は SYS)
    up: Option<Rc<Group>>,
    acc: Bkl<Acc>,
}

struct Acc {
    /// cgroup.pressure と、0 にされた回数 (そのとき開いていたファイルは、もう読めない)
    on: bool,
    era: u32,
    /// ディスクを待つもの、回収の中のもの、走れるもの、走れて回収の中のもの、走っているもの、どれかのもの
    io: u32,
    mem: u32,
    run: u32,
    mem_run: u32,
    cpu: u32,
    any: u32,
    /// ここまで数えた時刻と、いま増える速さ (16 ビットの固定小数点)。busy はどれかが 0 でない
    at: u64,
    rate: [u32; STATES],
    busy: bool,
    /// 待たされた時間 (ns) と、その下の 16 ビット
    total: [u64; STATES],
    frac: [u32; STATES],
    /// 平均を出してから、仕事のあるものがいた
    seen: bool,
    avg: [[u64; 3]; STATES],
    avg_total: [u64; STATES],
    avg_last: u64,
    avg_next: u64,
    trigs: Vec<Rc<Trig>>,
    /// はやく見るしらせ (Linux の rtpoll_*)
    poll_states: u8,
    poll_min: u64,
    poll_until: u64,
    poll_next: u64,
    poll_total: [u64; STATES],
    poll_seen: [u64; STATES],
    poll_on: bool,
    poll_hr: Hr,
    /// cgroup の番号 (SYS は 0): poll_hr から引く
    id: u64,
}

const NEW: Acc = Acc {
    on: true,
    era: 0,
    io: 0,
    mem: 0,
    run: 0,
    mem_run: 0,
    cpu: 0,
    any: 0,
    at: 0,
    rate: [0; STATES],
    busy: false,
    total: [0; STATES],
    frac: [0; STATES],
    seen: false,
    avg: [[0; 3]; STATES],
    avg_total: [0; STATES],
    avg_last: 0,
    avg_next: PERIOD,
    trigs: Vec::new(),
    poll_states: 0,
    poll_min: u64::MAX,
    poll_until: 0,
    poll_next: u64::MAX,
    poll_total: [0; STATES],
    poll_seen: [0; STATES],
    poll_on: false,
    poll_hr: Hr::new(),
    id: 0,
};

static SYS: Bkl<Group> = Bkl::new(Group { up: None, acc: Bkl::new(NEW) });
/// cgroup の番号から組 (根は SYS なのでない)
static GROUPS: Bkl<BTreeMap<u64, Rc<Group>>> = Bkl::new(BTreeMap::new());
/// 平均を出すタイマ。だれも仕事をしていなければ止まる
static CLOCK: Bkl<(bool, Hr)> = Bkl::new((false, Hr::new()));
static CHAN: u8 = 0;

/// しらせ (Linux の psi_trigger)
struct Trig {
    state: usize,
    /// CAP_SYS_RESOURCE のある人のもの (はやく見る)
    fast: bool,
    threshold: u64,
    size: u64,
    start: Cell<u64>,
    start_value: Cell<u64>,
    prev_growth: Cell<u64>,
    last: Cell<u64>,
    pending: Cell<bool>,
    /// まだ poll に渡していない
    event: Cell<bool>,
    /// 出した数 (epoll の EPOLLET)
    count: Cell<u64>,
    dead: Cell<bool>,
}

impl Trig {
    fn reset(&self, now: u64, value: u64, prev: u64) {
        self.start.set(now);
        self.start_value.set(value);
        self.prev_growth.set(prev);
    }

    /// 窓の中で増えた分 (Linux の window_update: 前の窓の増えかたで、足りないところを補う)
    fn growth(&self, now: u64, value: u64) -> u64 {
        let (gone, mut growth) = (now - self.start.get(), value - self.start_value.get());
        if gone > self.size {
            self.reset(now, value, growth);
        } else {
            growth += (self.prev_growth.get() as u128 * (self.size - gone) as u128 / self.size as u128) as u64;
        }
        growth
    }

    /// Linux の update_triggers の 1 つ。grew は、前に見たときから待ちが増えた。しらせを出したら true (呼ぶ人が、組を放してから起こす)
    fn look(&self, now: u64, value: u64, grew: bool) -> bool {
        if !grew && !self.pending.get() {
            return false;
        }
        if grew {
            let g = self.growth(now, value);
            if !self.pending.get() {
                if g < self.threshold {
                    return false;
                }
                self.pending.set(true);
            }
        }
        // しらせは、窓ごとに 1 度まで
        if now < self.last.get() + self.size {
            return false;
        }
        let new = !self.event.replace(true);
        self.count.set(self.count.get() + new as u64);
        self.last.set(now);
        self.pending.set(false);
        new
    }
}

/// Linux の calc_load と calc_load_n (n 回分)
fn calc_load(load: u64, exp: u64, active: u64) -> u64 {
    let v = load * exp + active * (FIXED_1 - exp);
    (if active >= load { v + FIXED_1 - 1 } else { v }) / FIXED_1
}

fn calc_load_n(load: u64, exp: u64, active: u64, mut n: u64) -> u64 {
    let (mut r, mut x) = (FIXED_1, exp);
    while n > 0 {
        if n & 1 != 0 {
            r = (r * x + FIXED_1 / 2) / FIXED_1;
        }
        x = (x * x + FIXED_1 / 2) / FIXED_1;
        n >>= 1;
    }
    calc_load(load, r, active)
}

impl Acc {
    /// now まで数える
    fn add_up(&mut self, now: u64) {
        let dt = now.saturating_sub(self.at);
        self.at = now;
        if !self.busy {
            return;
        }
        for s in 0..STATES {
            if self.rate[s] != 0 {
                let v = self.frac[s] as u64 + dt * self.rate[s] as u64;
                self.total[s] += v >> 16;
                self.frac[s] = (v & 0xffff) as u32;
            }
        }
    }

    /// いま増える速さ (はじめの式。Linux の test_states)
    fn rates(&mut self) {
        if !self.on || self.io | self.mem == 0 && self.run == self.cpu {
            (self.rate, self.busy) = ([0; STATES], false);
            return;
        }
        let t = self.any.clamp(1, crate::smp::online().min(64) as u32);
        let one = RECIP[t as usize];
        // 待っているもの wait と、進んでいるもの go
        let part = |wait: u32, go: u32| {
            let some = wait.min(t);
            [some * one, (t - go.min(t)).min(some) * one]
        };
        let (io, mem, cpu) = (part(self.io, self.run), part(self.mem, self.run - self.mem_run), part(self.run - self.cpu, self.cpu));
        self.rate = [io[0], io[1], mem[0], mem[1], cpu[0], cpu[1]];
        self.busy = true;
    }

    /// スレッド 1 つのようすが old から new に
    fn shift(&mut self, now: u64, old: u8, new: u8) {
        self.add_up(now);
        let step = |n: &mut u32, bits: u8| {
            let on = |f: u8| (f & bits == bits) as u32;
            *n = (*n + on(new)).saturating_sub(on(old));
        };
        step(&mut self.io, IOWAIT);
        step(&mut self.mem, MEMSTALL);
        step(&mut self.run, RUNNING);
        step(&mut self.mem_run, RUNNING | MEMSTALL);
        step(&mut self.cpu, ONCPU);
        self.any = (self.any + (new != 0) as u32).saturating_sub((old != 0) as u32);
        self.seen |= self.any != 0;
        self.rates();
        if self.poll_states != 0 && !self.poll_on && self.rate.iter().enumerate().any(|(s, &r)| r != 0 && self.poll_states >> s & 1 != 0) {
            self.poll_at(now + JIFFY);
        }
    }

    fn poll_at(&mut self, at: u64) {
        self.poll_on = true;
        self.poll_hr.set(Clock::Mono, at, poll_due, self.id as usize);
    }

    /// 平均を出す (Linux の update_averages)
    fn averages(&mut self, now: u64) {
        let missed = (now - self.avg_next) / PERIOD;
        let period = (now - (self.avg_last + missed * PERIOD).min(now)).max(1);
        self.avg_next += (1 + missed) * PERIOD;
        self.avg_last = now;
        for s in 0..STATES {
            let sample = (self.total[s] - self.avg_total[s]).min(period);
            self.avg_total[s] += sample;
            let pct = sample * 100 / period * FIXED_1;
            for (a, e) in self.avg[s].iter_mut().zip(EXP) {
                if missed > 0 {
                    *a = calc_load_n(*a, e, 0, missed);
                }
                *a = calc_load(*a, e, pct);
            }
        }
    }

    /// 平均のタイマ (Linux の psi_avgs_work)。(仕事のあるものがいた, しらせを出した)
    fn tick(&mut self, now: u64) -> (bool, bool) {
        let seen = core::mem::replace(&mut self.seen, self.any != 0);
        if !seen && !self.trigs.iter().any(|t| t.pending.get()) {
            return (false, false);
        }
        self.add_up(now);
        let mut rang = false;
        if now >= self.avg_next {
            for t in self.trigs.iter().filter(|t| !t.fast) {
                rang |= t.look(now, self.total[t.state], self.total[t.state] != self.avg_total[t.state]);
            }
            self.averages(now);
        }
        (true, rang)
    }

    /// はやく見るしらせのタイマ (Linux の psi_rtpoll_work)。しらせを出したら true
    fn poll(&mut self, now: u64) -> bool {
        let mut rang = false;
        let mut keep = now <= self.poll_until;
        self.poll_on = keep;
        self.add_up(now);
        let grew = (0..STATES).any(|s| self.poll_states >> s & 1 != 0 && self.total[s] != self.poll_seen[s]);
        self.poll_seen = self.total;
        if grew {
            if now > self.poll_until {
                for t in self.trigs.iter().filter(|t| t.fast) {
                    t.reset(now, self.total[t.state], 0);
                }
                self.poll_total = self.total;
                self.poll_next = now + self.poll_min;
            }
            self.poll_until = now.saturating_add(self.poll_min.saturating_mul(UPDATES));
            keep = true;
        }
        if !keep {
            self.poll_next = u64::MAX;
            return false;
        }
        if now >= self.poll_next {
            if grew {
                for t in self.trigs.iter().filter(|t| t.fast) {
                    rang |= t.look(now, self.total[t.state], self.total[t.state] != self.poll_total[t.state]);
                }
                self.poll_total = self.total;
            }
            self.poll_next = now + self.poll_min;
        }
        self.poll_at(self.poll_next.max(now) + JIFFY);
        rang
    }

    /// しらせが足された・外れた: 見るものと間を決めなおす
    fn retune(&mut self) {
        let fast = || self.trigs.iter().filter(|t| t.fast);
        let states = fast().fold(0, |m, t| m | 1 << t.state);
        let min = fast().map(|t| t.size / UPDATES).min().unwrap_or(u64::MAX);
        (self.poll_states, self.poll_min) = (states, min);
        if states == 0 {
            (self.poll_until, self.poll_on) = (0, false);
            self.poll_hr.cancel();
        }
    }

    /// しらせをみな終わりに (呼ぶ人が、組を放してから起こす)
    fn drop_trigs(&mut self) {
        for t in core::mem::take(&mut self.trigs) {
            t.dead.set(true);
        }
        self.retune();
    }
}

/// poll で待つ印
pub fn key() -> usize {
    &raw const CHAN as usize
}

/// 番号 id の組 (根と 0 は機械ぜんたい)
fn with<T>(id: u64, f: impl FnOnce(&Group) -> T) -> Option<T> {
    if id <= crate::ns::CGROUP_ROOT { Some(f(SYS.get())) } else { GROUPS.get().get(&id).cloned().map(|g| f(&g)) }
}

fn poll_due(id: usize) {
    if with(id as u64, |g| g.acc.get().poll(uptime_ns())) == Some(true) {
        crate::proc::poll_wake(key());
    }
}

/// 平均の時刻が来た: みなの組を。だれも仕事をしていなかったら、止める (つぎの shift がまた動かす)
fn clock_due(_: usize) {
    let now = uptime_ns();
    let (mut on, mut rang) = SYS.get().acc.get().tick(now);
    for g in GROUPS.get().values() {
        let t = g.acc.get().tick(now);
        (on, rang) = (on | t.0, rang | t.1);
    }
    let c = CLOCK.get();
    c.0 = on;
    if on {
        // (機械ぜんたいのものが休んでいて、cgroup のしらせだけが待っていることもある: そのとき avg_next は前のまま)
        let next = SYS.get().acc.get().avg_next;
        c.1.set(Clock::Mono, if next > now { next } else { now + PERIOD } + 1_000_000, clock_due, 0);
    }
    if rang {
        crate::proc::poll_wake(key());
    }
}

fn shift(at: Option<&Rc<Group>>, now: u64, old: u8, new: u8) {
    let mut g = at;
    while let Some(x) = g {
        x.acc.get().shift(now, old, new);
        g = x.up.as_ref();
    }
    SYS.get().acc.get().shift(now, old, new);
    let c = CLOCK.get();
    if !c.0 {
        c.0 = true;
        c.1.set(Clock::Mono, now + PERIOD, clock_due, 0);
    }
}

/// p のようすが変わったかもしれない (起きた、走りだした、CPU からおりた、回収に入った・出た)。何度呼んでもよい
pub fn settle(p: &mut Proc, now: u64) {
    let mut f = match p.state {
        State::Running => RUNNING | ONCPU,
        State::Runnable => RUNNING,
        State::Sleeping if p.psi_io => IOWAIT,
        State::Sleeping => 0,
        _ => {
            p.psi_mem = 0;
            0
        }
    };
    if p.psi_mem != 0 {
        f |= MEMSTALL;
    }
    let old = core::mem::replace(&mut p.psi_on, f);
    if old != f {
        shift(p.psi.as_ref(), now, old, f);
    }
}

/// p が cgroup id に移った (Linux の cgroup_move_task)
pub fn join(p: &mut Proc, id: u64) {
    let to = GROUPS.get().get(&id).cloned();
    let now = uptime_ns();
    if p.psi_on != 0 {
        shift(p.psi.as_ref(), now, p.psi_on, 0);
    }
    p.psi = to;
    if p.psi_on != 0 {
        shift(p.psi.as_ref(), now, 0, p.psi_on);
    }
}

/// cgroup id を作った (Linux の psi_cgroup_alloc)
pub fn add(id: u64, parent: u64) {
    let now = uptime_ns();
    // 平均の時刻は、機械ぜんたいのものにそろえる (タイマは 1 つ)
    let base = SYS.get().acc.get().avg_next;
    let next = if base > now { base } else { base + ((now - base) / PERIOD + 1) * PERIOD };
    let up = GROUPS.get().get(&parent).cloned();
    GROUPS.get().insert(id, Rc::new(Group { up, acc: Bkl::new(Acc { id, at: now, avg_last: now, avg_next: next, ..NEW }) }));
}

/// cgroup id を消した (rmdir): しらせはみな終わり
pub fn gone(id: u64) {
    if let Some(g) = GROUPS.get().remove(&id) {
        g.acc.get().drop_trigs();
        crate::proc::poll_wake(key());
    }
}

/// cgroup.pressure
pub fn enabled(id: u64) -> bool {
    with(id, |g| g.acc.get().on).unwrap_or(true)
}

/// cgroup.pressure に書いた。止めると、開いていたファイルのしらせも終わる
pub fn enable(id: u64, on: bool) {
    with(id, |g| {
        let a = g.acc.get();
        if a.on != on {
            a.add_up(uptime_ns());
            a.on = on;
            a.rates();
            if !on {
                a.era += 1;
                a.drop_trigs();
            }
        }
    });
    crate::proc::poll_wake(key());
}

/// 目もり res の中身 (Linux の psi_show)
pub fn text(id: u64, res: usize) -> Option<String> {
    with(id, |g| {
        let (a, now) = (g.acc.get(), uptime_ns());
        a.add_up(now);
        if now >= a.avg_next {
            a.averages(now);
        }
        let mut t = String::new();
        for (full, name) in ["some", "full"].iter().enumerate() {
            // CPU の full は、機械ぜんたいでは決まらない
            let s = (!(core::ptr::eq(g, SYS.get()) && res == CPU && full == 1)).then_some(res * 2 + full);
            let (avg, total) = s.map_or(([0; 3], 0), |s| (a.avg[s], a.total[s] / 1000));
            let [x, y, z] = avg.map(|v| format!("{}.{:02}", v / FIXED_1, v % FIXED_1 * 100 / FIXED_1));
            t += &format!("{name} avg10={x} avg60={y} avg300={z} total={total}\n");
        }
        t
    })
}

/// 開いた目もりのファイルの口: しらせを 1 つ持てる
pub struct Tap {
    id: u64,
    res: usize,
    era: u32,
    /// 開いた人に CAP_SYS_RESOURCE があった
    cap: bool,
    trig: Bkl<Option<Rc<Trig>>>,
}

impl Tap {
    pub fn new(id: u64, res: usize) -> Tap {
        Tap { id, res, era: with(id, |g| g.acc.get().era).unwrap_or(0), cap: crate::cred::current().has_cap_own(crate::cred::CAP_SYS_RESOURCE), trig: Bkl::new(None) }
    }

    /// もう使えない: cgroup が消えたか、cgroup.pressure が 1 度 0 になった (Linux の kernfs は、かくしたファイルの開いた口を終わらせる)
    pub fn over(&self) -> bool {
        with(self.id, |g| g.acc.get().era) != Some(self.era)
    }

    /// しらせを書いた (Linux の psi_trigger_create): "some しきい値 窓" か "full ..." (µs)
    pub fn write(&self, b: &[u8]) -> Result<(), i64> {
        if self.over() {
            return Err(-ENODEV);
        }
        if self.trig.get().is_some() {
            return Err(-EBUSY);
        }
        let (kind, us, win) = parse(b).ok_or_else(crate::why::inval)?;
        if win == 0 || win > WINDOW_MAX_US || !self.cap && win % 2_000_000 != 0 || us == 0 || us > win {
            return Err(crate::why::inval());
        }
        let state = self.res * 2 + kind;
        let t = with(self.id, |g| {
            let (a, now) = (g.acc.get(), uptime_ns());
            a.add_up(now);
            let t = Rc::new(Trig {
                state,
                fast: self.cap,
                threshold: us as u64 * 1000,
                size: win as u64 * 1000,
                start: Cell::new(now),
                start_value: Cell::new(a.total[state]),
                prev_growth: Cell::new(0),
                last: Cell::new(0),
                pending: Cell::new(false),
                event: Cell::new(false),
                count: Cell::new(0),
                dead: Cell::new(false),
            });
            a.trigs.push(t.clone());
            a.retune();
            if t.fast {
                a.poll_at(now + JIFFY);
            }
            t
        });
        *self.trig.get() = Some(t.ok_or(-ENODEV)?);
        Ok(())
    }

    /// poll に足すビット (Linux の psi_trigger_poll): しらせを書いていなければ PRI と ERR
    pub fn mask(&self) -> u32 {
        match self.trig.get() {
            Some(t) if !t.dead.get() => if t.event.get() { crate::file::POLLPRI } else { 0 },
            _ => crate::file::POLLPRI | crate::file::POLLERR,
        }
    }

    /// mask を人に渡した
    pub fn shown(&self) {
        if let Some(t) = self.trig.get() {
            t.event.set(false);
        }
    }

    /// 出したしらせの数 (epoll の EPOLLET)
    pub fn count(&self) -> u64 {
        self.trig.get().as_ref().map_or(0, |t| t.count.get() + t.dead.get() as u64)
    }
}

impl Drop for Tap {
    fn drop(&mut self) {
        let Some(t) = self.trig.get().take() else { return };
        with(self.id, |g| {
            let a = g.acc.get();
            a.trigs.retain(|x| !Rc::ptr_eq(x, &t));
            a.retune();
        });
    }
}

/// "some A B" か "full A B" (Linux の sscanf の %u: 前の空白はいくつでも、数のあとのものは見ない。32 ビットをこえた分は落ちる)
fn parse(b: &[u8]) -> Option<(usize, u32, u32)> {
    let kind = [&b"some"[..], b"full"].iter().position(|k| b.starts_with(k))?;
    let mut r = &b[4..];
    let mut num = || {
        r = r.trim_ascii_start();
        let n = r.iter().take_while(|c| c.is_ascii_digit()).count();
        let v = r[..n].iter().fold(0u64, |v, c| v.wrapping_mul(10).wrapping_add((c - b'0') as u64));
        r = &r[n..];
        (n > 0).then_some(v as u32)
    };
    Some((kind, num()?, num()?))
}
