// epoll と eventfd (tokio / mio がこれで待つ)
//
// epoll は登録された fd の OpenFile を弱い参照で持つ。パイプ、eventfd、AF_UNIX と inet のソケット (FileOps::poll_fixed) は
// Linux の ep_poll_callback と同じ形: 変わったと知らされた (proc::poll_wake) ものだけを ready list に入れ、epoll_wait はそこだけを
// 見る。だまっているつながりが 1 万本あっても、かかる時間は変わらない。ほかのもの (Watch のないもの: slow) は、待つたびに
// readiness を見て回る。
// EPOLLET は「前に知らせたときから新しく立ったビットがあるか、ファイルの世代 (書かれた回数など) が進んだとき」に知らせる。
// eventfd は書くたびに新しいイベントになる (mio の Waker はこれを当てにしている)。
// ファイルシステムに聞くもの (FUSE の POLL: Inode::polls) だけは Linux の ready list のとおり: 入れたとき・変えたときと、
// サーバーに起こされたときに聞き、知らせることがあったもの (EPOLLET でなければ) だけを次の待ちでまた聞く。
use crate::file::{self, FileRef, Kind};
use crate::heap::Bag;
use crate::proc;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::rc::{Rc, Weak};
use alloc::vec::Vec;
use crate::cell::{Bkl, RefCell};
use core::cell::Cell;

const EFAULT: i64 = 14;
const EEXIST: i64 = 17;
const ENOENT: i64 = 2;
const EPERM: i64 = 1;
const EAGAIN: i64 = 11;
const ELOOP: i64 = 40;

const EPOLLIN: u32 = 0x001;
const EPOLLPRI: u32 = 0x002;
const EPOLLOUT: u32 = 0x004;
const EPOLLERR: u32 = 0x008;
const EPOLLHUP: u32 = 0x010;
const EPOLLRDNORM: u32 = 0x040;
const EPOLLWRNORM: u32 = 0x100;
const EPOLLRDHUP: u32 = 0x2000;
const EPOLLEXCLUSIVE: u32 = 1 << 28;
const EPOLLWAKEUP: u32 = 1 << 29;
const EPOLLONESHOT: u32 = 1 << 30;
const EPOLLET: u32 = 1 << 31;
/// EPOLLEXCLUSIVE といっしょに使える印 (Linux の EPOLLEXCLUSIVE_OK_BITS)
const EXCLUSIVE_OK: u32 = EPOLLIN | EPOLLOUT | EPOLLERR | EPOLLHUP | EPOLLWAKEUP | EPOLLET | EPOLLEXCLUSIVE;
/// 待つできごとでない印 (Linux の EP_PRIVATE_BITS。ONESHOT で知らせたら、これだけ残す)
const EP_PRIVATE: u32 = EPOLLWAKEUP | EPOLLONESHOT | EPOLLET | EPOLLEXCLUSIVE;

const EPOLL_CTL_ADD: u64 = 1;
const EPOLL_CTL_DEL: u64 = 2;
const EPOLL_CTL_MOD: u64 = 3;

/// struct epoll_event (u32 の events と u64 の data。すき間は CPU の種類でちがう)
use crate::arch::abi::{EPOLL_EVENT_DATA as EVENT_DATA, EPOLL_EVENT_SIZE as EVENT_SIZE};

struct Entry {
    file: Weak<RefCell<file::OpenFile>>,
    /// 待つできごと (EPOLLERR と EPOLLHUP はいつも。Linux の ep_insert / ep_modify)
    events: u32,
    data: u64,
    /// EPOLLET 用: 前に知らせたビットと世代
    last: u32,
    last_gen: u64,
    /// ファイルシステムに聞くもの (FUSE)
    fs: Option<FsEntry>,
    /// ready list (Linux の rdllist: Epoll::ready) の中の順 (0 はいない)
    rd: u64,
    /// 変わったら知らされるもの (None なら、待つたびに見る: Epoll::slow)
    watch: Option<Watch>,
}

/// epoll の、知らされたものの列。列にあるあいだは眠らない (collect が空にする)
#[derive(Default)]
struct Hot {
    /// (知らされた順の数、だれが)
    list: RefCell<Vec<(u64, Rc<Sub>)>>,
    /// この epoll を poll で見張る人か、poll の印でも眠る人 (slow がある) がいた。もどさない
    polled: Cell<bool>,
    /// epoll_wait で眠っているスレッドの数
    waiters: Cell<u32>,
}

impl Hot {
    /// 眠る channel と poll の印
    fn key(&self) -> usize {
        self as *const Hot as usize
    }

    /// 知らせることができた: epoll_wait で眠るものを 1 つ (Linux の wake_up(&ep->wq)。のこりがあれば、起きたものが次を
    /// 起こす: pwait) と、poll で見張るものを起こす。だれか起きたか
    fn wake(&self) -> bool {
        let one = self.wake_next();
        self.polled.get() && proc::poll_wake(self.key()) || one
    }

    fn wake_next(&self) -> bool {
        self.waiters.get() != 0 && proc::wakeup_one(self.key())
    }

    /// 待ちかたが変わる (待つたびに見るものが、ふえたかへった): みな起こして、眠りなおさせる
    fn wake_all(&self) {
        proc::wakeup(self.key());
        self.wake();
    }
}

/// 見張り (Linux の struct epitem の、相手の待ち行列につなぐところ)
struct Sub {
    hot: Rc<Hot>,
    fd: i32,
    /// 待つできごとがある (ONESHOT で止められていない)
    on: Cell<bool>,
    /// EPOLLEXCLUSIVE なら、待つできごと (読み、書き。どちらもなければ EPOLLERR)。0 は、いつも起こすもの
    only: u32,
    /// 同じ印の見張りの中の順: EPOLLEXCLUSIVE は、ほかのもののあとに、入れた順で (Linux の add_wait_queue_exclusive)
    order: usize,
    /// hot.list にいる
    queued: Cell<bool>,
    /// Epoll::check: 知らせなしで変わっているのをはじめに見た時刻 (0 はない)
    #[cfg(aios_yield)]
    missed: Cell<u64>,
}

/// 見張りの表: (poll の印、Sub::order) → Sub
static WATCH: Bkl<BTreeMap<(usize, usize), Rc<Sub>>> = Bkl::new(BTreeMap::new());

/// 相手の印につないだ見張り。落とすと外れる
struct Watch {
    sub: Rc<Sub>,
    /// つないだ印 (0 はなし。いちばん多い AF_UNIX で、自分と相手の 2 つ)
    keys: [usize; 2],
}

impl Watch {
    /// f が、変わったら必ず知らせるものなら見張る
    fn new(hot: &Rc<Hot>, fd: i32, f: &FileRef, events: u32) -> Option<Watch> {
        static ORDER: Bkl<usize> = Bkl::new(0);
        let keys = keys_of(f)?;
        let only = match events & (EPOLLIN | EPOLLOUT) {
            _ if events & EPOLLEXCLUSIVE == 0 => 0,
            0 => EPOLLERR,
            e => e,
        };
        *ORDER.get() += 1;
        let order = *ORDER.get() | if only != 0 { 1 << (usize::BITS - 1) } else { 0 };
        let sub = Rc::new(Sub { hot: hot.clone(), fd, on: Cell::new(true), only, order, queued: Cell::new(false), #[cfg(aios_yield)] missed: Cell::new(0) });
        let mut w = Watch { sub, keys: [0; 2] };
        w.follow(keys);
        Some(w)
    }

    /// 印が変わっていれば、つなぎなおす
    fn follow(&mut self, keys: [usize; 2]) {
        if keys == self.keys {
            return;
        }
        let me = self.sub.order;
        for k in self.keys.into_iter().filter(|&k| k != 0) {
            WATCH.get().remove(&(k, me));
        }
        for k in keys.into_iter().filter(|&k| k != 0) {
            WATCH.get().insert((k, me), self.sub.clone());
        }
        self.keys = keys;
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.sub.on.set(false);
        self.follow([0; 2]);
    }
}

/// 変わったら必ず知らせるもの (poll_fixed) の印
fn keys_of(f: &FileRef) -> Option<[usize; 2]> {
    let f = f.borrow();
    if !f.poll_fixed() {
        return None;
    }
    let v = f.poll_keys()?;
    let at = |i: usize| v.get(i).copied().unwrap_or(0);
    (v.len() <= 2).then(|| [at(0), at(1)])
}

/// f が、chan で眠る人のいる epoll なら、見張っている fd (調べもの用: /proc/ai の threads)
pub fn watched_by(f: &file::OpenFile, chan: usize) -> Option<Vec<i32>> {
    let ep = f.kind.ops::<EpollFile>()?;
    let b = ep.0.try_borrow().ok()?;
    (b.hot.key() == chan).then(|| b.entries.keys().copied().collect())
}

/// key のものが変わった (proc::poll_wake から。n はその順の数): 見張っている epoll の列に入れて、待つ人を起こす。EPOLLEXCLUSIVE の
/// ものは、眠っていた人が起きたら、そこまで (Linux の __wake_up_common)。あとのものは知らないまま。どのできごとが起きたかは
/// ここでは分からないので、読みを待つものと書きを待つものを、それぞれ 1 つ
pub fn rang(key: usize, n: u64) {
    let (mut from, mut woke) = (0, 0);
    while let Some((&(_, at), s)) = WATCH.get().range((key, from)..=(key, usize::MAX)).next() {
        from = at + 1;
        if !s.on.get() || s.only != 0 && s.only & !woke == 0 {
            continue;
        }
        let s = s.clone();
        if !s.queued.replace(true) {
            s.hot.list.borrow_mut().push((n, s.clone()));
        }
        if s.hot.wake() {
            woke |= s.only;
        }
    }
}

/// ファイルシステムに聞くもの (Inode::polls) の登録: Linux の ready list にいるか (rdllink)、聞いたビット、起こされた回数
struct FsEntry {
    ino: alloc::rc::Weak<dyn crate::vfs::Inode>,
    _waiter: crate::vfs::PollWaiter,
    ready: bool,
    mask: u32,
    wakes: u64,
}

impl FsEntry {
    fn new(ino: &crate::vfs::InodeRef) -> Self {
        let wakes = ino.poll_wakes().map_or(0, |w| w.1);
        FsEntry { ino: Rc::downgrade(ino), _waiter: crate::vfs::PollWaiter::new(ino), ready: false, mask: 0, wakes }
    }
}

#[derive(Default)]
pub struct Epoll {
    /// fd 番号 → 登録
    entries: BTreeMap<i32, Entry>,
    /// 登録がこの数になったら、閉じて落ちたものを片づける
    sweep: usize,
    /// ready list: Entry::rd → fd
    ready: BTreeMap<u64, i32>,
    /// 待つたびに見るもの (Entry::watch のないもの)
    slow: BTreeSet<i32>,
    hot: Rc<Hot>,
    /// この epoll を入れた epoll (上へたどる深さのため。もう入れていないもの、消えたものもまじる: 見るときに確かめる)
    parents: alloc::vec::Vec<Weak<RefCell<Epoll>>>,
    /// busy poll の決まり (EPIOCSPARAMS: busy_poll_usecs、busy_poll_budget、prefer_busy_poll。aios は覚えて返すだけ)
    params: (u32, u16, u8),
    /// ready list の順の数 (Entry::rd)
    seq: u64,
    /// 作った人の、登録の数 (fs.epoll.max_user_watches)
    count: crate::ns::Count,
}

/// epoll の入れ子の深さの上限 (Linux の EP_MAX_NESTS)
const MAX_NESTS: usize = 4;

/// f が epoll ならその中身
fn epoll_in(f: &FileRef) -> Option<EpollRef> {
    f.borrow().kind.ops::<EpollFile>().map(|e| e.0.clone())
}

/// to から下へ epoll がいくつ重なっているか (Linux の ep_loop_check_proc)。into (入れる先) にもどれば輪、深すぎても
/// MAX_NESTS + 1
fn depth_down(to: &EpollRef, into: &EpollRef, depth: usize) -> usize {
    let Ok(t) = to.try_borrow() else { return MAX_NESTS + 1 };
    let mut r = 0;
    for e in t.entries.values() {
        let Some(c) = e.file.upgrade().and_then(|f| epoll_in(&f)) else { continue };
        r = if Rc::ptr_eq(&c, into) || depth > MAX_NESTS { MAX_NESTS + 1 } else { r.max(depth_down(&c, into, depth + 1) + 1) };
        if r > MAX_NESTS {
            break;
        }
    }
    r
}

/// ep の上に epoll がいくつ重なっているか (Linux の ep_get_upwards_depth_proc。いまも ep を入れているものだけ)
fn depth_up(ep: &EpollRef, depth: usize) -> usize {
    if depth > MAX_NESTS {
        return MAX_NESTS + 1;
    }
    let parents: alloc::vec::Vec<EpollRef> = {
        let mut b = ep.borrow_mut();
        b.parents.retain(|w| w.strong_count() > 0);
        b.parents.iter().filter_map(|w| w.upgrade()).collect()
    };
    let mut r = 0;
    for p in parents {
        let holds = p.try_borrow().is_ok_and(|pb| pb.entries.values().any(|e| e.file.upgrade().and_then(|f| epoll_in(&f)).is_some_and(|c| Rc::ptr_eq(&c, ep))));
        if holds {
            r = r.max(depth_up(&p, depth + 1) + 1);
        }
    }
    r
}

pub type EpollRef = Rc<RefCell<Epoll>>;

impl Drop for Epoll {
    fn drop(&mut self) {
        // (列の Sub は Hot を持っている)
        self.hot.list.borrow_mut().clear();
    }
}

impl Epoll {
    /// poll で待つときの印: この epoll と、待つたびに見るもの。わからないものがあれば None
    fn keys(&self) -> Option<Vec<usize>> {
        self.hot.polled.set(true);
        let mut v = alloc::vec![self.hot.key()];
        for fd in &self.slow {
            let Some(f) = self.entries.get(fd).and_then(|e| e.file.upgrade()) else { continue };
            v.extend(f.borrow().poll_keys()?);
        }
        Some(v)
    }

    /// fd を ready list の終わりへ
    fn link(&mut self, fd: i32) {
        let Some(e) = self.entries.get_mut(&fd) else { return };
        self.ready.remove(&e.rd);
        self.seq += 1;
        e.rd = self.seq;
        self.ready.insert(e.rd, fd);
    }

    fn unlink(&mut self, fd: i32) {
        if let Some(e) = self.entries.get_mut(&fd) {
            self.ready.remove(&core::mem::take(&mut e.rd));
        }
    }

    fn remove(&mut self, fd: i32) -> Option<Entry> {
        self.slow.remove(&fd);
        let e = self.entries.remove(&fd)?;
        self.count.put(self.entries.len() as u32);
        self.ready.remove(&e.rd);
        Some(e)
    }

    /// 閉じて落ちたものを片づける (知らされたときには、そのときに片づくので、だまって落ちたもの)
    fn sweep(&mut self) {
        if self.entries.len() >= self.sweep.max(64) {
            self.sweep_now();
        }
    }

    fn sweep_now(&mut self) {
        let gone: Vec<i32> = self.entries.iter().filter(|(_, e)| e.file.strong_count() == 0).map(|(&fd, _)| fd).collect();
        gone.into_iter().for_each(|fd| drop(self.remove(fd)));
        self.sweep = self.entries.len() * 2;
    }
}

impl Entry {
    /// (知らせるビット、いまのビット、世代)
    fn look(&self, f: &FileRef) -> (u32, u32, u64) {
        // ファイルシステムに聞くもの: 前に聞いたビットで
        if let Some(fs) = &self.fs {
            return (fs.mask & self.events, 0, 0);
        }
        let now = mask_of(f);
        let g = f.borrow().event_gen();
        let mut ready = now & self.events;
        if self.events & EPOLLET != 0 && g == self.last_gen {
            ready &= !self.last;
        }
        (ready, now, g)
    }

    /// 待つできごとがある (Linux の ep_poll_callback は、ONESHOT で止められているものを list に入れない)
    fn on(&self) -> bool {
        self.events & !EP_PRIVATE != 0
    }
}

/// 今の状態を epoll のビットで
fn mask_of(f: &FileRef) -> u32 {
    if let Some(m) = f.borrow().poll_mask() {
        return m;
    }
    let (r, w, hup) = f.borrow().readiness();
    let mut m = 0;
    if r {
        m |= EPOLLIN | EPOLLRDNORM;
    }
    if w {
        m |= EPOLLOUT | EPOLLWRNORM;
    }
    if hup {
        m |= EPOLLHUP | EPOLLRDHUP;
    }
    m
}

/// ready list を見るところ: from から end まで (そのあとに入ったもの、終わりへ動かしたものは見ない)
struct Pass {
    from: u64,
    end: u64,
}

/// 1 度に見て渡す数。これだけごとに、大きなロックをゆずるか見る (proc::give_way)
const BATCH: usize = 256;

impl Epoll {
    /// 知らせることのある (events, data) を Linux の ready list (rdllist) の順で集める。consume なら Linux の ep_send_events と
    /// 同じに list を動かす: EPOLLET と ONESHOT のものは知らせたら外し、ほかは終わりへ。知らせることのなかったものは外す。
    /// max で見なかったものは前のまま (つづきは、返す Pass で walk)。EPOLLET と ONESHOT の状態も進める。
    /// 空で返すのは、知らされたもの (Hot) がみな済んだときだけ (見ているあいだに知らされることもある): 呼ぶほうは、あいだに
    /// 大きなロックを放さずに眠れば、知らせを落とさない
    fn collect(&mut self, max: usize, consume: bool) -> (Bag<(u32, u64)>, Pass) {
        crate::smp::drain_wakes();
        loop {
            self.enter();
            let mut pass = Pass { from: 0, end: self.seq };
            let out = self.walk(&mut pass, max, consume);
            #[cfg(aios_yield)]
            if consume {
                self.check();
            }
            if !out.is_empty() || self.hot.list.borrow().is_empty() {
                return (out, pass);
            }
        }
    }

    /// 知らされたもののはじめの most こを、起こされた順で fresh へ
    fn heard(&mut self, most: usize, fresh: &mut BTreeSet<(u64, i32)>) {
        let rung: Vec<_> = {
            let mut l = self.hot.list.borrow_mut();
            let n = l.len().min(most);
            l.drain(..n).collect()
        };
        for (at, s) in rung {
            s.queued.set(false);
            // (外したあとの、または同じ番号の前のもの)
            let Some(e) = self.entries.get_mut(&s.fd) else { continue };
            let Some(w) = e.watch.as_mut().filter(|w| Rc::ptr_eq(&w.sub, &s)) else { continue };
            let Some(f) = e.file.upgrade() else {
                self.remove(s.fd);
                continue;
            };
            if let Some(k) = keys_of(&f) {
                w.follow(k);
            }
            if e.rd == 0 && e.on() {
                fresh.insert((at, s.fd));
            }
        }
    }

    /// 知らされたものと、待つたびに見るもののうち知らせることのあるものを、起こされた順で ready list の終わりへ
    fn enter(&mut self) {
        let mut fresh = BTreeSet::new();
        self.heard(usize::MAX, &mut fresh);
        for fd in self.slow.clone() {
            let Some(e) = self.entries.get_mut(&fd) else { continue };
            let Some(f) = e.file.upgrade() else {
                self.remove(fd);
                continue;
            };
            if !e.on() || e.fs.as_ref().is_some_and(|fs| !fs.ready) {
                self.unlink(fd);
            } else if e.rd == 0 && (e.fs.is_some() || e.look(&f).0 != 0) {
                let keys = if e.fs.is_some() { None } else { f.borrow().poll_keys() };
                fresh.insert((keys.map_or(u64::MAX, |k| k.iter().map(|&k| proc::poll_woken_at(k)).max().unwrap_or(0)), fd));
            }
        }
        fresh.into_iter().for_each(|(_, fd)| self.link(fd));
    }

    /// ready list を pass のところから、max 個になるまで
    fn walk(&mut self, pass: &mut Pass, max: usize, consume: bool) -> Bag<(u32, u64)> {
        let mut out = Bag::new();
        while out.len() < max && pass.from <= pass.end {
            let Some((&rd, &fd)) = self.ready.range(pass.from..=pass.end).next() else { break };
            pass.from = rd + 1;
            let Some(e) = self.entries.get_mut(&fd) else { continue };
            let Some(f) = e.file.upgrade() else {
                self.remove(fd);
                continue;
            };
            let (ready, now, g) = if e.on() { e.look(&f) } else { (0, 0, 0) };
            if ready != 0 {
                out.push((ready, e.data));
            }
            if !consume {
                if ready == 0 {
                    self.unlink(fd);
                }
                continue;
            }
            if e.fs.is_none() {
                (e.last, e.last_gen) = (now, g);
            }
            if ready != 0 {
                f.borrow().poll_shown();
            }
            if ready != 0 && e.events & (EPOLLET | EPOLLONESHOT) == 0 {
                self.link(fd);
                continue;
            }
            if let Some(fs) = &mut e.fs {
                fs.ready = false;
            }
            if ready != 0 && e.events & EPOLLONESHOT != 0 {
                e.events &= EP_PRIVATE;
                e.watch.iter().for_each(|w| w.sub.on.set(false));
            }
            self.unlink(fd);
        }
        out
    }

    /// 試し用のカーネル: 知らせなしで変わっていて、10 ms たってもそのままのもの (あれば、poll_fixed のものが poll_wake を
    /// 忘れている。大きなロックなしの読み書きは、変えてから知らせるまでに少しすきまがある)
    #[cfg(aios_yield)]
    fn check(&self) {
        let t = crate::timer::uptime_ns();
        for (fd, e) in &self.entries {
            let (Some(w), Some(f)) = (&e.watch, e.file.upgrade()) else { continue };
            // (EPOLLEXCLUSIVE は、ほかの人が起きれば知らされない)
            if e.rd != 0 || !e.on() || w.sub.only != 0 {
                continue;
            }
            let ready = e.look(&f).0;
            if ready == 0 || w.sub.queued.get() {
                w.sub.missed.set(0);
            } else if w.sub.missed.get() == 0 {
                w.sub.missed.set(t);
            } else if t - w.sub.missed.get() > 10_000_000 {
                w.sub.missed.set(0);
                let me = proc::current();
                println!("epoll: MISSED pid {} fd {} {} ready {:#x} events {:#x}", me.pid, fd, f.borrow().describe(), ready, e.events);
            }
        }
    }

    /// 調べるための様子: 登録ごとに fd、見張るビット、いまのビット、前に知らせたビットと世代
    pub fn debug(&self) -> alloc::string::String {
        let mut s = alloc::string::String::new();
        for (fd, e) in &self.entries {
            let Some(f) = e.file.upgrade() else { continue };
            let now = mask_of(&f);
            let g = f.borrow().event_gen();
            s.push_str(&alloc::format!(" [{} ev={:#x} now={:#x} last={:#x} gen={}/{}]", fd, e.events, now, e.last, g, e.last_gen));
        }
        s
    }

    /// epoll の fd の poll (入れ子の epoll も)。ファイルシステムに聞くものは、前に聞いたビットで (Linux は ready list の
    /// ものに聞きなおす)
    pub fn readable(&mut self) -> bool {
        !self.collect(1, false).0.is_empty()
    }

    /// ファイルシステムに聞くもので、前に聞いてから起こされたものがある (Linux の ep_poll_callback で ready list に)
    fn woken(&self) -> bool {
        self.slow.iter().filter_map(|fd| self.entries.get(fd)).any(|e| e.fs.as_ref().is_some_and(|fs| fs.ino.upgrade().and_then(|i| i.poll_wakes()).is_some_and(|w| w.1 != fs.wakes)))
    }
}

/// ファイルシステムに聞くもの (FUSE) のうち、ready list にいるもの (と起こされたもの) に聞く。聞くと眠るので、epoll も
/// ファイルも借りずに。止められた ONESHOT は聞かない
fn ask_fs(ep: &EpollRef) {
    let todo: alloc::vec::Vec<(i32, crate::vfs::InodeRef, u32)> = {
        let b = &mut *ep.borrow_mut();
        let entries = &mut b.entries;
        b.slow
            .iter()
            .filter_map(|&fd| {
                let e = entries.get_mut(&fd)?;
                let events = e.events;
                let on = events & !EP_PRIVATE != 0;
                let fs = e.fs.as_mut()?;
                let ino = fs.ino.upgrade()?;
                let w = ino.poll_wakes().map_or(0, |w| w.1);
                if w != fs.wakes {
                    fs.wakes = w;
                    fs.ready |= on;
                }
                (fs.ready && on).then_some((fd, ino, events))
            })
            .collect()
    };
    for (fd, ino, events) in todo {
        let m = ino.poll(events);
        set_fs_mask(ep, fd, &ino, m, false);
    }
}

/// 聞いたビットをしまう (登録がまだ同じファイルなら)。insert なら、知らせることがあれば ready list に (EPOLL_CTL_ADD と
/// MOD: Linux の ep_insert と ep_modify。なくても外さない)
fn set_fs_mask(ep: &EpollRef, fd: i32, ino: &crate::vfs::InodeRef, m: u32, insert: bool) {
    let mut b = ep.borrow_mut();
    let b = &mut *b;
    let Some(e) = b.entries.get_mut(&fd) else { return };
    let want = e.events;
    let Some(fs) = e.fs.as_mut().filter(|fs| fs.ino.upgrade().is_some_and(|i| Rc::ptr_eq(&i, ino))) else { return };
    fs.mask = m;
    if insert && m & want != 0 {
        fs.ready = true;
        if e.rd == 0 {
            b.link(fd);
        }
    }
}

/// kcmp の KCMP_EPOLL_TFD: epoll の f に fd 番号 tfd で入れたファイル (toff 番目: aios は fd ごとに 1 つなので 0 だけ)。
/// epoll でなければ EINVAL、なければ ENOENT (Linux の get_epoll_tfile_raw_ptr)
pub fn target_of(f: &file::FileRef, tfd: u32, toff: u32) -> Result<file::FileRef, i64> {
    const ENOENT: i64 = 2;
    let ep = f.borrow().kind.ops::<EpollFile>().ok_or_else(|| crate::why::inval())?;
    let ep = ep.0.borrow();
    let e = ep.entries.get(&(tfd as i32)).filter(|_| toff == 0).ok_or(-ENOENT)?;
    e.file.upgrade().ok_or(-ENOENT)
}

pub fn create1(flags: u64) -> Result<i64, i64> {
    const EPOLL_CLOEXEC: u64 = 0o2000000;
    if flags & !EPOLL_CLOEXEC != 0 {
        return Err(crate::why::inval());
    }
    let mut ep = Epoll::default();
    ep.count = crate::ns::Count::of(crate::cred::current(), crate::ns::EPOLL);
    let f = file::new(Kind::Ops(Rc::new(EpollFile(Rc::new(RefCell::new(ep))))), file::O_RDWR);
    let fd = proc::current().files().add(f, flags & EPOLL_CLOEXEC != 0, 0)?;
    Ok(fd as i64)
}

/// epoll に入れられるか (Linux の f_op->poll があるもの)。ディレクトリ、ext4 や tmpfs のふつうのファイル、/dev/null と
/// /dev/zero、ブロックデバイス、landlock の決まりの束はない。/proc と /sys のファイルはある (いつも読める)
fn pollable(f: &file::OpenFile) -> bool {
    const PROC_MAGIC: u64 = 0x9fa0;
    const SYSFS_MAGIC: u64 = 0x6265_6572;
    match &f.kind {
        Kind::Inode(ino, _) => {
            if ino.meta().is_dir() {
                return false;
            }
            // ファイルシステムに聞くもの (FUSE のふつうのファイル: Linux の fuse_file_poll)。FUSE のほか (O_PATH ...) は
            // statfs を聞かない (サーバーに STATFS が行く)
            if ino.polls() || ino.sleeps() {
                return ino.polls();
            }
            // 知らせのあるもの (cgroup のファイル: Linux の kernfs_fop_poll)
            if ino.poll_event().is_some() || ino.tap().is_some() {
                return true;
            }
            let magic = u64::from_le_bytes(ino.statfs()[0..8].try_into().unwrap());
            magic == PROC_MAGIC || magic == SYSFS_MAGIC
        }
        Kind::Null | Kind::Zero | Kind::Landlock(_) => false,
        Kind::Ops(o) => o.pollable(),
        _ => true,
    }
}

/// epoll_ctl: Linux の順 (DEL のほかは event を写す (EFAULT)、epoll の fd と相手の fd (EBADF)、poll のできない相手
/// (EPERM)、自分を入れるか epoll でない (EINVAL)、EPOLLEXCLUSIVE、入れ子、op)
pub fn ctl(epfd: i64, op: u64, fd: i64, ev: usize) -> Result<i64, i64> {
    let (events, data) = if op == EPOLL_CTL_DEL {
        (0, 0)
    } else {
        let mut b = [0u8; EVENT_SIZE];
        proc::current().pt().copy_in(&mut b, ev).ok_or(-EFAULT)?;
        (u32::from_le_bytes(b[0..4].try_into().unwrap()), u64::from_le_bytes(b[EVENT_DATA..EVENT_DATA + 8].try_into().unwrap()))
    };
    let epf = file::fget(epfd as u64)?;
    let target = file::fget(fd as u64)?;
    // poll のできないもの (ふつうのファイルやディレクトリ、/dev/null など) は EPERM (Linux の file_can_poll。前の aios は
    // 入れて、いつも読める・書けると答えていた)
    if !pollable(&target.borrow()) {
        return Err(-EPERM);
    }
    // 自分を入れるのは EINVAL (Linux の do_epoll_ctl の f.file == tf.file。輪になる入れ子は ep_loop_check の ELOOP)
    let ep = epoll_in(&epf).ok_or_else(crate::why::inval)?;
    let target_ep = target.borrow().kind.ops::<EpollFile>().map(|e| e.0.clone());
    if target_ep.as_ref().is_some_and(|e| Rc::ptr_eq(e, &ep)) {
        return Err(crate::why::inval());
    }
    // EPOLLEXCLUSIVE (Linux の do_epoll_ctl): 入れるときだけ (MOD は EINVAL)。epoll は入れられず (入れ子の exclusive は
    // ない)、いっしょに使えるのは EXCLUSIVE_OK の印だけ
    if op != EPOLL_CTL_DEL && events & EPOLLEXCLUSIVE != 0 && (op == EPOLL_CTL_MOD || target_ep.is_some() || events & !EXCLUSIVE_OK != 0) {
        return Err(crate::why::inval());
    }
    // epoll を入れるときは輪と深さを見る (Linux の ep_loop_check: 下へも上へも、あわせて MAX_NESTS まで。こえれば ELOOP)。
    // aios の epoll は待つたびに中を見て回るので、輪があると同じ epoll を二重に借りて止まり、深いと見て回るのが深くなる
    if op == EPOLL_CTL_ADD
        && let Some(t) = &target_ep
    {
        let down = depth_down(t, &ep, 0);
        if down > MAX_NESTS || down + 1 + depth_up(&ep, 0) > MAX_NESTS {
            return Err(-ELOOP);
        }
    }
    // 入れるときと変えるときは、待つできごとに EPOLLERR と EPOLLHUP を足し、いま知らせることがあれば ready list の
    // 終わりへ (Linux の ep_insert / ep_modify の ep_item_poll。ファイルシステムに聞くものは下で聞く)
    let events = events | EPOLLERR | EPOLLHUP;
    let ready_now = op != EPOLL_CTL_DEL && target.borrow().fs_poll().is_none() && mask_of(&target) & events != 0;
    let ep_rc = ep.clone();
    let mut ep = ep.borrow_mut();
    let fd = fd as i32;
    // 同じ番号に別のファイルが入っていたら、古い登録は消えたものとみなす
    let was_slow = ep.slow.contains(&fd);
    let stale = ep.entries.get(&fd).is_some_and(|e| !e.file.upgrade().is_some_and(|f| Rc::ptr_eq(&f, &target)));
    if stale {
        ep.remove(fd);
    }
    match op {
        EPOLL_CTL_ADD => {
            if ep.entries.contains_key(&fd) {
                return Err(-EEXIST);
            }
            ep.sweep();
            let more = ep.entries.len() as u32 + 1;
            if ep.count.resize(more).is_err() {
                ep.sweep_now();
                let more = ep.entries.len() as u32 + 1;
                ep.count.resize(more)?;
            }
            file::mark_epolled(&target);
            // epoll は開いたファイルを弱い参照で見る (閉じて落ちたら登録も消える): 棚にしまうと落ちないので、しまわない
            file::no_reuse(&target);
            let fs = target.borrow().fs_poll().map(|i| FsEntry::new(&i));
            let watch = Watch::new(&ep.hot, fd, &target, events);
            if watch.is_none() {
                ep.slow.insert(fd);
            }
            ep.entries.insert(fd, Entry { file: Rc::downgrade(&target), events, data, last: 0, last_gen: target.borrow().event_gen().wrapping_sub(1), fs, rd: 0, watch });
            if ready_now {
                ep.link(fd);
            }
            if let Some(t) = &target_ep {
                t.borrow_mut().parents.push(Rc::downgrade(&ep_rc));
            }
        }
        EPOLL_CTL_MOD => {
            let e = ep.entries.get_mut(&fd).ok_or(-ENOENT)?;
            // EPOLLEXCLUSIVE で入れたものは変えられない (Linux も EINVAL のまま)
            if e.events & EPOLLEXCLUSIVE != 0 {
                return Err(crate::why::inval());
            }
            e.events = events;
            e.data = data;
            e.last = 0;
            e.last_gen = target.borrow().event_gen().wrapping_sub(1);
            e.watch.iter().for_each(|w| w.sub.on.set(events & !EP_PRIVATE != 0));
            if ready_now && e.rd == 0 {
                ep.link(fd);
            }
        }
        EPOLL_CTL_DEL => {
            ep.remove(fd).ok_or(-ENOENT)?;
        }
        _ => return Err(crate::why::inval()),
    }
    let slow = was_slow || ep.slow.contains(&fd);
    drop(ep);
    // ファイルシステムに聞くもの (FUSE) は、入れたときと変えたときに聞く (Linux の ep_insert と ep_modify の ep_item_poll。
    // 眠るので、借りずに)
    let fsi = if op != EPOLL_CTL_DEL { target.borrow().fs_poll() } else { None };
    if let Some(ino) = fsi {
        let m = ino.poll(events);
        set_fs_mask(&ep_rc, fd, &ino, m, true);
    }
    let _ = EPOLLPRI;
    // この epoll で眠っているものを起こす: もう知らせることがあるときだけ (Linux の ep_insert と ep_modify)
    let hot = ep_rc.borrow().hot.clone();
    if slow {
        hot.wake_all();
    } else if ready_now {
        hot.wake();
    }
    Ok(0)
}

/// epoll_pwait (timeout はミリ秒、-1 で無限) / epoll_pwait2 (timespec)。Linux の do_epoll_wait の順: fd (EBADF)、待つ数
/// (1 から EP_MAX_EVENTS まで。ほかは EINVAL)、epoll でなければ EINVAL
pub fn pwait(epfd: i64, events: usize, max: i64, timeout_ns: Option<u64>) -> Result<i64, i64> {
    const EP_MAX_EVENTS: i64 = i32::MAX as i64 / EVENT_SIZE as i64;
    let f = file::fget(epfd as u64)?;
    if max <= 0 || max > EP_MAX_EVENTS {
        return Err(crate::why::inval());
    }
    let ep = epoll_in(&f).ok_or_else(crate::why::inval)?;
    // 期限は起動からの ns (proc::sleep_until_ns: tick の境めでなく、そのときに起きる)
    let deadline = timeout_ns.map(proc::timeout_at);
    let hot = ep.borrow().hot.clone();
    let mut signal = None;
    loop {
        if signal.is_none() {
            ask_fs(&ep);
        }
        // たくさん知らされていたら、少しずつ (のこりと、待つたびに見るものは collect が)
        let steps = hot.list.borrow().len().div_ceil(BATCH);
        for _ in 1..steps {
            let mut fresh = BTreeSet::new();
            let mut b = ep.borrow_mut();
            b.heard(BATCH, &mut fresh);
            fresh.into_iter().for_each(|(_, fd)| b.link(fd));
            drop(b);
            proc::give_way();
        }
        let (mut got, mut pass) = {
            let _p = crate::prof::span("epoll:collect");
            ep.borrow_mut().collect((max as usize).min(BATCH), true)
        };
        // Linux の ep_send_events: 渡しながら進む。とちゅうで書けなければ、書けたところまで (1 つも書けなければ EFAULT)
        let (mut n, mut fault) = (0, false);
        while !got.is_empty() {
            let mut buf = Vec::with_capacity(got.len() * EVENT_SIZE);
            for (ev, data) in got.iter() {
                let at = buf.len();
                buf.resize(at + EVENT_SIZE, 0);
                buf[at..at + 4].copy_from_slice(&ev.to_le_bytes());
                buf[at + EVENT_DATA..at + EVENT_DATA + 8].copy_from_slice(&data.to_le_bytes());
            }
            fault = proc::current().pt().copy_out(events + n * EVENT_SIZE, &buf).is_none();
            n += if fault { 0 } else { got.len() };
            if fault || got.len() < BATCH || n == max as usize {
                break;
            }
            proc::give_way();
            got = ep.borrow_mut().walk(&mut pass, (max as usize - n).min(BATCH), true);
        }
        // 起こされるのは 1 つなので、のこりがあれば次を起こす (Linux の ep_done_scan)
        if !ep.borrow().ready.is_empty() || !hot.list.borrow().is_empty() {
            hot.wake_next();
        }
        if fault && n == 0 {
            return Err(-EFAULT);
        }
        if n > 0 {
            return Ok(n as i64);
        }
        if let Some(e) = signal {
            return Err(e);
        }
        if deadline.is_some_and(|d| crate::timer::uptime_ns() >= d) {
            return Ok(0);
        }
        // 聞いているあいだに起こされていたら、眠らずにもう 1 回
        if ep.borrow().woken() {
            continue;
        }
        // 知らせてくれるものだけなら、この epoll の channel で眠る。待つたびに見るものがあれば、その印でも (印のわからないもの
        // があれば、何でも起こしてもらう)。借りたまま眠らないように、印は先に
        let _p = crate::prof::span("epoll:sleep");
        let keys = {
            let b = ep.borrow();
            if b.slow.is_empty() { None } else { Some(b.keys()) }
        };
        hot.waiters.update(|n| n + 1);
        let woke = match keys {
            Some(keys) => proc::Poller::new(keys).sleep(deadline.unwrap_or(0)),
            None => proc::sleep_until_ns(hot.key(), deadline.unwrap_or(0)),
        };
        hot.waiters.update(|n| n - 1);
        // シグナルといっしょに起こされていることもあるので、先に集める (Linux の ep_poll)
        signal = proc::one_of(hot.key(), woke.map(drop))?;
    }
}

/// epoll_pwait2: 待つ時間は timespec (NULL なら無限)
pub fn pwait2(epfd: i64, events: usize, max: i64, ts: usize) -> Result<i64, i64> {
    let t = if ts == 0 {
        None
    } else {
        Some(crate::syscall::read_valid_timespec(ts)?)
    };
    pwait(epfd, events, max, t)
}

/// ミリ秒 (負なら無限) を ns に
pub fn ms_to_ns(ms: i64) -> Option<u64> {
    (ms >= 0).then(|| ms as u64 * 1_000_000)
}

// ---- eventfd ----

pub struct EventFd {
    count: u64,
    semaphore: bool,
    /// 番号 (/proc/PID/fdinfo の eventfd-id。Linux の ida と同じく 0 から)
    id: u32,
    /// 書かれた回数
    generation: u64,
}

pub fn generation(e: &EventFdRef) -> u64 {
    e.borrow().generation
}

pub type EventFdRef = Rc<RefCell<EventFd>>;

static EVENTFD_IDS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// /proc/PID/fdinfo の行 (Linux の eventfd_show_fdinfo)
pub fn eventfd_fdinfo(e: &EventFdRef) -> alloc::string::String {
    let e = e.borrow();
    alloc::format!("eventfd-count: {:16x}\neventfd-id: {}\neventfd-semaphore: {}\n", e.count, e.id, e.semaphore as u8)
}

/// /proc/PID/fdinfo の行 (Linux の ep_show_fdinfo): 見張っているものごとに fd、待つできごと (EPOLLERR と EPOLLHUP は
/// いつも)、data、相手の位置と inode と dev (カーネルの形の major << 20 | minor)
pub fn fdinfo(ep: &EpollRef) -> Result<alloc::string::String, i64> {
    let mut s = alloc::string::String::new();
    // (stat は眠ることがあるので、写してから)
    let all: Vec<_> = ep.borrow().entries.iter().filter_map(|(fd, e)| Some((*fd, e.file.upgrade()?, e.events, e.data))).collect();
    for (fd, f, events, data) in all {
        let (pos, st) = (f.borrow().offset, crate::file::stat(&f));
        crate::heap::line(&mut s, format_args!("tfd: {:8} events: {:8x} data: {:16x}  pos:{} ino:{:x} sdev:{:x}\n", fd, events, data, pos, st.ino, st.kdev()))?;
    }
    Ok(s)
}

pub fn eventfd2(initval: u64, flags: u64) -> Result<i64, i64> {
    const EFD_SEMAPHORE: u64 = 1;
    const EFD_CLOEXEC: u64 = 0o2000000;
    const EFD_NONBLOCK: u64 = 0o4000;
    if flags & !(EFD_SEMAPHORE | EFD_CLOEXEC | EFD_NONBLOCK) != 0 {
        return Err(crate::why::inval());
    }
    let e = Rc::new(RefCell::new(EventFd { count: initval & 0xffff_ffff, semaphore: flags & EFD_SEMAPHORE != 0, id: EVENTFD_IDS.fetch_add(1, core::sync::atomic::Ordering::Relaxed), generation: 0 }));
    let fl = file::O_RDWR | if flags & EFD_NONBLOCK != 0 { file::O_NONBLOCK } else { 0 };
    let fd = proc::current().files().add(file::new(Kind::Ops(Rc::new(EventFdFile(e))), fl), flags & EFD_CLOEXEC != 0, 0)?;
    Ok(fd as i64)
}

/// eventfd で眠るものの channel。poll で見張るときの印 (poll_keys) にも
pub fn chan(e: &EventFdRef) -> usize {
    Rc::as_ptr(e) as usize
}

pub fn read(e: &EventFdRef, dst: &mut [u8], nonblock: bool) -> Result<usize, i64> {
    if dst.len() < 8 {
        return Err(crate::why::inval());
    }
    loop {
        {
            let mut ev = e.borrow_mut();
            if ev.count > 0 {
                let v = if ev.semaphore { 1 } else { ev.count };
                ev.count -= v;
                dst[..8].copy_from_slice(&v.to_le_bytes());
                proc::wakeup(chan(e));
                proc::poll_wake(chan(e));
                return Ok(8);
            }
        }
        if nonblock {
            return Err(-EAGAIN);
        }
        proc::sleep(chan(e))?;
    }
}

/// 書くのはちょうど 8 バイト (Linux の eventfd_write: count != sizeof(ucnt) は EINVAL。読むのは 8 バイト以上)
pub fn write(e: &EventFdRef, src: &[u8], nonblock: bool) -> Result<usize, i64> {
    if src.len() != 8 {
        return Err(crate::why::inval());
    }
    let v = u64::from_le_bytes(src[..8].try_into().unwrap());
    if v == u64::MAX {
        return Err(crate::why::inval());
    }
    loop {
        {
            let mut ev = e.borrow_mut();
            if ev.count.checked_add(v).is_some_and(|n| n < u64::MAX) {
                ev.count += v;
                ev.generation += 1;
                proc::wakeup(chan(e));
                proc::poll_wake(chan(e));
                return Ok(8);
            }
        }
        if nonblock {
            return Err(-EAGAIN);
        }
        proc::sleep(chan(e))?;
    }
}

/// カーネルから 1 を足す (Linux の eventfd_signal: 数があふれるときは足さない)。DRM の syncobj の EVENTFD
pub fn signal(e: &EventFdRef) {
    let mut ev = e.borrow_mut();
    if ev.count < u64::MAX {
        ev.count += 1;
    }
    ev.generation += 1;
    proc::wakeup(chan(e));
    proc::poll_wake(chan(e));
}

/// いまの数 (/proc/ai/fd)
pub fn count(e: &EventFdRef) -> u64 {
    e.borrow().count
}

pub fn readiness(e: &EventFdRef) -> (bool, bool, bool) {
    let ev = e.borrow();
    (ev.count > 0, ev.count < u64::MAX - 1, false)
}

/// システムコール (main.rs が syscall::register で置く。Linux の fs/eventpoll.c と fs/eventfd.c)
pub const SYSCALLS: &[u64] = {
    use crate::syscall::nr::*;
    &[EVENTFD2, EPOLL_CREATE1, EPOLL_CTL, EPOLL_PWAIT, EPOLL_PWAIT2]
};

pub fn sys(n: u64, a: &[u64; 6]) -> Result<i64, i64> {
    use crate::syscall::nr::*;
    // C の int 引数: 下位 32bit を符号拡張する
    let int = |v: u64| v as i32 as i64;
    match n {
        EVENTFD2 => eventfd2(a[0], a[1]),
        EPOLL_CREATE1 => create1(a[0]),
        EPOLL_CTL => ctl(int(a[0]), a[1], int(a[2]), a[3] as usize),
        EPOLL_PWAIT => crate::signal::wait_mask(a[4] as usize).and_then(|_| pwait(int(a[0]), a[1] as usize, int(a[2]), ms_to_ns(int(a[3])))),
        EPOLL_PWAIT2 => crate::signal::wait_mask(a[4] as usize).and_then(|_| pwait2(int(a[0]), a[1] as usize, int(a[2]), a[3] as usize)),
        _ => Err(-38),
    }
}

/// epoll の fd の中身 (file::Kind::Ops。Linux の eventpoll_fops)
pub struct EpollFile(pub EpollRef);

impl file::FileOps for EpollFile {
    fn describe(&self) -> alloc::string::String {
        "anon_inode:[eventpoll]".into()
    }
    fn noop_seek(&self) -> bool {
        true
    }
    fn fdinfo(&self) -> Result<alloc::string::String, i64> {
        fdinfo(&self.0)
    }
    fn debug_state(&self, _desc: &str, _rw: &str) -> Option<alloc::string::String> {
        Some(alloc::format!("epoll{}", self.0.borrow().debug()))
    }
    fn readiness(&self) -> (bool, bool, bool) {
        (self.0.borrow_mut().readable(), false, false)
    }
    fn poll_keys(&self) -> Option<Vec<usize>> {
        self.0.borrow().keys()
    }
    /// read も write もない (Linux の eventpoll_fops): どちらも EINVAL
    fn can_rw(&self) -> (bool, bool) {
        (false, false)
    }
    /// ioctl は busy poll の決まり (EPIOCSPARAMS / EPIOCGPARAMS) だけ。ほかはみな EINVAL (Linux の ep_eventpoll_ioctl:
    /// FIONREAD も)
    fn ioctl(&self, req: u64, arg: usize, _nonblock: bool) -> Option<Result<i64, i64>> {
        Some(params_ioctl(&self.0, req, arg))
    }
}

/// EPIOCSPARAMS / EPIOCGPARAMS (struct epoll_params: busy_poll_usecs u32、busy_poll_budget u16、prefer_busy_poll u8、
/// __pad u8)。Linux の ep_eventpoll_bp_ioctl: __pad が 0 でない、usecs が S32_MAX をこえる、prefer が 1 をこえるのは
/// EINVAL、budget が NAPI_POLL_WEIGHT (64) をこえるのは CAP_NET_ADMIN がなければ EPERM
fn params_ioctl(ep: &EpollRef, req: u64, arg: usize) -> Result<i64, i64> {
    const EPIOCSPARAMS: u64 = 0x4008_8a01;
    const EPIOCGPARAMS: u64 = 0x8008_8a02;
    match req {
        EPIOCSPARAMS => {
            let mut b = [0u8; 8];
            proc::current().pt().copy_in(&mut b, arg).ok_or(-EFAULT)?;
            let usecs = u32::from_le_bytes(b[0..4].try_into().unwrap());
            let budget = u16::from_le_bytes(b[4..6].try_into().unwrap());
            if b[7] != 0 || usecs > i32::MAX as u32 || b[6] > 1 {
                return Err(crate::why::inval());
            }
            if budget > 64 && !crate::cred::current().capable(crate::cred::CAP_NET_ADMIN) {
                return Err(-EPERM);
            }
            ep.borrow_mut().params = (usecs, budget, b[6]);
            Ok(0)
        }
        EPIOCGPARAMS => {
            let (usecs, budget, prefer) = ep.borrow().params;
            let mut b = [0u8; 8];
            b[0..4].copy_from_slice(&usecs.to_le_bytes());
            b[4..6].copy_from_slice(&budget.to_le_bytes());
            b[6] = prefer;
            proc::current().pt().copy_out(arg, &b).ok_or(-EFAULT)?;
            Ok(0)
        }
        _ => Err(crate::why::inval()),
    }
}

/// eventfd の fd の中身 (file::Kind::Ops。Linux の eventfd_fops)
pub struct EventFdFile(pub EventFdRef);

impl file::FileOps for EventFdFile {
    fn describe(&self) -> alloc::string::String {
        "anon_inode:[eventfd]".into()
    }
    fn noop_seek(&self) -> bool {
        true
    }
    fn class(&self) -> usize {
        5
    }
    fn read(&self, dst: &mut [u8], nonblock: bool) -> Result<usize, i64> {
        read(&self.0, dst, nonblock)
    }
    fn write(&self, src: &[u8], nonblock: bool) -> Result<usize, i64> {
        write(&self.0, src, nonblock)
    }
    /// 読むのは read_iter (readv は入れ物みなで 8 バイト)、書くのは write だけ (writev は入れ物ごとに 8 バイト)
    fn rw_iter(&self, write: bool) -> Option<bool> {
        Some(!write)
    }
    /// RWF_NOWAIT で読める (Linux の do_eventfd の FMODE_NOWAIT)
    fn nowait(&self) -> bool {
        true
    }
    fn fdinfo(&self) -> Result<alloc::string::String, i64> {
        Ok(eventfd_fdinfo(&self.0))
    }
    fn event_gen(&self) -> u64 {
        generation(&self.0)
    }
    fn pending(&self) -> Option<u64> {
        Some(count(&self.0))
    }
    fn readiness(&self) -> (bool, bool, bool) {
        readiness(&self.0)
    }
    fn poll_keys(&self) -> Option<alloc::vec::Vec<usize>> {
        Some(alloc::vec![chan(&self.0)])
    }
    fn poll_fixed(&self) -> bool {
        true
    }
}
