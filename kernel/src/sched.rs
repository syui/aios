// sched.rs: つぎにどのスレッドを走らせるか (Linux の kernel/sched の fair.c と autogroup.c)。
//
// 順番を待つものは、スレッドか組 (Ent)。組は、cgroup の cpu の入れもの (cgroup.rs) か、それのないところではセッション (autogroup:
// setsid のたび) と、root でない人のセッションをまとめた組 (User)。組の中にもスレッドと組が並び、根から順に「使った時間 ÷ 重み」(v) のいちばん小さいものを選んでおりる。だから、
// スレッドを何百も作っても、その組の取り分は変わらない。時間は tick でなく本当に走った ns で数える: tick の直前にいつも眠る
// プログラムも、使っただけ数えられる。
//
// v は、組の中の平均 (vt) から、重みに合わせて 2 スライスと 1 tick (LAG) より離れない (Linux の EEVDF の lag の上限): 1 つの CPU しか使えないもの
// (スレッドが 1 つ、sched_setaffinity) が、使えなかった分をためて、あとでほかを止めたりしない。長く眠っていたものは 1 スライス分だけ前に
// 入る (起きたらすぐ走れる)。
//
// 走らせる CPU はみんなで 1 つの並びを使う (大きなロックの中)。組から何人か同時に走っているあいだは、その分を先に払ったものとして
// 並べる (key)。並びは走ってよい CPU の組みあわせごとに分け、選ぶ CPU で走れないものを見て回らない
use crate::cell::Bkl;
use crate::proc;
use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::rc::{Rc, Weak};
use alloc::vec::Vec;
use core::cell::Cell;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};

/// 組をさすもの。組のメモリはかえさずに使いまわす (FREE) ので、いつでも組をさしている
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Gid(*const Bkl<Group>);
pub const ROOT: Gid = Gid(&raw const TOP);

impl Gid {
    /// 中身。大きなロックは、外からの入り口 (climb など) が見る
    fn get(self) -> &'static mut Group {
        // SAFETY: 上のとおり、いつでも組をさしている
        unsafe { &*self.0 }.alone()
    }
}

/// 重み 1024 (nice 0) で 64 ns が v の 1
const SCALE: u64 = 16;
/// 1 度に走る長さ (ns: sysctl の sched_timeslice_ms のはじめの値)。Linux の 0.7 ms × (1 + log2 CPU の数) を、1 ms の tick に切り上げたもの
pub const SLICE: u64 = 3_000_000;
/// 平均から離れてよい長さ (Linux の entity_lag: 2 スライスと、数えるのが遅れる 1 tick)
const LAG: u64 = 2 * SLICE + crate::timer::TICK_NS;
/// 起こされたものが、走っているものよりこれだけ (v) 前なら、割りこむ (1 ms)
const GRAIN: i64 = (1_000_000 * SCALE / 1024) as i64;

/// 前のほうから、これだけは木でなく小さな列に (ふつうは、並ぶたびにメモリを取らなくてすむ)
const NEAR: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Who {
    Task(u16),
    Group(Gid),
}

/// 並んでいるところ: 鍵、並んだ順、走ってよい CPU
#[derive(Clone, Copy)]
struct At {
    key: u64,
    seq: u64,
    mask: u64,
}

/// 順番を待つもの (Linux の struct sched_entity)
pub struct Ent {
    /// 入っている組と、重みと、その逆数 (2^32 / w: 割り算のかわりに、かける)
    up: Gid,
    w: u32,
    inv: u32,
    /// 使った時間 ÷ 重み (Linux の vruntime) と、その 1 より下 (1/2^32)
    v: u64,
    rem: u32,
    /// 1 スライスぶんの v
    slice: u64,
    /// 走れて、待っている (スレッドだけ。組は、中に待っているものがいるか)
    want: bool,
    /// 走っている数 (スレッドなら 0 か 1)
    on: u32,
    /// 組の重みの和に入っている (待っているか、走っている)
    here: bool,
    at: Option<At>,
}

/// ns の、重みの逆数 inv での v
const fn span(ns: u64, inv: u32) -> u64 {
    ((ns * SCALE) as u128 * inv as u128 >> 32) as u64
}

impl Ent {
    pub const fn new(up: Gid, w: u32) -> Ent {
        let inv = ((1 << 32) / w as u64) as u32;
        Ent { up, w, inv, v: 0, rem: 0, slice: span(SLICE, inv), want: false, on: 0, here: false, at: None }
    }

    fn weigh(&mut self, w: u32) {
        (self.w, self.inv, self.rem) = (w, ((1 << 32) / w as u64) as u32, 0);
        self.slice = span(SLICE, self.inv);
    }

    pub fn vruntime(&self) -> u64 {
        self.v * 1024 / SCALE
    }
}

type Turn = (u64, u64, Who);

/// 同じ CPU で走れるもの: (鍵、並んだ順) の順。near のどれも、far のどれより前
struct Line {
    mask: u64,
    near: Vec<Turn>,
    far: BTreeSet<Turn>,
}

impl Line {
    fn put(&mut self, t: Turn) {
        // 並びの場所は、いまのプロセスの使うメモリに数えない
        let nobody = || crate::heap::as_tag(0);
        if self.far.first().is_some_and(|f| *f < t) {
            let _n = nobody();
            self.far.insert(t);
            return;
        }
        let _n = (self.near.len() == self.near.capacity()).then(nobody);
        self.near.insert(self.near.partition_point(|x| *x < t), t);
        if self.near.len() > NEAR {
            let _n = nobody();
            self.far.extend(self.near.pop());
        }
    }

    fn take(&mut self, t: Turn) {
        match self.near.binary_search(&t) {
            Ok(i) => {
                self.near.remove(i);
                if self.near.is_empty() {
                    self.near.extend(self.far.pop_first());
                }
            }
            Err(_) => _ = self.far.remove(&t),
        }
    }
}

pub struct Group {
    ent: Ent,
    /// 根からの深さ
    depth: u32,
    /// 待っているもの: 走ってよい CPU の組みあわせごとに
    q: Vec<Line>,
    /// いるもの (待っているか、走っている) の重みの和と、重み × (v - base) の和。平均の v は base + sum / load
    load: u64,
    base: u64,
    sum: i64,
    /// cpu.max で止めている
    stop: bool,
}

impl Group {
    const fn new(up: Gid, w: u32, depth: u32) -> Group {
        Group { ent: Ent::new(up, w), depth, q: Vec::new(), load: 0, base: 0, sum: 0, stop: false }
    }

    /// いるものの v の、重みつきの平均 (Linux の avg_vruntime)
    fn vt(&self) -> u64 {
        // (ran が base を平均のところへ寄せるので、割り算はめったにいらない)
        if self.sum.unsigned_abs() < self.load || self.load == 0 { self.base } else { self.base.saturating_add_signed(self.sum / self.load as i64) }
    }

    /// 平均から離れてよいところまで (前は front だけ)
    fn fit(&self, e: &Ent, front: u64) -> u64 {
        let (v, far) = (self.vt(), e.slice * (LAG / 1_000_000) / (SLICE / 1_000_000));
        e.v.clamp(v.saturating_sub(far.min(front)), v + far)
    }

    fn join(&mut self, e: &mut Ent) {
        e.v = self.fit(e, SLICE * SCALE / 1024);
        self.load += e.w as u64;
        self.sum += e.w as i64 * e.v.wrapping_sub(self.base) as i64;
    }

    fn leave(&mut self, e: &Ent) {
        let v = self.vt();
        self.load -= e.w as u64;
        self.sum -= e.w as i64 * e.v.wrapping_sub(self.base) as i64;
        if self.load == 0 {
            (self.base, self.sum) = (v, 0);
        }
    }

    /// e が ns 走った
    fn ran(&mut self, e: &mut Ent, ns: u64) {
        let x = (ns * SCALE) as u128 * e.inv as u128 + e.rem as u128;
        e.rem = x as u32;
        self.advance(e, (x >> 32) as u64);
    }

    fn advance(&mut self, e: &mut Ent, dv: u64) {
        self.sum += e.w as i64 * dv as i64;
        e.v += dv;
        let v = self.fit(e, u64::MAX);
        if v != e.v {
            // 離れすぎて戻した分
            self.sum += e.w as i64 * (v as i64 - e.v as i64);
            e.v = v;
        }
        // base を平均のところへ
        if self.sum.unsigned_abs() >= self.load {
            let k = self.sum / self.load as i64;
            self.base = self.base.saturating_add_signed(k);
            self.sum -= k * self.load as i64;
        }
    }

    /// 待っているものの、走ってよい CPU の和
    fn cpus(&self) -> u64 {
        self.q.iter().filter(|q| !q.near.is_empty()).fold(0, |m, q| m | q.mask)
    }

    fn put(&mut self, at: At, who: Who) {
        let i = self.q.iter().position(|q| q.mask == at.mask).unwrap_or_else(|| {
            let _nobody = crate::heap::as_tag(0);
            // (使わなくなった組みあわせは、たまってきたら捨てる)
            if self.q.len() >= 8 {
                self.q.retain(|q| !q.near.is_empty());
            }
            self.q.push(Line { mask: at.mask, near: Vec::new(), far: BTreeSet::new() });
            self.q.len() - 1
        });
        self.q[i].put((at.key, at.seq, who));
    }

    fn take(&mut self, at: At, who: Who) {
        if let Some(q) = self.q.iter_mut().find(|q| q.mask == at.mask) {
            q.take((at.key, at.seq, who));
        }
    }

    /// cpu で走れる、いちばん前のもの
    fn first(&self, cpu: usize) -> Option<Who> {
        self.q.iter().filter(|q| q.mask >> cpu & 1 != 0).filter_map(|q| q.near.first()).min().map(|e| e.2)
    }
}

/// 根の組
static TOP: Bkl<Group> = Bkl::new(Group::new(ROOT, 1024, 0));
/// 使っていない組
static FREE: Bkl<Vec<Gid>> = Bkl::new(Vec::new());
/// 待っているスレッドの数
static WAITING: AtomicUsize = AtomicUsize::new(0);

fn ent(w: Who) -> &'static mut Ent {
    match w {
        Who::Task(i) => proc::sched_ent(i as usize),
        Who::Group(g) => &mut g.get().ent,
    }
}

/// who から根の手前まで、f で変えて、並びをいまのようすに合わせる
fn climb(mut who: Who, mut f: impl FnMut(&mut Ent, &mut Group)) {
    // (大きなロックを持っているか、ここで見る)
    let _ = TOP.get();
    loop {
        let e = ent(who);
        let up = e.up;
        let g = up.get();
        f(e, g);
        settle(who, e, g);
        if up == ROOT {
            break;
        }
        who = Who::Group(up);
    }
}

/// g の中の who を、いまのようすに合わせて並べなおす (何も変わっていなければ、見るだけ)
fn settle(who: Who, e: &mut Ent, g: &mut Group) {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let mask = match who {
        Who::Task(i) if e.want => proc::sched_cpus(i as usize),
        Who::Group(h) if !h.get().stop => h.get().cpus(),
        _ => 0,
    };
    let here = mask != 0 || e.on > 0;
    if here != e.here {
        if here { g.join(e) } else { g.leave(e) }
        e.here = here;
    }
    // 走っている分は、1 スライスずつ先に払ったものとして
    let key = e.v + e.on as u64 * e.slice;
    if let Some(a) = e.at {
        if (a.key, a.mask) == (key, mask) {
            return;
        }
        g.take(a, who);
        e.at = None;
    }
    if mask != 0 {
        let at = At { key, seq: SEQ.fetch_add(1, Relaxed), mask };
        g.put(at, who);
        e.at = Some(at);
    }
}

/// スレッド i が、待っている (か、待つのをやめた)
fn want(i: usize, on: bool) {
    let e = proc::sched_ent(i);
    if e.want != on {
        e.want = on;
        if on { WAITING.fetch_add(1, Relaxed) } else { WAITING.fetch_sub(1, Relaxed) };
    }
}

/// i の重みを、いまの nice に合わせる
fn weigh(i: usize) -> Who {
    let w = proc::weight(proc::at_slot(i));
    let e = proc::sched_ent(i);
    if e.w != w {
        reweigh(e, w);
    }
    Who::Task(i as u16)
}

/// 重みを変える。平均からのずれは、時間にして同じだけに (Linux の reweight_entity)
fn reweigh(e: &mut Ent, w: u32) {
    let g = e.up.get();
    let v = g.vt();
    if e.here {
        g.leave(e);
    }
    e.v = v.saturating_add_signed(e.v.wrapping_sub(v) as i64 * e.w as i64 / w as i64);
    e.weigh(w);
    if e.here {
        e.v = g.fit(e, u64::MAX);
        g.join(e);
    }
}

// ---- proc.rs から ----

/// スレッド i が走れるようになった
pub fn ready(i: usize) {
    want(i, true);
    climb(weigh(i), |_, _| ());
}

/// cpu で次に走らせるもの (並びから出して、走っているものに)
pub fn pick(cpu: usize) -> Option<usize> {
    let mut g = TOP.get().first(cpu)?;
    let i = loop {
        match g {
            Who::Group(h) => g = h.get().first(cpu)?,
            Who::Task(i) => break i as usize,
        }
    };
    want(i, false);
    climb(g, |e, _| e.on += 1);
    Some(i)
}

/// 走っている i が、ns 使った
pub fn ran(i: usize, ns: u64) {
    climb(weigh(i), |e, g| g.ran(e, ns));
}

/// CPU からおりた i が、さいごに ns 使った。again ならまだ走れる。gave なら sched_yield: 組の中で、1 スライス後ろに
pub fn off(i: usize, ns: u64, again: bool, mut gave: bool) {
    if again {
        want(i, true);
    }
    climb(weigh(i), |e, g| {
        g.ran(e, ns);
        if core::mem::take(&mut gave) {
            g.advance(e, e.slice);
        }
        e.on -= 1;
    });
}

/// i が FIFO / RR になった (rt.rs): 並びから出る。走っていても
pub fn leave(i: usize) {
    want(i, false);
    let on = proc::sched_ent(i).on;
    climb(Who::Task(i as u16), |e, _| e.on -= on);
}

/// 走っている i が、ふつうのものに戻った
pub fn rejoin(i: usize) {
    climb(weigh(i), |e, _| e.on += 1);
}

/// a が b を作った: 同じ組の、平均より前でないところから (作るほど得をしないように)
pub fn forked(a: usize, b: usize) {
    let a = proc::sched_ent(a);
    let mut e = Ent::new(a.up, a.w);
    e.v = a.v.max(a.up.get().vt());
    *proc::sched_ent(b) = e;
}

/// i の走ってよい CPU か、nice が変わった
pub fn moved(i: usize) {
    climb(weigh(i), |_, _| ());
}

/// i を片づける
pub fn forget(i: usize) {
    want(i, false);
    climb(Who::Task(i as u16), |_, _| ());
}

/// cpu で走れるものが待っている
pub fn waiting(cpu: usize) -> bool {
    TOP.get().cpus() >> cpu & 1 != 0
}

/// 待っているものの数と、走ってよい CPU
pub fn queued() -> (usize, u64) {
    (WAITING.load(Relaxed), TOP.get().cpus())
}

/// a と b の組が分かれるところの、それぞれの側 (同じ組の中の 2 つなので、v をくらべられる)
fn split(a: usize, b: usize) -> (Who, Who) {
    let (mut x, mut y) = (Who::Task(a as u16), Who::Task(b as u16));
    loop {
        let (gx, gy) = (ent(x).up, ent(y).up);
        if gx == gy {
            return (x, y);
        }
        let (dx, dy) = (gx.get().depth, gy.get().depth);
        if dx >= dy {
            x = Who::Group(gx);
        }
        if dy >= dx {
            y = Who::Group(gy);
        }
    }
}

/// 走っている a (まだ数えていない ns がある) に、起こされた b が割りこむべきなら、どれだけ前か
pub fn ahead(a: usize, ns: u64, b: usize) -> Option<i64> {
    let (x, y) = split(a, b);
    let (x, y) = (ent(x), ent(y));
    let d = (x.v + span(ns, x.inv)) as i64 - y.v as i64;
    (d > GRAIN).then_some(d)
}

/// c が終わった: 使いすぎた分を、作った p に引きつぐ (短い子を次々に作るものが、使った時間をすてられないように)。組が分かれていれば
/// (子が setsid した、べつの cgroup に入った)、p の組と、その中の p に: 組だけに付けると、p のかわりに同じ組のほかの人が待つ
pub fn done(c: usize, p: usize) {
    let (x, y) = split(c, p);
    let dv = ent(x).v.saturating_sub(ent(y).v);
    if dv == 0 {
        return;
    }
    let ns = dv * ent(y).w as u64 / SCALE;
    let (top, mut above) = (ent(y).up, false);
    climb(Who::Task(p as u16), |e, g| {
        let dv = if above { 0 } else if e.up == top { dv } else { span(ns, e.inv) };
        above |= e.up == top;
        match dv {
            0 => (),
            dv if e.here => g.advance(e, dv),
            dv => e.v += dv,
        }
    });
}

// ---- 組 ----

/// up の中に、重み w の組を作る
pub fn group_new(up: Gid, w: u32) -> Gid {
    let mut g = Group::new(up, w, up.get().depth + 1);
    g.ent.v = up.get().vt();
    match FREE.get().pop() {
        Some(i) => {
            *i.get() = g;
            i
        }
        None => Gid(Box::leak(Box::new(Bkl::new(g)))),
    }
}

/// 空の組を捨てる
pub fn group_free(g: Gid) {
    let x = g.get();
    assert!(!x.ent.here && x.load == 0, "sched: freeing a busy group");
    x.q = Vec::new();
    FREE.get().push(g);
}

/// 組の重み (cpu.weight)
pub fn group_weight(g: Gid, w: u32) {
    reweigh(&mut g.get().ent, w.max(1));
    climb(Who::Group(g), |_, _| ());
}

/// 組を止める・とく (cpu.max)。走っているものは、呼ぶ側がゆずらせる
pub fn group_stop(g: Gid, stop: bool) {
    if g.get().stop != stop {
        g.get().stop = stop;
        climb(Who::Group(g), |_, _| ());
    }
}

/// スレッド i を組 g に。平均からのずれはそのまま
pub fn enter(i: usize, g: Gid) {
    let me = Who::Task(i as u16);
    let e = ent(me);
    if e.up == g {
        return;
    }
    let lag = e.v.wrapping_sub(e.up.get().vt()) as i64;
    let (w, on) = (e.want, e.on);
    want(i, false);
    climb(me, |e, _| e.on -= on);
    e.up = g;
    e.v = g.get().vt().saturating_add_signed(lag);
    want(i, w);
    climb(me, |e, _| e.on += on);
}

// ---- セッションごとの組 (Linux の autogroup) と、人ごとの組 ----

/// /proc/sys/kernel/sched_autogroup_enabled
pub static AUTO: AtomicBool = AtomicBool::new(true);

pub fn set_auto(on: bool) {
    AUTO.store(on, Relaxed);
    proc::regroup_all();
}

/// 人ごとの組: aios がえらんだちがい (user-share)。root でない人のセッションは、みなその人の組の中に入る。1 人が (乗っとられた
/// サービスが) セッションをいくつ作っても、ほかの人と root と cgroup の分は減らない
struct User {
    g: Gid,
    who: u64,
}

/// 人 (ns::payer) → 組
static USERS: Bkl<BTreeMap<u64, Weak<User>>> = Bkl::new(BTreeMap::new());

impl User {
    fn of(who: u64) -> Rc<User> {
        let all = USERS.get();
        all.get(&who).and_then(Weak::upgrade).unwrap_or_else(|| {
            let u = Rc::new(User { g: group_new(ROOT, 1024), who });
            all.insert(who, Rc::downgrade(&u));
            u
        })
    }
}

impl Drop for User {
    fn drop(&mut self) {
        USERS.get().remove(&self.who);
        group_free(self.g);
    }
}

/// setsid のたびに作り、fork で受けつぐ。cpu の入れものにいないスレッドは、この組に入る
pub struct Auto {
    pub g: Gid,
    /// /proc/PID/autogroup の番号 (はじめのセッションは 0) と nice
    pub id: u64,
    pub nice: Cell<i8>,
    /// セッションの中の、だれの分か (su や sudo のあとは、同じセッションに 2 人いる)
    who: u64,
    _user: Option<Rc<User>>,
}

/// (番号, 人) → セッションの組
static AUTOS: Bkl<BTreeMap<(u64, u64), Weak<Auto>>> = Bkl::new(BTreeMap::new());

impl Auto {
    /// スレッド i の、新しいセッションの組
    pub fn new(i: usize, who: u64) -> Rc<Auto> {
        static ID: AtomicU64 = AtomicU64::new(0);
        Auto::of(i, ID.fetch_add(1, Relaxed) + 1, 0, who)
    }

    /// セッション id の中の、who の組 (なければ作る。スレッド i のいまの組の使いすぎは引きつぐ)
    fn of(i: usize, id: u64, nice: i8, who: u64) -> Rc<Auto> {
        let all = AUTOS.get();
        if let Some(a) = all.get(&(id, who)).and_then(Weak::upgrade) {
            return a;
        }
        let _nobody = crate::heap::as_tag(0);
        let user = (who != 0).then(|| User::of(who));
        let up = user.as_ref().map_or(ROOT, |u| u.g);
        let g = group_new(up, nice_weight(nice));
        let mut now = proc::sched_ent(i);
        while now.up != up && now.up != ROOT {
            now = &mut now.up.get().ent;
        }
        if now.up == up {
            g.get().ent.v = g.get().ent.v.max(now.v);
        }
        let a = Rc::new(Auto { g, id, nice: Cell::new(nice), who, _user: user });
        all.insert((id, who), Rc::downgrade(&a));
        a
    }

    /// スレッド i の組 auto を、いまの人 who のものに (setuid、ユーザーの namespace)。変わったら前のものを返す (i を移してから落とす)
    pub fn fit(i: usize, auto: &mut Option<Rc<Auto>>, who: u64) -> Option<Rc<Auto>> {
        let (id, nice, was) = auto.as_ref().map_or((0, 0, 0), |a| (a.id, a.nice.get(), a.who));
        if was == who {
            return None;
        }
        core::mem::replace(auto, (id != 0 || who != 0).then(|| Auto::of(i, id, nice, who)))
    }

    pub fn set_nice(&self, nice: i8) {
        for a in AUTOS.get().range((self.id, 0)..=(self.id, u64::MAX)).filter_map(|(_, a)| a.upgrade()) {
            a.nice.set(nice);
            group_weight(a.g, nice_weight(nice));
        }
    }
}

fn nice_weight(nice: i8) -> u32 {
    proc::NICE_WEIGHT[(nice + 20) as usize]
}

impl Drop for Auto {
    fn drop(&mut self) {
        AUTOS.get().remove(&(self.id, self.who));
        group_free(self.g);
    }
}
