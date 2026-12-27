// System V のセマフォ (semget、semctl、semop、semtimedop)。Linux の ipc/sem.c と同じ形と答え (CONFIG_SYSVIPC)。
// 組 (set) は IPC の namespace ごとの表 (shm.rs、msg.rs と同じ)。semop はみなできるときだけみなする (できなければ何も
// せずに待つ: IPC_NOWAIT なら EAGAIN、semtimedop の時間切れも EAGAIN)。値が変わったら、変えた人が、待っている人のうちできるように
// なったものを、来た順に代わりにしてから、その人だけ起こす (settle。Linux の update_queue): あとから来た人に横から取られず、
// 何千人が待っていても、できない人は眠ったまま。GETNCNT と GETZCNT は、待っているものを止めた操作 (Linux の q->blocking) で数える。
// SEM_UNDO の戻し (semadj) はプロセス (スレッドグループ) ごとに持ち、終わるとき (proc の exit のフック) に足す。SETVAL と
// SETALL はその値の戻しを消す。fork した子は持たない。/proc/sysvipc/sem は ipcs が読む
use crate::cell::Bkl;
use crate::ipc::{IPC_64, IPC_INFO, IPC_RMID, IPC_SET, IPC_STAT, Item, Line, Perm, Seat, Tables};
use crate::proc;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::Cell;

const E2BIG: i64 = 7;
const EAGAIN: i64 = 11;
const EFAULT: i64 = 14;
const EFBIG: i64 = 27;
const ERANGE: i64 = 34;
const EIDRM: i64 = 43;

const IPC_NOWAIT: i16 = 0o4000;
const SEM_UNDO: i16 = 0x1000;
const GETPID: i64 = 11;
const GETVAL: i64 = 12;
const GETALL: i64 = 13;
const GETNCNT: i64 = 14;
const GETZCNT: i64 = 15;
const SETVAL: i64 = 16;
const SETALL: i64 = 17;
const SEM_STAT: i64 = 18;
const SEM_INFO: i64 = 19;
const SEM_STAT_ANY: i64 = 20;

/// Linux の既定 (sem_ctls: SEMMSL、SEMMNS、SEMOPM、SEMMNI と SEMVMX、SEMAEM、SEMUME、SEMMNU、SEMMAP、SEMUSZ)
pub const SEMMSL: i64 = 32000;
pub const SEMMNI: usize = 32000;
pub const SEMMNS: i64 = SEMMNI as i64 * SEMMSL;
pub const SEMOPM: usize = 500;
const SEMVMX: i32 = 32767;
const SEMAEM: i32 = SEMVMX;

#[derive(Clone, Copy, Default)]
struct Sem {
    val: i32,
    /// さいごに変えたプロセス (本当の番号: GETPID)
    pid: u32,
}

struct Set {
    perm: Perm,
    sems: Vec<Sem>,
    otime: i64,
    ctime: i64,
    /// 組ごとにちがう番号 (番号 idx は使いまわすので)
    tag: usize,
    /// 待っている人: (止めた操作のセマフォ, 来た順の番号) の順
    waiters: Line<(u16, usize), Waiter>,
    /// SEM_UNDO の戻し (UNDO) をこの組に持つスレッドグループ (番号の順)
    undoers: Vec<u32>,
}

/// 操作 1 つ (struct sembuf)
type Op = (u16, i16, i16);

struct Waiter {
    ops: Vec<Op>,
    /// スレッドグループ
    who: u32,
    /// いまの止めた操作のセマフォと、それが 0 を待つか
    stop: Cell<(u16, bool)>,
    seat: Seat<()>,
}

impl Item for Set {
    fn perm(&self) -> &Perm {
        &self.perm
    }

    fn perm_mut(&mut self) -> &mut Perm {
        &mut self.perm
    }
}

/// 組がなくなった (IPC_RMID か、namespace ごと): 戻しを忘れる
impl Drop for Set {
    fn drop(&mut self) {
        self.undoers.iter().for_each(|&w| _ = UNDO.get().remove(&(w, self.tag)));
    }
}

static TABLES: Bkl<Tables<Set>> = Bkl::new(BTreeMap::new());
/// SEM_UNDO の戻し: (スレッドグループ, 組の tag) から、組のある namespace と番号、セマフォごとの足す値
static UNDO: Bkl<BTreeMap<(u32, usize), (u64, usize, Vec<i16>)>> = Bkl::new(BTreeMap::new());

/// kcmp の KCMP_SYSVSEM: SEM_UNDO の戻しを持っていれば、そのスレッドグループの印 (0 でない)。なければ 0 (Linux の
/// sysvsem.undo_list: semop で SEM_UNDO を使うまではない)
pub fn undo_id(tgid: u32) -> usize {
    if UNDO.get().range((tgid, 0)..=(tgid, usize::MAX)).next().is_some() { tgid as usize + 1 } else { 0 }
}

fn table() -> &'static mut crate::ipc::Table<Set> {
    crate::ipc::Table::here(&TABLES)
}

/// namespace ns の idx 番の組が、まだ tag のものなら
fn set(ns: u64, idx: usize, tag: usize) -> Option<&'static mut Set> {
    TABLES.get().get_mut(&ns)?.items.get_mut(&idx).filter(|s| s.tag == tag)
}

fn now() -> i64 {
    (crate::timer::stamp_ns() / 1_000_000_000) as i64
}

/// 組 s のセマフォ num の戻しを、みなのプロセスから消す (num が None なら組のものみな: SETALL と IPC_RMID)
fn clear_undo(s: &Set, num: Option<usize>) {
    for (_, _, adj) in s.undoers.iter().filter_map(|&w| UNDO.get().get_mut(&(w, s.tag))) {
        match num {
            Some(n) => adj[n] = 0,
            None => adj.fill(0),
        }
    }
}

/// 組の、look のセマフォの値が変わった: そこで待っている人のうち、いまできるものを、来た順に代わりにして起こす (Linux の do_smart_update)。
/// それで足した・0 にしたセマフォも見る。長ければ大きなロックをゆずる (何も借りていないところで呼ぶ)
fn settle(ns: u64, idx: usize, tag: usize, mut look: Vec<u16>) {
    let mut n = 0;
    while let Some(k) = look.pop() {
        let mut from = 0;
        loop {
            n += 1;
            if n % 128 == 0 {
                proc::give_way();
            }
            let Some(s) = set(ns, idx, tag) else { return };
            let i = s.waiters.at((k, from));
            let Some((at, w)) = s.waiters.0.get(i).filter(|x| x.0.0 == k).cloned() else { break };
            from = at.1 + 1;
            match try_ops(&mut s.sems, &w.ops, w.who, tag) {
                Ok(Some(stop)) => {
                    w.stop.set(stop);
                    if stop.0 != k {
                        s.waiters.0.remove(i);
                        s.waiters.join((stop.0, at.1), w);
                    }
                }
                r => {
                    s.waiters.0.remove(i);
                    if r.is_ok() {
                        s.otime = now();
                        // 足したもの (へらしたいものが待つ) と、0 になったもの (0 を待つものがいる)
                        for o in w.ops.iter().filter(|o| o.1 > 0 || o.1 < 0 && s.sems[o.0 as usize].val == 0) {
                            if !look.contains(&o.0) {
                                look.push(o.0);
                            }
                        }
                    }
                    w.seat.answer(r.map(|_| ()));
                }
            }
        }
    }
}

/// semget(key, nsems, flags) (Linux の ksys_semget: nsems が 0..SEMMSL の外なら EINVAL。あるものは IPC_CREAT | IPC_EXCL で
/// EEXIST、nsems があるものより多ければ EINVAL、それから許し。作るのは nsems が 0 なら EINVAL)
fn semget(key: i32, nsems: i64, flags: u64) -> Result<i64, i64> {
    if !(0..=SEMMSL).contains(&nsems) {
        return Err(crate::why::inval());
    }
    let t = table();
    if let Some(id) = t.by_key(key, flags, |s| nsems as usize <= s.sems.len())? {
        return Ok(id);
    }
    if nsems == 0 {
        return Err(crate::why::inval());
    }
    // プロセスが終わってものこる。32000 こなら 256 KB のひとかたまり
    crate::heap::keep(nsems as usize * core::mem::size_of::<Sem>() + core::mem::size_of::<Set>())?;
    let mut sems = Vec::new();
    crate::heap::room_in(&mut sems, nsems as usize)?;
    sems.resize(nsems as usize, Sem::default());
    t.put(key, flags, SEMMNI, |perm| Ok(Set { perm, sems, otime: 0, ctime: now(), tag: crate::ipc::turn(), waiters: Line::new(), undoers: Vec::new() }))
}

/// struct semid64_ds (88 バイト: ipc64_perm 48、otime、ctime、nsems)
fn stat_bytes(s: &Set) -> [u8; 88] {
    let mut b = [0u8; 88];
    s.perm.put(&mut b);
    let mut put = |o: usize, v: &[u8]| b[o..o + v.len()].copy_from_slice(v);
    put(48, &s.otime.to_le_bytes());
    put(56, &s.ctime.to_le_bytes());
    put(64, &(s.sems.len() as u64).to_le_bytes());
    b
}

/// semctl(id, num, cmd, arg) (Linux の ksys_semctl)
fn semctl(id: i64, num: i64, cmd: i64, arg: u64) -> Result<i64, i64> {
    let cmd = cmd & !IPC_64;
    if id < 0 {
        return Err(crate::why::inval());
    }
    let t = table();
    let ns = crate::ns::ipc();
    let me = proc::current().tgid;
    let buf = arg as usize;
    match cmd {
        IPC_INFO | SEM_INFO => {
            // struct seminfo: semmap、semmni、semmns、semmnu、semmsl、semopm、semume、semusz、semvmx、semaem (SEM_INFO は
            // semusz が使っている組の数、semaem がセマフォの数)
            let (usz, aem) = if cmd == SEM_INFO { (t.items.len() as i32, t.items.values().map(|s| s.sems.len()).sum::<usize>() as i32) } else { (20, SEMAEM) };
            let mut b = [0u8; 40];
            for (i, v) in [SEMMNS as i32, SEMMNI as i32, SEMMNS as i32, SEMMNS as i32, SEMMSL as i32, SEMOPM as i32, SEMOPM as i32, usz, SEMVMX, aem].iter().enumerate() {
                b[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
            }
            let last = t.top();
            proc::put_user(buf, &b)?;
            Ok(last)
        }
        SEM_STAT | SEM_STAT_ANY => {
            let s = t.items.get(&(id as usize)).ok_or_else(crate::why::inval)?;
            if cmd == SEM_STAT {
                s.perm.check(0o444)?;
            }
            let at = s.perm.id(id as usize);
            proc::put_user(buf, &stat_bytes(s))?;
            Ok(at)
        }
        IPC_STAT => {
            let idx = t.find(id)?;
            let s = &t.items[&idx];
            s.perm.check(0o444)?;
            proc::put_user(buf, &stat_bytes(s))?;
            Ok(0)
        }
        SETVAL => {
            let v = arg as i32;
            if !(0..=SEMVMX).contains(&v) {
                return Err(-ERANGE);
            }
            let idx = t.find(id)?;
            let s = t.items.get_mut(&idx).unwrap();
            if num < 0 || num as usize >= s.sems.len() {
                return Err(crate::why::inval());
            }
            s.perm.check(0o222)?;
            clear_undo(s, Some(num as usize));
            s.sems[num as usize] = Sem { val: v, pid: me };
            s.ctime = now();
            settle(ns, idx, s.tag, alloc::vec![num as u16]);
            Ok(0)
        }
        GETALL | SETALL | GETVAL | GETPID | GETNCNT | GETZCNT => {
            let idx = t.find(id)?;
            let s = t.items.get_mut(&idx).unwrap();
            let n = s.sems.len();
            s.perm.check(if cmd == SETALL { 0o222 } else { 0o444 })?;
            match cmd {
                GETALL => {
                    let b: Vec<u8> = s.sems.iter().flat_map(|x| (x.val as u16).to_le_bytes()).collect();
                    proc::put_user(buf, &b)?;
                    return Ok(0);
                }
                SETALL => {
                    let tag = s.tag;
                    let mut b = alloc::vec![0u8; n * 2];
                    proc::current().pt().copy_in(&mut b, buf).ok_or(-EFAULT)?;
                    // 写すあいだに消されていないか
                    let s = set(ns, idx, tag).ok_or(-EIDRM)?;
                    let vals: Vec<i32> = b.chunks(2).map(|c| u16::from_le_bytes([c[0], c[1]]) as i32).collect();
                    if vals.iter().any(|&v| v > SEMVMX) {
                        return Err(-ERANGE);
                    }
                    clear_undo(s, None);
                    for (x, v) in s.sems.iter_mut().zip(vals) {
                        *x = Sem { val: v, pid: me };
                    }
                    s.ctime = now();
                    let mut look: Vec<u16> = s.waiters.0.iter().map(|x| x.0.0).collect();
                    look.dedup();
                    settle(ns, idx, tag, look);
                    return Ok(0);
                }
                _ => {}
            }
            if num < 0 || num as usize >= n {
                return Err(crate::why::inval());
            }
            let k = num as usize;
            Ok(match cmd {
                GETVAL => s.sems[k].val as i64,
                GETPID => crate::ns::local_or_0(s.sems[k].pid) as i64,
                _ => s.waiters.0.iter().filter(|(_, w)| w.stop.get() == (k as u16, cmd == GETZCNT)).count() as i64,
            })
        }
        IPC_SET => {
            let mut b = [0u8; 88];
            proc::current().pt().copy_in(&mut b, buf).ok_or(-EFAULT)?;
            let t = table();
            let idx = t.find(id)?;
            let s = t.items.get_mut(&idx).unwrap();
            s.perm.control()?;
            s.perm.update(&b)?;
            s.ctime = now();
            Ok(0)
        }
        IPC_RMID => {
            let idx = t.find(id)?;
            t.items[&idx].perm.control()?;
            if let Some(s) = t.take(idx) {
                crate::ipc::dismiss(s.waiters.0.iter().map(|w| &w.1.seat));
            }
            Ok(0)
        }
        _ => Err(crate::why::inval()),
    }
}

/// 操作をみなためす (Linux の perform_atomic_semop): できればして Ok(None)、待つなら Ok(Some((止めた操作のセマフォ, 0 を待つか)))、
/// IPC_NOWAIT なら EAGAIN、値が SEMVMX をこえるか、戻しが SEMAEM をこえれば ERANGE。しなければ、とちゅうまでしたものは戻す
fn try_ops(sems: &mut [Sem], ops: &[Op], who: u32, tag: usize) -> Result<Option<(u16, bool)>, i64> {
    let mut adj = if ops.iter().any(|o| o.2 & SEM_UNDO != 0) { UNDO.get().get_mut(&(who, tag)).map(|u| &mut u.2) } else { None };
    for (i, &(num, op, flg)) in ops.iter().enumerate() {
        let k = num as usize;
        let val = sems[k].val + op as i32;
        let undo = adj.as_ref().filter(|_| flg & SEM_UNDO != 0).map_or(0, |a| a[k] as i32 - op as i32);
        let stop = if (op == 0 && val != 0) || val < 0 {
            if flg & IPC_NOWAIT != 0 { Err(-EAGAIN) } else { Ok(Some((num, op == 0))) }
        } else if val > SEMVMX || !(-SEMAEM - 1..=SEMAEM).contains(&undo) {
            Err(-ERANGE)
        } else {
            sems[k].val = val;
            if let Some(a) = adj.as_mut().filter(|_| flg & SEM_UNDO != 0) {
                a[k] = undo as i16;
            }
            continue;
        };
        for &(num, op, flg) in ops[..i].iter().rev() {
            sems[num as usize].val -= op as i32;
            if let Some(a) = adj.as_mut().filter(|_| flg & SEM_UNDO != 0) {
                a[num as usize] = (a[num as usize] as i32 + op as i32) as i16;
            }
        }
        return stop;
    }
    for o in ops {
        sems[o.0 as usize].pid = who;
    }
    Ok(None)
}

/// semop と semtimedop (Linux の do_semtimedop: nsops が 1 より小さいか id が負なら EINVAL、SEMOPM をこえれば E2BIG、
/// 時間がおかしければ EINVAL、セマフォの番号が組の外なら EFBIG、許しがなければ EACCES)
fn semtimedop(id: i64, sops: usize, nsops: i64, timeout: usize) -> Result<i64, i64> {
    if nsops < 1 || id < 0 {
        return Err(crate::why::inval());
    }
    if nsops as usize > SEMOPM {
        return Err(-E2BIG);
    }
    let pt = proc::current().pt();
    let mut b = alloc::vec![0u8; nsops as usize * 6];
    pt.copy_in(&mut b, sops).ok_or(-EFAULT)?;
    let ops: Vec<(u16, i16, i16)> =
        b.chunks(6).map(|c| (u16::from_le_bytes([c[0], c[1]]), i16::from_le_bytes([c[2], c[3]]), i16::from_le_bytes([c[4], c[5]]))).collect();
    let deadline = if timeout != 0 {
        let mut tb = [0u8; 16];
        pt.copy_in(&mut tb, timeout).ok_or(-EFAULT)?;
        let (sec, ns) = (i64::from_le_bytes(tb[..8].try_into().unwrap()), i64::from_le_bytes(tb[8..].try_into().unwrap()));
        if sec < 0 || !(0..1_000_000_000).contains(&ns) {
            return Err(crate::why::inval());
        }
        Some(proc::timeout_ticks((sec as u64).saturating_mul(1_000_000_000).saturating_add(ns as u64)).max(crate::timer::ticks() + 1))
    } else {
        None
    };
    let max = ops.iter().map(|o| o.0).max().unwrap_or(0);
    let undos = ops.iter().any(|o| o.2 & SEM_UNDO != 0);
    let alter = ops.iter().any(|o| o.1 != 0);
    let t = table();
    let idx = t.find(id)?;
    let s = &t.items[&idx];
    if max as usize >= s.sems.len() {
        return Err(-EFBIG);
    }
    s.perm.check(if alter { 0o222 } else { 0o444 })?;
    let tag = s.tag;
    let ns = crate::ns::ipc();
    let who = proc::current().tgid;
    let s = t.items.get_mut(&idx).unwrap();
    if undos && let Err(at) = s.undoers.binary_search(&who) {
        // (大きな組なら 64 KB。プロセスが終わるまで)
        let mut adj = Vec::new();
        crate::heap::room_in(&mut adj, s.sems.len())?;
        adj.resize(s.sems.len(), 0);
        s.undoers.insert(at, who);
        UNDO.get().insert((who, tag), (ns, idx, adj));
    }
    let Some(stop) = try_ops(&mut s.sems, &ops, who, tag)? else {
        s.otime = now();
        if alter {
            settle(ns, idx, tag, ops.iter().filter(|o| o.1 != 0).map(|o| o.0).collect());
        }
        return Ok(0);
    };
    let no = crate::ipc::turn();
    let me = Rc::new(Waiter { ops, who, stop: Cell::new(stop), seat: Seat::new() });
    s.waiters.join((stop.0, no), me.clone());
    // (やめるとき、組はまだある: なくなれば、先に EIDRM の答えが来ている)
    me.seat.wait(deadline, || _ = set(ns, idx, tag).and_then(|s| s.waiters.leave((me.stop.get().0, no))))?;
    Ok(0)
}

/// プロセス (スレッドグループ) が終わる: SEM_UNDO の戻しを足す (Linux の exit_sem: 0 より小さくなるなら 0、SEMVMX で止める)
pub fn exit(tgid: u32) {
    // 1 つずつ (とちゅうで大きなロックをゆずるので。そのあいだに SETALL や IPC_RMID が来れば、のこりは消える)
    while let Some(&k) = UNDO.get().range((tgid, 0)..=(tgid, usize::MAX)).next().map(|x| x.0) {
        proc::give_way();
        let Some((ns, idx, adj)) = UNDO.get().remove(&k) else { continue };
        let Some(s) = set(ns, idx, k.1) else { continue };
        s.undoers.retain(|&w| w != tgid);
        let mut look = Vec::new();
        for (i, &a) in adj.iter().enumerate().filter(|a| *a.1 != 0) {
            let x = &mut s.sems[i];
            *x = Sem { val: (x.val + a as i32).clamp(0, SEMVMX), pid: tgid };
            look.push(i as u16);
        }
        s.otime = now();
        settle(ns, idx, k.1, look);
    }
}

/// /proc/sysvipc/sem (Linux の sysvipc_sem_proc_show の形)
pub fn proc_text() -> Result<alloc::string::String, i64> {
    let t = table();
    let mut s = alloc::string::String::from("       key      semid perms      nsems   uid   gid  cuid  cgid      otime      ctime\n");
    for (&idx, g) in &t.items {
        let [uid, gid, cuid, cgid] = g.perm.ids();
        crate::heap::line(&mut s, format_args!("{:>10} {:>10}  {:>4o} {:>10} {:>5} {:>5} {:>5} {:>5} {:>10} {:>10}\n", g.perm.key, g.perm.id(idx), g.perm.mode, g.sems.len(), uid, gid, cuid, cgid, g.otime, g.ctime))?;
    }
    Ok(s)
}

/// なくなった IPC の namespace の組を 1 つ捨てる (ipc.rs)
pub fn shed_one(ns: u64) -> bool {
    crate::ipc::Table::shed_one(&TABLES, ns)
}

/// システムコール (main.rs が syscall::register で置く。Linux の ipc/sem.c、CONFIG_SYSVIPC)
pub const SYSCALLS: &[u64] = {
    use crate::syscall::nr::*;
    &[SEMGET, SEMCTL, SEMTIMEDOP, SEMOP]
};

pub fn sys(n: u64, a: &[u64; 6]) -> Result<i64, i64> {
    use crate::syscall::nr::*;
    match n {
        SEMGET => semget(a[0] as i32, a[1] as i32 as i64, a[2] as u32 as u64),
        SEMCTL => semctl(a[0] as i32 as i64, a[1] as i32 as i64, a[2] as i32 as i64, a[3]),
        SEMOP => semtimedop(a[0] as i32 as i64, a[1] as usize, a[2] as i64, 0),
        SEMTIMEDOP => semtimedop(a[0] as i32 as i64, a[1] as usize, a[2] as i64, a[3] as usize),
        _ => Err(-38),
    }
}
