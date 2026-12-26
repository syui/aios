//! futex (Linux の kernel/futex/ と同じ決まり)。待ち合わせの場所 (key) ごとに、待っているものの行列 (来た順) を持つ:
//!   起こす数はそのとおり (0 や負なら 1)、bitset、REQUEUE / CMP_REQUEUE は行列から行列へ移す (うしろに)、WAKE_OP は
//!   ユーザーの語を原子的に変えて、くらべた答えで 2 つめも起こす、PI のロック (持ち主の番号と WAITERS の印、来た順に
//!   ゆずる、EDEADLK / EPERM / ESRCH)、futex_waitv (いくつもの語でまとめて待ち、起こされたものの番号を返す)。
//! key は Linux と同じく 3 つ: PRIVATE はアドレス空間とアドレス、共有の op は、自分だけの領域ならアドレス空間と
//! アドレス (PRIVATE のものとは会わない: Linux の FUT_OFF_MMSHARED)、MAP_SHARED の領域ならページの物理アドレス
//! (プロセスをまたぐ)。待つものは key のハッシュの箱に来た順につなぎ (Linux の futex_hash_bucket と futex_q)、
//! スレッドは自分だけの chan で眠り、起こす側が行列から出して、そのスレッドだけを起こす。
//! ぜんぶ大きなロックの中。ロックなしの速い道 (syscall.rs の fast) のために、PRIVATE の key ごとの待つ数を数える

use crate::cell::Bkl;
use crate::proc;
use crate::timer::{Clock, Due};
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

const EPERM: i64 = 1;
const ESRCH: i64 = 3;
const EAGAIN: i64 = 11;
const EFAULT: i64 = 14;
const EINVAL: i64 = 22;
const EDEADLK: i64 = 35;
const ENOSYS: i64 = 38;
const ETIMEDOUT: i64 = 110;

pub const WAIT: u64 = 0;
pub const WAKE: u64 = 1;
pub const REQUEUE: u64 = 3;
pub const CMP_REQUEUE: u64 = 4;
pub const WAKE_OP: u64 = 5;
pub const LOCK_PI: u64 = 6;
pub const UNLOCK_PI: u64 = 7;
pub const TRYLOCK_PI: u64 = 8;
pub const WAIT_BITSET: u64 = 9;
pub const WAKE_BITSET: u64 = 10;
pub const WAIT_REQUEUE_PI: u64 = 11;
pub const LOCK_PI2: u64 = 13;
pub const PRIVATE_FLAG: u64 = 128;
pub const CLOCK_REALTIME: u64 = 256;
/// Linux 7.4 から。WAKE、WAKE_BITSET、UNLOCK_PI に: 語を放して、uaddr2 の番地 (robust list の list_op_pending) に 0 を
/// 書いてから起こす。LIST32 ならその番地は 4 バイト (64 ビットのプログラムの中で 32 ビットのものを動かすもの)
pub const ROBUST_UNLOCK: u64 = 512;
pub const ROBUST_LIST32: u64 = 1024;
/// 番号のほかの印 (Linux の ~FUTEX_CMD_MASK)
const FLAGS: u64 = PRIVATE_FLAG | CLOCK_REALTIME | ROBUST_UNLOCK | ROBUST_LIST32;

const WAITERS: u32 = 0x8000_0000;
const OWNER_DIED: u32 = 0x4000_0000;
const TID_MASK: u32 = 0x3fff_ffff;
const BITSET_ANY: u32 = u32::MAX;

/// futex_waitv の 1 つ (struct futex_waitv) と、まとめて待てる数
const WAITV_SIZE: usize = 24;
const WAITV_MAX: u32 = 128;
const FUTEX2_SIZE_U32: u32 = 2;
const FUTEX2_SIZE_MASK: u32 = 3;
const FUTEX2_PRIVATE: u32 = 128;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Key {
    /// FUTEX_PRIVATE_FLAG: アドレス空間とアドレス
    Private(usize, usize),
    /// 共有の op で、自分だけの領域
    Mm(usize, usize),
    /// MAP_SHARED の領域: ページの物理アドレス
    Phys(usize),
}

/// 待っているもの 1 つ (Linux の futex_q。futex_waitv はいくつも)。表の slab に置き、同じ箱のものと前後でつなぐ
struct Entry {
    /// 入れたときの番号 (0 は空き)。slab の場所は使いまわすので、待つ側は場所とこの番号で自分のものと確かめる
    id: u64,
    key: Key,
    /// 眠っているスレッド (本当の番号) と、その Proc の表の場所 (起こされた印と眠る chan)
    tid: u32,
    slot: u16,
    bitset: u32,
    /// futex_waitv の何番め
    idx: u32,
    /// FUTEX_LOCK_PI で待つもの
    pi: bool,
    /// 並びの順 (Linux の plist: 待ちはじめの normal_prio。FIFO / RR は 99 - 優先度、ほかはみな 100)
    prio: i32,
    /// いる箱と、その行列の前とうしろ (NIL ははし)
    bucket: u16,
    prev: u32,
    next: u32,
}

/// 入れたもの: slab の場所と番号 (起こされて出されたあとは、場所が別のものに使われていても番号がちがう)
#[derive(Clone, Copy)]
struct Ticket {
    at: u32,
    id: u64,
}

/// key のハッシュの箱の数 (Linux の futex_hash_bucket。前は key ごとの BTreeMap と VecDeque、入れたものの BTreeMap、
/// 起こされたものの BTreeMap で、待つ・起こすたびに木をいくつもたどってメモリを取っていた: Firefox で 1 回 15〜17 µs)
const NB: usize = 256;
const NIL: u32 = u32::MAX;

struct Table {
    next: u64,
    slab: Vec<Entry>,
    /// slab の空いた場所
    free: Vec<u32>,
    /// 箱ごとの行列の頭と終わり (FIFO / RR のものが優先度の順に先、ほかは来た順。REQUEUE で移ったものは、同じ順のもののうしろに)。
    /// ちがう key のものもまざる
    head: [u32; NB],
    tail: [u32; NB],
    /// Proc の表の場所ごとの、起こされたもののいちばん大きな番号 + 1 (0 はまだ。futex_waitv の答え)。待ちのはじめに 0 に
    woken: [u32; proc::NPROC],
    /// PI の futex の持ち主 (Linux の pi_state: 待つものがいるあいだだけ)
    pi: BTreeMap<Key, u32>,
}

static TABLE: Bkl<Table> =
    Bkl::new(Table { next: 1, slab: Vec::new(), free: Vec::new(), head: [NIL; NB], tail: [NIL; NB], woken: [0; proc::NPROC], pi: BTreeMap::new() });

#[track_caller]
fn t() -> &'static mut Table {
    TABLE.get()
}

/// futex で待つスレッドの眠る場所: Proc の表の場所ごとに 1 つ。前はみな同じ chan で、眠っているものの並びの 1 つの箱に
/// futex で待つものがみな入り、起こすたびにそれをみなたどっていた (Firefox で 1 回 36 µs)
static WAIT_CHAN: [u8; proc::NPROC] = [0; proc::NPROC];

fn chan(slot: usize) -> usize {
    &raw const WAIT_CHAN[slot] as usize
}

fn my_slot() -> usize {
    proc::cur_index().expect("futex without a thread")
}

// ---- ロックなしの速い道のための数 ----

/// PRIVATE の key で待っている (待とうとしている) ものの数を、key のハッシュごとに。起こす側が大きなロックなしに
/// 「ここにはだれもいない」と知るため。待つ側は数を増やしてから値を読む。ハッシュがぶつかれば、ふつうの道へ行くだけ
static SLEEPERS: [AtomicUsize; 1024] = [const { AtomicUsize::new(0) }; 1024];

// [lockless]
pub fn sleepers(mm: usize, uaddr: usize) -> &'static AtomicUsize {
    let h = mm ^ (uaddr << 1) ^ 1;
    &SLEEPERS[(h.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 54) as usize]
}

fn count(k: Key, up: bool) {
    if let Key::Private(mm, a) = k {
        let c = sleepers(mm, a);
        if up {
            c.fetch_add(1, Ordering::SeqCst);
        } else {
            c.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

// ---- key と語 ----

/// uaddr の key (Linux の get_futex_key): そろっていなければ EINVAL、ユーザーの空間の外は EFAULT。共有の op は
/// ページがなければ EFAULT (PRIVATE はメモリを見ない)
fn key_of(uaddr: usize, private: bool) -> Result<Key, i64> {
    if uaddr % 4 != 0 {
        return Err(crate::why::inval());
    }
    if uaddr >= crate::vm::MAXVA {
        return Err(-EFAULT);
    }
    let p = proc::current();
    if private {
        return Ok(Key::Private(p.mm_id(), uaddr));
    }
    if let Some(pa) = p.pt().shared_pa(uaddr) {
        return Ok(Key::Phys(pa));
    }
    let mut b = [0u8; 4];
    p.pt().copy_in(&mut b, uaddr).ok_or(-EFAULT)?;
    Ok(Key::Mm(p.mm_id(), uaddr))
}

fn get(uaddr: usize) -> Result<u32, i64> {
    let mut b = [0u8; 4];
    proc::current().pt().copy_in(&mut b, uaddr).ok_or(-EFAULT)?;
    Ok(u32::from_le_bytes(b))
}

/// ユーザーの語を原子的に (書けるように写して)
fn word(uaddr: usize) -> Result<&'static core::sync::atomic::AtomicU32, i64> {
    proc::current().pt().user_u32(uaddr, true).ok_or(-EFAULT)
}

/// 語を old から new に (ほかの CPU のユーザーと取りあう)。今の値を返す (old なら変えた)
fn cmpxchg(uaddr: usize, old: u32, new: u32) -> Result<u32, i64> {
    Ok(match word(uaddr)?.compare_exchange(old, new, Ordering::SeqCst, Ordering::SeqCst) {
        Ok(v) | Err(v) => v,
    })
}

/// いまのスレッドから見たスレッドの番号 (語に入っている番号)
fn vtid(tid: u32) -> u32 {
    crate::ns::local_or_0(tid)
}

// ---- 行列 ----

fn bucket_of(k: &Key) -> usize {
    let (a, b) = match *k {
        Key::Private(mm, a) => (mm, a),
        Key::Mm(mm, a) => (mm ^ 1, a),
        Key::Phys(pa) => (2, pa),
    };
    ((((a as u64) ^ ((b as u64) << 7)).wrapping_mul(0x9E37_79B9_7F4A_7C15)) >> 56) as usize % NB
}

/// k の行列 (箱の中で key が同じもの) の場所を、起こす順に。行列を変えながら見るときは、次を先に読んでおく
fn first_in(k: &Key) -> u32 {
    next_in(k, t().head[bucket_of(k)])
}

/// at から先で、key が k のもの
fn next_in(k: &Key, mut at: u32) -> u32 {
    let tb = t();
    while at != NIL && tb.slab[at as usize].key != *k {
        at = tb.slab[at as usize].next;
    }
    at
}

fn after(k: &Key, at: u32) -> u32 {
    next_in(k, t().slab[at as usize].next)
}

/// 箱 b の行列の、prio が同じもののうしろにつなぐ (ふつうのものはいちばんうしろ)
fn link(at: u32, b: usize) {
    let tb = t();
    let prio = tb.slab[at as usize].prio;
    let mut last = tb.tail[b];
    while last != NIL && tb.slab[last as usize].prio > prio {
        last = tb.slab[last as usize].prev;
    }
    let next = if last == NIL { tb.head[b] } else { tb.slab[last as usize].next };
    let e = &mut tb.slab[at as usize];
    e.bucket = b as u16;
    e.prev = last;
    e.next = next;
    if last == NIL {
        tb.head[b] = at;
    } else {
        tb.slab[last as usize].next = at;
    }
    if next == NIL {
        tb.tail[b] = at;
    } else {
        tb.slab[next as usize].prev = at;
    }
}

fn unlink(at: u32) {
    let tb = t();
    let (b, prev, next) = {
        let e = &tb.slab[at as usize];
        (e.bucket as usize, e.prev, e.next)
    };
    if prev == NIL {
        tb.head[b] = next;
    } else {
        tb.slab[prev as usize].next = next;
    }
    if next == NIL {
        tb.tail[b] = prev;
    } else {
        tb.slab[next as usize].prev = prev;
    }
}

fn enqueue(k: Key, idx: u32, bitset: u32, pi: bool, counted: bool) -> Ticket {
    let tb = t();
    let id = tb.next;
    tb.next += 1;
    if !counted {
        count(k, true);
    }
    let e = Entry { id, key: k, tid: proc::current().pid, slot: my_slot() as u16, bitset, idx, pi, prio: proc::normal_prio(proc::current()).min(100), bucket: 0, prev: NIL, next: NIL };
    let at = match tb.free.pop() {
        Some(at) => {
            tb.slab[at as usize] = e;
            at
        }
        None => {
            tb.slab.push(e);
            (tb.slab.len() - 1) as u32
        }
    };
    link(at, bucket_of(&k));
    Ticket { at, id }
}

/// 行列から出して空きに (いま使われている場所 at のもの)
fn remove(at: u32) -> (Key, u32, u16, u32) {
    unlink(at);
    let tb = t();
    let e = &mut tb.slab[at as usize];
    e.id = 0;
    let r = (e.key, e.tid, e.slot, e.idx);
    tb.free.push(at);
    count(r.0, false);
    r
}

/// 行列から出す (まだいれば)
fn unqueue(tk: Ticket) {
    if t().slab.get(tk.at as usize).is_some_and(|e| e.id == tk.id) {
        remove(tk.at);
    }
}

/// 起こす: 行列から出し、そのスレッドの待ちが起こされたと覚えて、スレッドを起こす
fn wake_entry(at: u32) {
    let (_, tid, slot, idx) = remove(at);
    woken(tid, slot, idx);
}

/// 行列から出したものを起こす
fn woken(tid: u32, slot: u16, idx: u32) {
    let w = &mut t().woken[slot as usize];
    *w = (*w).max(idx + 1);
    proc::wake_tid(tid, chan(slot as usize));
}

/// 行列の中のもの at を k2 のうしろへ (同じ key ならそのまま)
fn requeue(at: u32, k2: Key) {
    let k1 = t().slab[at as usize].key;
    if k1 == k2 {
        return;
    }
    count(k2, true);
    count(k1, false);
    unlink(at);
    t().slab[at as usize].key = k2;
    link(at, bucket_of(&k2));
}

/// k で PI で待つもののうち、いちばん優先度の高いもの (同じなら前のもの)。Linux の rt_mutex_top_waiter: 上げられた分も数える
fn top_pi(k: &Key) -> Option<(u8, u32)> {
    let mut top: Option<(u8, u32)> = None;
    let mut at = first_in(k);
    while at != NIL {
        let e = &t().slab[at as usize];
        if e.pi {
            let r = proc::find_thread(e.tid).map_or(0, |p| crate::rt::prio(p));
            if top.is_none_or(|(b, _)| r > b) {
                top = Some((r, at));
            }
        }
        at = after(k, at);
    }
    top
}

fn has_pi_waiter(k: &Key) -> bool {
    let mut at = first_in(k);
    while at != NIL && !t().slab[at as usize].pi {
        at = after(k, at);
    }
    at != NIL
}

/// 優先度の継承 (Linux の rt_mutex_adjust_prio_chain): tid が持つ PI の futex を待つもののうち、いちばん高い FIFO / RR の優先度
/// まで tid を上げる (いなければもどす)。変わって、tid もほかの PI の futex を待っていれば、その持ち主も。わざと輪に
/// したもので回りつづけないように、たどるのは 1024 まで (Linux の max_lock_depth)
fn adjust(mut tid: u32) {
    for _ in 0..1024 {
        let Some(p) = proc::find_thread(tid) else { return };
        let boost = t().pi.iter().filter(|&(_, &o)| o == tid).filter_map(|(k, _)| top_pi(k)).map(|(r, _)| r).max().unwrap_or(0);
        if p.rt.boost == boost {
            return;
        }
        let old = crate::rt::prio(p);
        p.rt.boost = boost;
        crate::rt::changed(p, old);
        match waits_for(tid) {
            Some(owner) => tid = owner,
            None => return,
        }
    }
}

/// tid が待っている PI の futex の持ち主
fn waits_for(tid: u32) -> Option<u32> {
    let p = proc::find_thread(tid)?;
    let k = p.pi_wait?;
    t().pi.get(&k).copied()
}

/// p の優先度が変わった (sched_setscheduler): 待っている PI の futex の持ち主も (Linux の rt_mutex_adjust_pi)
pub fn prio_changed(tid: u32) {
    if let Some(owner) = waits_for(tid) {
        adjust(owner);
    }
}

/// 待ちのはじめ: 起こされた印を消す (前の呼び出しのもの)
fn begin_wait() {
    t().woken[my_slot()] = 0;
}

/// 待つ (呼び出しのものを行列に入れたあと): 起こされたら起こされたものの番号、時間切れは ETIMEDOUT、
/// シグナルは EINTR。どの終わりかたでも、のこりは行列から出す。わけもなく起きたら、また眠る
fn sleep(ids: &[Ticket], dl: Option<Due>) -> Result<u32, i64> {
    let me = my_slot();
    let r = loop {
        let r = proc::sleep_due(chan(me), dl);
        let w = t().woken[me];
        if w != 0 {
            break Ok(w - 1);
        }
        match r {
            Err(e) => break Err(e),
            // 壁の時計が少しずつ動いて (adjtime)、まだその時刻でなければ、また眠る
            Ok(false) if dl.is_none_or(|d| crate::timer::clock_ns(d.clock).is_ok_and(|now| now >= d.at)) => break Err(-ETIMEDOUT),
            Ok(_) => {}
        }
    };
    for &tk in ids {
        unqueue(tk);
    }
    t().woken[me] = 0;
    r
}

// ---- 時間 ----

/// もう過ぎている期限
const PAST: Due = Due { clock: Clock::Mono, at: 0 };

/// 待つ時間 (Linux の futex_init_timeout): FUTEX_WAIT は相対、LOCK_PI は CLOCK_REALTIME の時刻、ほかは時刻
/// (CLOCK_REALTIME の印がなければ CLOCK_MONOTONIC)。過ぎていれば PAST。CLOCK_REALTIME の時刻は、待っているあいだに壁の
/// 時計を合わせられたら、合わせた時計で待つ (proc::sleep_due)
fn deadline(cmd: u64, op: u64, ts: usize) -> Result<Option<Due>, i64> {
    if ts == 0 {
        return Ok(None);
    }
    let mut b = [0u8; 16];
    proc::current().pt().copy_in(&mut b, ts).ok_or(-EFAULT)?;
    let sec = i64::from_le_bytes(b[..8].try_into().unwrap());
    let nsec = i64::from_le_bytes(b[8..].try_into().unwrap());
    if sec < 0 || !(0..1_000_000_000).contains(&nsec) {
        return Err(crate::why::inval());
    }
    let ns = (sec as u64).saturating_mul(1_000_000_000).saturating_add(nsec as u64);
    if cmd != WAIT && (cmd == LOCK_PI || op & CLOCK_REALTIME != 0) {
        return Ok(Some(if ns <= crate::timer::epoch_ns() { PAST } else { Due { clock: Clock::Real, at: ns } }));
    }
    let rel = if cmd == WAIT { ns } else { ns.saturating_sub(crate::timer::uptime_ns()) };
    Ok(Some(if rel == 0 { PAST } else { Due { clock: Clock::Mono, at: proc::timeout_at(rel) } }))
}

// ---- システムコール ----

/// futex(2) (Linux の sys_futex と do_futex)。val2 は timeout の場所の数 (REQUEUE、CMP_REQUEUE、WAKE_OP)
pub fn futex(uaddr: usize, op: u64, val: u32, timeout: usize, uaddr2: usize, val3: u32) -> Result<i64, i64> {
    let cmd = op & !FLAGS;
    let private = op & PRIVATE_FLAG != 0;
    let has_timeout = matches!(cmd, WAIT | LOCK_PI | LOCK_PI2 | WAIT_BITSET | WAIT_REQUEUE_PI);
    let dl = if has_timeout { deadline(cmd, op, timeout)? } else { None };
    let val2 = timeout as u32;
    // CLOCK_REALTIME の印は、時刻で待つものだけ (Linux 7.3 は FUTEX_WAIT にも ENOSYS)
    if op & CLOCK_REALTIME != 0 && !matches!(cmd, WAIT_BITSET | WAIT_REQUEUE_PI | LOCK_PI2) {
        return Err(-ENOSYS);
    }
    if op & ROBUST_UNLOCK != 0 && !matches!(cmd, WAKE | WAKE_BITSET | UNLOCK_PI) {
        return Err(-ENOSYS);
    }
    let pop = (op & ROBUST_UNLOCK != 0).then_some((uaddr2, op & ROBUST_LIST32 != 0));
    match cmd {
        WAIT => wait(uaddr, private, val, dl, BITSET_ANY),
        WAIT_BITSET => wait(uaddr, private, val, dl, val3),
        WAKE => wake(uaddr, private, val as i32, BITSET_ANY, pop),
        WAKE_BITSET => wake(uaddr, private, val as i32, val3, pop),
        REQUEUE => requeue_op(uaddr, private, uaddr2, val as i32, val2 as i32, None),
        CMP_REQUEUE => requeue_op(uaddr, private, uaddr2, val as i32, val2 as i32, Some(val3)),
        WAKE_OP => wake_op(uaddr, private, uaddr2, val as i32, val2 as i32, val3),
        LOCK_PI | LOCK_PI2 => lock_pi(uaddr, private, dl, false),
        TRYLOCK_PI => lock_pi(uaddr, private, None, true),
        UNLOCK_PI => {
            unlock_pi(uaddr, private)?;
            pop.map_or(Ok(()), clear_pending).map(|_| 0)
        }
        _ => Err(-ENOSYS),
    }
}

/// FUTEX_WAIT / WAIT_BITSET (Linux の __futex_wait): bitset 0 は EINVAL、値がちがえば EAGAIN
fn wait(uaddr: usize, private: bool, val: u32, dl: Option<Due>, bitset: u32) -> Result<i64, i64> {
    if bitset == 0 {
        return Err(crate::why::inval());
    }
    let k = key_of(uaddr, private)?;
    // 数を増やしてから値を読む: 速い道の起こす側は値を書いてから数を読むので、どちらかが相手に気づく
    count(k, true);
    core::sync::atomic::fence(Ordering::SeqCst);
    let cur = match get(uaddr) {
        Ok(v) => v,
        Err(e) => {
            count(k, false);
            return Err(e);
        }
    };
    if cur != val {
        count(k, false);
        return Err(-EAGAIN);
    }
    if dl == Some(PAST) {
        count(k, false);
        return Err(-ETIMEDOUT);
    }
    begin_wait();
    let tk = enqueue(k, 0, bitset, false, true);
    sleep(&[tk], dl).map(|_| 0)
}

/// FUTEX_WAKE / WAKE_BITSET (Linux の futex_wake): 来た順に bitset の重なるものを nr まで (nr が 0 以下でも 1 つ)。
/// PI で待つものに当たれば EINVAL (それまでに起こしたものは起きる)。pop があれば (ROBUST_UNLOCK)、先に語を 0 にして
/// pop を消す
fn wake(uaddr: usize, private: bool, nr: i32, bitset: u32, pop: Option<(usize, bool)>) -> Result<i64, i64> {
    if bitset == 0 {
        return Err(crate::why::inval());
    }
    let k = key_of(uaddr, private)?;
    if let Some(pop) = pop {
        word(uaddr)?.store(0, Ordering::Release);
        clear_pending(pop)?;
    }
    wake_key(k, nr, Some(bitset))
}

/// 放しているところの印 (list_op_pending の番地、4 バイトか) に 0 を書く (Linux の futex_robust_list_clear_pending)。書けず、
/// それが自分の robust list の頭のものなら、頭を忘れる (終わるときに、もうないかもしれない語を書きかえないように)
fn clear_pending((pop, list32): (usize, bool)) -> Result<(), i64> {
    let p = proc::current();
    let zero = [0u8; 8];
    if p.pt().copy_out(pop, if list32 { &zero[..4] } else { &zero }).is_some() {
        return Ok(());
    }
    if !list32 && p.robust_list != 0 && pop == p.robust_list.wrapping_add(16) {
        p.robust_list = 0;
    }
    Err(-EFAULT)
}

/// 割り込みやフォルトが、vDSO の __vdso_futex_robust_listNN_try_unlock の、語を放してから印を消すまでの命令に当たって
/// いれば、かわりに印を消す (Linux の futex_fixup_robust_unlock: シグナルを届ける前)。放した語はもうほかの人のもので、
/// そのメモリもないかもしれないので、ここで終わらされて exit_robust_list が見てはいけない
pub fn fixup_unlock(tf: &crate::trap::TrapFrame) {
    let p = proc::current();
    if let Some(vdso) = p.mm.as_ref().map(|_| p.mm().vdso)
        && tf.pc() as usize & !(crate::memlayout::PGSIZE - 1) == vdso
        && let Some(pop) = crate::arch::vdso::unlocking(tf, vdso)
    {
        let _ = clear_pending(pop);
    }
}

fn wake_key(k: Key, nr: i32, bitset: Option<u32>) -> Result<i64, i64> {
    let mut n = 0i32;
    let mut at = first_in(&k);
    while at != NIL {
        // 起こすと場所が空くので、次を先に
        let next = after(&k, at);
        let e = &t().slab[at as usize];
        if e.pi {
            return Err(crate::why::inval());
        }
        if bitset.is_none_or(|b| e.bitset & b != 0) {
            wake_entry(at);
            n += 1;
            if n >= nr {
                break;
            }
        }
        at = next;
    }
    Ok(n as i64)
}

/// FUTEX_REQUEUE / CMP_REQUEUE (Linux の futex_requeue): nr_wake まで起こし、のこりを nr_requeue まで uaddr2 の
/// 行列のうしろへ。答えは起こした数と移した数の合計。CMP は uaddr の値が cmp でなければ EAGAIN
fn requeue_op(uaddr: usize, private: bool, uaddr2: usize, nr_wake: i32, nr_requeue: i32, cmp: Option<u32>) -> Result<i64, i64> {
    requeue_keys(uaddr, private, uaddr2, private, nr_wake, nr_requeue, cmp)
}

/// requeue_op の中身 (2 つの語の私有かどうかは別々に: futex_requeue の waiters はそれぞれの flags)
fn requeue_keys(uaddr: usize, private: bool, uaddr2: usize, private2: bool, nr_wake: i32, nr_requeue: i32, cmp: Option<u32>) -> Result<i64, i64> {
    if nr_wake < 0 || nr_requeue < 0 {
        return Err(crate::why::inval());
    }
    let k1 = key_of(uaddr, private)?;
    let k2 = key_of(uaddr2, private2)?;
    if let Some(c) = cmp {
        if get(uaddr)? != c {
            return Err(-EAGAIN);
        }
    }
    let mut n = 0i32;
    let mut at = first_in(&k1);
    while at != NIL {
        if n - nr_wake >= nr_requeue {
            break;
        }
        // 起こすと場所が空き、移すとつなぎが変わるので、次を先に (同じ箱へ移したものは key がちがうので、また見ない)
        let next = after(&k1, at);
        if t().slab[at as usize].pi {
            return Err(crate::why::inval());
        }
        n += 1;
        if n <= nr_wake {
            wake_entry(at);
        } else {
            requeue(at, k2);
        }
        at = next;
    }
    Ok(n as i64)
}

/// FUTEX_WAKE_OP (Linux の futex_wake_op と futex_atomic_op_inuser): uaddr2 の語を op で変え、uaddr を nr_wake まで
/// 起こし、前の値と cmparg をくらべて真なら uaddr2 も nr_wake2 まで。op が知らないものなら ENOSYS (語はそのまま)、
/// cmp が知らないものなら ENOSYS (語は変わったまま)
fn wake_op(uaddr: usize, private: bool, uaddr2: usize, nr_wake: i32, nr_wake2: i32, enc: u32) -> Result<i64, i64> {
    let k1 = key_of(uaddr, private)?;
    let k2 = key_of(uaddr2, private)?;
    let op = (enc >> 28) & 7;
    let cmp = (enc >> 24) & 15;
    let sext = |v: u32| ((v << 20) as i32) >> 20;
    let mut oparg = sext((enc >> 12) & 0xfff);
    let cmparg = sext(enc & 0xfff);
    if enc & (8 << 28) != 0 {
        oparg = 1 << (oparg & 31);
    }
    if op > 4 {
        return Err(-ENOSYS);
    }
    let w = word(uaddr2)?;
    let a = oparg as u32;
    let old = match op {
        0 => w.swap(a, Ordering::SeqCst),
        1 => w.fetch_add(a, Ordering::SeqCst),
        2 => w.fetch_or(a, Ordering::SeqCst),
        3 => w.fetch_and(!a, Ordering::SeqCst),
        _ => w.fetch_xor(a, Ordering::SeqCst),
    } as i32;
    let hit = match cmp {
        0 => old == cmparg,
        1 => old != cmparg,
        2 => old < cmparg,
        3 => old <= cmparg,
        4 => old > cmparg,
        5 => old >= cmparg,
        _ => return Err(-ENOSYS),
    };
    let mut n = wake_key(k1, nr_wake, None)?;
    if hit {
        n += wake_key(k2, nr_wake2, None)?;
    }
    Ok(n)
}

/// FUTEX_LOCK_PI / LOCK_PI2 / TRYLOCK_PI (Linux の futex_lock_pi と futex_lock_pi_atomic): 語が 0 なら自分の番号を
/// 入れて取る (OWNER_DIED はのこす)。自分のものなら EDEADLK。ほかのものなら WAITERS の印を立てて持ち主に
/// つながり (持ち主がいなければ ESRCH)、来た順に待つ。TRYLOCK は待たずに EAGAIN (印はのこる)。時間切れは
/// ETIMEDOUT (印はのこる)
fn lock_pi(uaddr: usize, private: bool, dl: Option<Due>, trylock: bool) -> Result<i64, i64> {
    let k = key_of(uaddr, private)?;
    let me = vtid(proc::current().pid);
    loop {
        let uval = word(uaddr)?.load(Ordering::SeqCst);
        if uval & TID_MASK == me {
            return Err(-EDEADLK);
        }
        if has_pi_waiter(&k) {
            // 待つものがもういる (Linux の attach_to_pi_state): 語の持ち主が覚えているものとちがえば EINVAL
            let pid = uval & TID_MASK;
            let owner = t().pi.get(&k).copied().unwrap_or(0);
            if pid != 0 && pid != vtid(owner) {
                return Err(crate::why::inval());
            }
        } else if uval & TID_MASK == 0 {
            if cmpxchg(uaddr, uval, (uval & OWNER_DIED) | me)? != uval {
                continue;
            }
            return Ok(0);
        } else {
            // はじめて待つもの (Linux の attach_to_pi_owner): 印を立ててから持ち主を探す
            if cmpxchg(uaddr, uval, uval | WAITERS)? != uval {
                continue;
            }
            let pid = uval & TID_MASK;
            let Some(owner) = crate::ns::to_global(pid).filter(|&g| proc::find_thread(g).is_some()) else {
                if get(uaddr)? != uval | WAITERS {
                    continue;
                }
                return Err(-ESRCH);
            };
            t().pi.insert(k, owner);
        }
        if trylock {
            if !has_pi_waiter(&k) {
                t().pi.remove(&k);
            }
            return Err(-EAGAIN);
        }
        if dl == Some(PAST) {
            if !has_pi_waiter(&k) {
                t().pi.remove(&k);
            }
            return Err(-ETIMEDOUT);
        }
        begin_wait();
        let tk = enqueue(k, 0, BITSET_ANY, true, false);
        let owner = t().pi.get(&k).copied().unwrap_or(0);
        proc::current().pi_wait = Some(k);
        adjust(owner);
        let r = sleep(&[tk], dl);
        proc::current().pi_wait = None;
        // あきらめたなら、持ち主をもどす (ゆずられたときは、unlock_pi が)
        if r.is_err() && let Some(&owner) = t().pi.get(&k) {
            adjust(owner);
        }
        if r.is_err() && !has_pi_waiter(&k) && t().pi.get(&k) != Some(&proc::current().pid) {
            t().pi.remove(&k);
        }
        // ゆずられた: もう持ち主 (語は unlock_pi が書いた)
        r?;
        // 前の持ち主が、放さずに終わったか exec した: 語を自分のものに (Linux の fixup_pi_state_owner)
        loop {
            let uval = get(uaddr)?;
            if uval & TID_MASK == me || cmpxchg(uaddr, uval, WAITERS | OWNER_DIED | me)? == uval {
                return Ok(0);
            }
        }
    }
}

/// k を、待っている at (スレッド new) にゆずる。まだ待つものがいれば、new をその優先度まで上げてから起こす
fn hand_over(k: Key, at: u32, new: u32) {
    if let Some(p) = proc::find_thread(new) {
        p.pi_wait = None;
    }
    let (_, tid, slot, idx) = remove(at);
    if has_pi_waiter(&k) {
        t().pi.insert(k, new);
        adjust(new);
    } else {
        t().pi.remove(&k);
    }
    woken(tid, slot, idx);
}

/// FUTEX_UNLOCK_PI (Linux の futex_unlock_pi): 自分のものでなければ EPERM。待つものがいれば、いちばん前のものに
/// ゆずる (語は WAITERS | その番号)。いなければ語を 0 に (ほかで変わっていれば EAGAIN)
fn unlock_pi(uaddr: usize, private: bool) -> Result<i64, i64> {
    let me_g = proc::current().pid;
    let me = vtid(me_g);
    let uval = get(uaddr)?;
    if uval & TID_MASK != me {
        return Err(-EPERM);
    }
    let k = key_of(uaddr, private)?;
    if let Some((_, at)) = top_pi(&k) {
        if t().pi.get(&k) != Some(&me_g) {
            return Err(crate::why::inval());
        }
        let new = t().slab[at as usize].tid;
        let cur = cmpxchg(uaddr, uval, WAITERS | vtid(new))?;
        if cur != uval {
            return Err(if cur & TID_MASK == uval { -EAGAIN } else { -EINVAL });
        }
        hand_over(k, at, new);
        // 上げられていた分をもどす
        adjust(me_g);
        return Ok(0);
    }
    let cur = cmpxchg(uaddr, uval, 0)?;
    if cur != uval {
        return Err(-EAGAIN);
    }
    Ok(0)
}

/// futex_waitv(waiters, nr, flags, timeout, clockid) (Linux 5.16): どれかが起こされるまで待ち、その番号 (いくつも
/// なら大きいもの)。どれかの値がちがえば EAGAIN。flags は 0、clockid は REALTIME か MONOTONIC (時間があるとき)
pub fn waitv(uwaiters: usize, nr: u32, flags: u32, timeout: usize, clockid: u32) -> Result<i64, i64> {
    if flags != 0 {
        return Err(crate::why::inval());
    }
    if nr == 0 || nr > WAITV_MAX || uwaiters == 0 {
        return Err(crate::why::inval());
    }
    let dl = if timeout != 0 {
        if clockid > 1 {
            return Err(crate::why::inval());
        }
        deadline(WAIT_BITSET, if clockid == 0 { CLOCK_REALTIME } else { 0 }, timeout)?
    } else {
        None
    };
    let mut ws = Vec::new();
    for i in 0..nr as usize {
        let mut b = [0u8; WAITV_SIZE];
        proc::current().pt().copy_in(&mut b, uwaiters + i * WAITV_SIZE).ok_or(-EFAULT)?;
        let val = u64::from_le_bytes(b[..8].try_into().unwrap());
        let ua = u64::from_le_bytes(b[8..16].try_into().unwrap()) as usize;
        let fl = u32::from_le_bytes(b[16..20].try_into().unwrap());
        let reserved = u32::from_le_bytes(b[20..24].try_into().unwrap());
        if fl & !(FUTEX2_SIZE_MASK | FUTEX2_PRIVATE) != 0 || reserved != 0 || fl & FUTEX2_SIZE_MASK != FUTEX2_SIZE_U32 || val >> 32 != 0 {
            return Err(crate::why::inval());
        }
        ws.push((ua, val as u32, fl & FUTEX2_PRIVATE != 0));
    }
    let mut keys = Vec::new();
    for &(ua, _, private) in &ws {
        keys.push(key_of(ua, private)?);
    }
    begin_wait();
    let mut ids = Vec::new();
    for (i, &(ua, val, _)) in ws.iter().enumerate() {
        count(keys[i], true);
        core::sync::atomic::fence(Ordering::SeqCst);
        let r = get(ua);
        if r != Ok(val) {
            count(keys[i], false);
            for &tk in &ids {
                unqueue(tk);
            }
            return Err(r.err().unwrap_or(-EAGAIN));
        }
        ids.push(enqueue(keys[i], i as u32, BITSET_ANY, false, true));
    }
    if dl == Some(PAST) {
        for &tk in &ids {
            unqueue(tk);
        }
        return Err(-ETIMEDOUT);
    }
    sleep(&ids, dl).map(|i| i as i64)
}

// ---- futex2 (Linux 6.7 の futex_wake、futex_wait、futex_requeue) ----

const FUTEX2_NUMA: u32 = 4;
const FUTEX2_MPOL: u32 = 8;

/// futex2 の flags (Linux の futex2_to_flags と futex_flags_valid): 大きさは FUTEX2_SIZE_U32 だけ、知らない印は EINVAL。
/// NUMA と MPOL の印は受けるが、ノードは見ない (aios はノードがひとつ)。答えは私有か
fn flags2(f: u32) -> Result<bool, i64> {
    if f & !(FUTEX2_SIZE_MASK | FUTEX2_NUMA | FUTEX2_MPOL | FUTEX2_PRIVATE) != 0 || f & FUTEX2_SIZE_MASK != FUTEX2_SIZE_U32 {
        return Err(crate::why::inval());
    }
    Ok(f & FUTEX2_PRIVATE != 0)
}

/// futex_wake (mask は 32 ビットに入ること (futex_validate_input)、0 は EINVAL、nr 0 は起こさない (FLAGS_STRICT))
pub fn wake2(uaddr: usize, mask: u64, nr: i32, flags: u32) -> Result<i64, i64> {
    let private = flags2(flags)?;
    if mask >> 32 != 0 || mask == 0 {
        return Err(crate::why::inval());
    }
    let k = key_of(uaddr, private)?;
    if nr == 0 {
        return Ok(0);
    }
    wake_key(k, nr, Some(mask as u32))
}

/// futex_wait (val と mask は 32 ビットに入ること、時間は絶対で CLOCK_MONOTONIC (1) か CLOCK_REALTIME (0) だけ)
pub fn wait2(uaddr: usize, val: u64, mask: u64, flags: u32, timeout: usize, clockid: i32) -> Result<i64, i64> {
    let private = flags2(flags)?;
    if val >> 32 != 0 || mask >> 32 != 0 {
        return Err(crate::why::inval());
    }
    let dl = if timeout != 0 {
        if clockid != 0 && clockid != 1 {
            return Err(crate::why::inval());
        }
        deadline(WAIT_BITSET, if clockid == 0 { CLOCK_REALTIME } else { 0 }, timeout)?
    } else {
        None
    };
    wait(uaddr, private, val as u32, dl, mask as u32)
}

/// futex_requeue (flags は 0 だけ、waiters は struct futex_waitv の 2 つ: それぞれ flags と予約 0 と値をたしかめ、
/// waiters[0] の値がちがえば EAGAIN。答えは起こした数と移した数)
pub fn requeue2(uw: usize, flags: u32, nr_wake: i32, nr_requeue: i32) -> Result<i64, i64> {
    if flags != 0 {
        return Err(crate::why::inval());
    }
    let mut b = [0u8; WAITV_SIZE * 2];
    proc::current().pt().copy_in(&mut b, uw).ok_or(-EFAULT)?;
    let mut w = [(0usize, 0u64, false); 2];
    for (i, x) in w.iter_mut().enumerate() {
        let o = i * WAITV_SIZE;
        let val = u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
        let ua = u64::from_le_bytes(b[o + 8..o + 16].try_into().unwrap()) as usize;
        let fl = u32::from_le_bytes(b[o + 16..o + 20].try_into().unwrap());
        let reserved = u32::from_le_bytes(b[o + 20..o + 24].try_into().unwrap());
        if reserved != 0 {
            return Err(crate::why::inval());
        }
        let private = flags2(fl)?;
        if val >> 32 != 0 {
            return Err(crate::why::inval());
        }
        *x = (ua, val, private);
    }
    requeue_keys(w[0].0, w[0].2, w[1].0, w[1].2, nr_wake, nr_requeue, Some(w[0].1 as u32))
}

// ---- カーネルから ----

/// スレッドが終わる (CLONE_CHILD_CLEARTID): その語を共有の op で 1 つ起こす (Linux の mm_release)
pub fn wake_exit(uaddr: usize) {
    if let Ok(k) = key_of(uaddr, false) {
        let _ = wake_key(k, 1, None);
    }
}

// ---- robust futex (Linux 7.4 の kernel/futex/core.c の exit_robust_list と handle_futex_death) ----
//   struct robust_list_head { struct robust_list list (next), long futex_offset, struct robust_list *list_op_pending }
//   list は持っている robust な futex (pthread の robust mutex) のつながり。番地の 1 ビットめは PI の印。持ったまま
//   終わった (exec した) スレッドの futex には FUTEX_OWNER_DIED をつけ、待っているものを 1 つ起こす (次に取ったものは
//   EOWNERDEAD を受ける)。glibc の robust mutex はいつも共有の op (FUTEX_PRIVATE_FLAG なし) で待つので、起こすのも共有の key

const FUTEX_WAITERS: u32 = 0x8000_0000;
const FUTEX_TID_MASK: u32 = 0x3fff_ffff;
/// 長すぎるか輪になった list はここでやめる (Linux の ROBUST_LIST_LIMIT)
const ROBUST_LIST_LIMIT: usize = 2048;

/// ユーザーの番地 (8 バイト) を読む: (番地、PI の印)
fn robust_entry(ua: usize) -> Option<(usize, bool)> {
    let mut b = [0u8; 8];
    proc::current().pt().copy_in(&mut b, ua)?;
    let v = u64::from_le_bytes(b) as usize;
    Some((v & !1, v & 1 != 0))
}

/// いまのスレッドの robust list をたどる (終わるときと exec のとき。たどったら忘れる)
pub fn exit_robust_list() {
    let p = proc::current();
    let head = core::mem::take(&mut p.robust_list);
    if head == 0 || p.mm.is_none() {
        return;
    }
    let Some((mut entry, mut pi)) = robust_entry(head) else { return };
    let mut off = [0u8; 8];
    if proc::current().pt().copy_in(&mut off, head + 8).is_none() {
        return;
    }
    let off = i64::from_le_bytes(off) as usize;
    let Some((pending, ppi)) = robust_entry(head + 16) else { return };
    let mut limit = ROBUST_LIST_LIMIT;
    while entry != head {
        // 次を先に読む (handle_futex_death で書きかわるかもしれないので)
        let next = robust_entry(entry);
        // 取りかけ (pending) が list にもあれば、2 度は見ない
        if entry != pending && handle_futex_death(entry.wrapping_add(off), pi, false).is_err() {
            return;
        }
        let Some((n, npi)) = next else { return };
        (entry, pi) = (n, npi);
        limit -= 1;
        if limit == 0 {
            break;
        }
    }
    if pending != 0 {
        let _ = handle_futex_death(pending.wrapping_add(off), ppi, true);
    }
}

/// 終わるスレッドが uaddr の futex を持っていれば OWNER_DIED をつけて、待っているものを 1 つ起こす。
/// 取りかけ (pending_op) の PI でない futex で、持ち主がいないか (放したあとで起こす前に死んだ、起こされて取る前に死んだ)、
/// ほかの人のもので WAITERS の印がなければ (起こされてから印をつける前に死んだ)、起こすだけ: 起こしたのは 1 つだけで、
/// それが死んだので、つぎを起こさないと、のこりが眠ったままになる
fn handle_futex_death(uaddr: usize, pi: bool, pending_op: bool) -> Result<(), ()> {
    if uaddr % 4 != 0 {
        return Err(());
    }
    let me = vtid(proc::current().pid);
    loop {
        let uval = get(uaddr).map_err(|_| ())?;
        let owner = uval & FUTEX_TID_MASK;
        if owner != me {
            if pending_op && !pi && (owner == 0 || uval & FUTEX_WAITERS == 0) {
                wake_exit(uaddr);
            }
            return Ok(());
        }
        let mval = (uval & FUTEX_WAITERS) | OWNER_DIED;
        if cmpxchg(uaddr, uval, mval).map_err(|_| ())? != uval {
            // ほかの CPU のユーザーが変えた: 読みなおす
            continue;
        }
        // PI のものは exit (exit_pi_state_list) が、待っているものにゆずる
        if !pi && uval & FUTEX_WAITERS != 0 {
            wake_exit(uaddr);
        }
        return Ok(());
    }
}

/// get_robust_list(pid, head_ptr, len_ptr): pid (0 は自分) のスレッドの robust list の頭と大きさ (24)。
/// ほかのプロセスのものは ptrace で読めるときだけ (Linux の PTRACE_MODE_READ_REALCREDS: cred::ptrace_may_access)。だめなら
/// EPERM、いなければ ESRCH
pub fn get_robust_list(pid: i32, head_ptr: usize, len_ptr: usize) -> Result<i64, i64> {
    const ESRCH: i64 = 3;
    const EPERM: i64 = 1;
    let me = proc::current();
    let head = if pid == 0 {
        me.robust_list
    } else {
        let tid = crate::ns::arg_pid(pid as i64).map_err(|_| -ESRCH)? as u32;
        let t = proc::find_thread(tid).ok_or(-ESRCH)?;
        if !crate::cred::ptrace_may_access(t, false, false) {
            return Err(-EPERM);
        }
        t.robust_list
    };
    me.pt().copy_out(len_ptr, &24u64.to_le_bytes()).ok_or(-EFAULT)?;
    me.pt().copy_out(head_ptr, &(head as u64).to_le_bytes()).ok_or(-EFAULT)?;
    Ok(0)
}

/// スレッドが終わるか exec する: 持っている PI の futex を、待っているいちばん優先度の高いものにゆずる (Linux の exit_pi_state_list)
pub fn exit(tid: u32) {
    let owned: Vec<Key> = t().pi.iter().filter(|&(_, &o)| o == tid).map(|(&k, _)| k).collect();
    for k in owned {
        t().pi.remove(&k);
        let Some((_, at)) = top_pi(&k) else { continue };
        let new = t().slab[at as usize].tid;
        hand_over(k, at, new);
    }
    adjust(tid);
    // 終わるスレッドの待ちは、もう起こされない
    for at in 0..t().slab.len() as u32 {
        let e = &t().slab[at as usize];
        if e.id != 0 && e.tid == tid {
            remove(at);
        }
    }
}

/// 調べもの用 (/proc/strace に "kick PID"): tgid の futex で待っている (PI でない) スレッドをみな起こす。futex は
/// わけもなく起きてよい (待つ側が値を見なおす) ので、起こしが消えて眠りつづけているのかを確かめられる
pub fn kick(tgid: u32) -> usize {
    let mut n = 0;
    for at in 0..t().slab.len() as u32 {
        let e = &t().slab[at as usize];
        if e.id != 0 && !e.pi && proc::find_thread(e.tid).is_some_and(|p| p.tgid == tgid) {
            wake_entry(at);
            n += 1;
        }
    }
    n
}

/// シグナルで割り込まれたときのやり直しかた (ハンドラを呼ばなければ、SA_RESTART のハンドラのあとも、いつも。Linux の
/// 答え): LOCK_PI はいつもやり直す (ERESTARTNOINTR)、時間のある WAIT はハンドラが動けば EINTR、動かなければはじめの
/// 期限のまま (ERESTART_RESTARTBLOCK の futex_wait_restart)、ほかは SA_RESTART なら (ERESTARTSYS)
pub fn restart_kind(op: u64, timeout: usize) -> (bool, bool, bool) {
    let cmd = op & !FLAGS;
    match cmd {
        LOCK_PI | LOCK_PI2 => (true, true, true),
        WAIT | WAIT_BITSET if timeout != 0 => (true, false, false),
        _ => (true, true, false),
    }
}
