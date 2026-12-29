// System V のメッセージの列 (msgget、msgsnd、msgrcv、msgctl)。Linux の ipc/msg.c と同じ形と答え (CONFIG_SYSVIPC)。
// 列は IPC の namespace ごとの表 (shm.rs と同じ: CLONE_NEWIPC で番号も 0 から、namespace がなくなれば表ごと消える)。
// 送るほうは列がいっぱい (msg_qbytes をこえる) なら待ち (IPC_NOWAIT なら EAGAIN)、受けるほうは合うものがなければ待つ
// (IPC_NOWAIT なら ENOMSG)。送った人が、待っている人のうち合うものへじかに渡し、受けた人が、入るようになった人のものを来た順に列へ
// 入れて、その人だけを起こす (Linux の pipelined_send と ss_wakeup)。IPC_RMID は待っているものを EIDRM で起こす。
// /proc/sysvipc/msg は ipcs が読む
use crate::cell::Bkl;
use crate::ipc::{IPC_64, IPC_INFO, IPC_RMID, IPC_SET, IPC_STAT, Item, Line, Perm, Seat, Tables};
use crate::proc;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::Cell;

const EPERM: i64 = 1;
const E2BIG: i64 = 7;
const EAGAIN: i64 = 11;
const EFAULT: i64 = 14;
const ENOMSG: i64 = 42;

const IPC_NOWAIT: u64 = 0o4000;
const MSG_STAT: i64 = 11;
const MSG_INFO: i64 = 12;
const MSG_STAT_ANY: i64 = 13;
const MSG_NOERROR: u64 = 0o10000;
const MSG_EXCEPT: u64 = 0o20000;
const MSG_COPY: u64 = 0o40000;

const CAP_SYS_RESOURCE: u32 = 24;

/// Linux の既定 (msg_ctlmax、msg_ctlmnb、msg_ctlmni と MSGPOOL、MSGMAP、MSGTQL、MSGSSZ、MSGSEG)
pub const MSGMAX: usize = 8192;
pub const MSGMNB: usize = 16384;
pub const MSGMNI: usize = 32000;

struct Msg {
    mtype: i64,
    data: Vec<u8>,
}

struct Queue {
    perm: Perm,
    msgs: VecDeque<Msg>,
    cbytes: usize,
    qbytes: usize,
    stime: i64,
    rtime: i64,
    ctime: i64,
    /// さいごに送った / 受けたプロセス (本当の番号)
    lspid: u32,
    lrpid: u32,
    /// 受けるのを待つ人 (ほしい型ごとに、来た順) と、送るのを待つ人 (来た順)
    takers: BTreeMap<Want, Line<usize, Taker>>,
    givers: Line<usize, Giver>,
}

/// 受けるものの選びかた (Linux の convert_mode と testmsg): 型 0 は何でも、負はその絶対値までの型、正はその型
/// (MSG_EXCEPT ならその型でないもの)。待つ人の表の鍵なので、合う人を、みなを見ずに引ける
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Want {
    Any,
    Exact(i64),
    UpTo(u64),
    Except(i64),
}

impl Want {
    fn new(mtype: i64, flags: u64) -> Self {
        match mtype {
            0 => Want::Any,
            t if t < 0 => Want::UpTo(t.unsigned_abs()),
            t if flags & MSG_EXCEPT != 0 => Want::Except(t),
            t => Want::Exact(t),
        }
    }

    fn fits(self, mtype: i64) -> bool {
        match self {
            Want::Any => true,
            Want::Exact(t) => mtype == t,
            Want::UpTo(t) => mtype as u64 <= t,
            Want::Except(t) => mtype != t,
        }
    }
}

struct Taker {
    flags: u64,
    /// 受けられる大きさ
    size: usize,
    who: u32,
    seat: Seat<Msg>,
}

struct Giver {
    /// 送るもの (代わりに入れる人が取る)
    m: Cell<Option<Msg>>,
    size: usize,
    who: u32,
    seat: Seat<()>,
}

impl Item for Queue {
    fn perm(&self) -> &Perm {
        &self.perm
    }

    fn perm_mut(&mut self) -> &mut Perm {
        &mut self.perm
    }
}

impl Queue {
    /// size バイトのものが、いま入るか
    fn fits(&self, size: usize) -> bool {
        size + self.cbytes <= self.qbytes && self.msgs.len() < self.qbytes
    }

    /// 型 mtype のものを待っている人のうち、はじめに来た人を、列から外して
    fn taker(&mut self, mtype: i64) -> Option<Rc<Taker>> {
        let one = |w: Want| self.takers.get_key_value(&w);
        let upto = self.takers.range(Want::UpTo(mtype as u64)..=Want::UpTo(u64::MAX));
        let except = self.takers.range(Want::Except(i64::MIN)..).filter(|(w, _)| w.fits(mtype));
        let (&w, _) = one(Want::Any).into_iter().chain(one(Want::Exact(mtype))).chain(upto).chain(except).min_by_key(|(_, l)| l.0[0].0)?;
        let no = self.takers[&w].0[0].0;
        self.leave(w, no)
    }

    /// 受けるのを待つ人を外す (だれもいなくなった型は、表にのこさない)
    fn leave(&mut self, w: Want, no: usize) -> Option<Rc<Taker>> {
        let l = self.takers.get_mut(&w)?;
        let t = l.leave(no);
        if l.0.is_empty() {
            self.takers.remove(&w);
        }
        t
    }

    /// who の送る m を、待っている人のうち、はじめの合うものへ。いなければ列へ
    fn send(&mut self, m: Msg, who: u32) {
        (self.stime, self.lspid) = (now(), who);
        while let Some(t) = self.taker(m.mtype) {
            if m.data.len() <= t.size || t.flags & MSG_NOERROR != 0 {
                (self.rtime, self.lrpid) = (self.stime, t.who);
                return t.seat.answer(Ok(m));
            }
            t.seat.answer(Err(-E2BIG));
        }
        self.cbytes += m.data.len();
        self.msgs.push_back(m);
    }

    /// 空いた: 送るのを待つ人のうち、入るようになったものを、来た順に
    fn refill(&mut self) {
        let mut from = 0;
        while let Some(i) = self.givers.0[from..].iter().position(|(_, g)| self.fits(g.size)) {
            from += i;
            let g = self.givers.0.remove(from).1;
            g.m.take().into_iter().for_each(|m| self.send(m, g.who));
            g.seat.answer(Ok(()));
        }
    }
}

static TABLES: Bkl<Tables<Queue>> = Bkl::new(BTreeMap::new());

/// いまのプロセスの IPC の namespace の表。眠ったあと (ユーザーのメモリを写したあとも) は取りなおす: そのあいだに、ほかの
/// namespace ができたり消えたりすると動く
fn table() -> &'static mut crate::ipc::Table<Queue> {
    crate::ipc::Table::here(&TABLES)
}

fn now() -> i64 {
    (crate::timer::stamp_ns() / 1_000_000_000) as i64
}

/// msgget(key, flags) (Linux の ipcget: shmget と同じ順)
fn msgget(key: i32, flags: u64) -> Result<i64, i64> {
    let t = table();
    if let Some(id) = t.by_key(key, flags, |_| true)? {
        return Ok(id);
    }
    t.put(key, flags, MSGMNI, |perm| {
        crate::heap::keep(core::mem::size_of::<Queue>())?;
        Ok(Queue { perm, msgs: VecDeque::new(), cbytes: 0, qbytes: MSGMNB, stime: 0, rtime: 0, ctime: now(), lspid: 0, lrpid: 0, takers: BTreeMap::new(), givers: Line::new() })
    })
}

/// msgsnd(id, msgp, size, flags) (Linux の do_msgsnd: 大きさが MSGMAX をこえるか負なら EINVAL、mtype が 1 より小さければ
/// EINVAL、許しがなければ EACCES、入らなければ待つ (IPC_NOWAIT なら EAGAIN)、待つあいだに消されれば EIDRM)
fn msgsnd(id: i64, msgp: usize, size: i64, flags: u64) -> Result<i64, i64> {
    let pt = proc::current().pt();
    let mut mt = [0u8; 8];
    pt.copy_in(&mut mt, msgp).ok_or(-EFAULT)?;
    let mtype = i64::from_le_bytes(mt);
    if size < 0 || size as usize > MSGMAX || id < 0 {
        return Err(crate::why::inval());
    }
    if mtype < 1 {
        return Err(crate::why::inval());
    }
    crate::heap::keep(size as usize + core::mem::size_of::<Msg>())?;
    let mut data = alloc::vec![0u8; size as usize];
    pt.copy_in(&mut data, msgp + 8).ok_or(-EFAULT)?;
    let t = table();
    let idx = t.find(id)?;
    let q = t.items.get_mut(&idx).unwrap();
    q.perm.check(0o222)?;
    let m = Msg { mtype, data };
    let who = proc::current().tgid;
    if q.fits(m.data.len()) {
        q.send(m, who);
        return Ok(0);
    }
    if flags & IPC_NOWAIT != 0 {
        return Err(-EAGAIN);
    }
    let (no, me) = (crate::ipc::turn(), Rc::new(Giver { size: m.data.len(), m: Cell::new(Some(m)), who, seat: Seat::new() }));
    q.givers.join(no, me.clone());
    me.seat.wait(None, || _ = table().items.get_mut(&idx).and_then(|q| q.givers.leave(no)))?;
    Ok(0)
}

/// 受けるものを選ぶ (Linux の find_msg): 合うもののはじめのもの。その絶対値まで (負の型) なら、いちばん小さい型のもの (同じ型なら
/// はじめのもの)
fn pick(q: &Queue, w: Want) -> Option<usize> {
    let mut fit = q.msgs.iter().enumerate().filter(|(_, m)| w.fits(m.mtype));
    if let Want::UpTo(_) = w { fit.min_by_key(|(_, m)| m.mtype) } else { fit.next() }.map(|(i, _)| i)
}

/// msgrcv(id, msgp, size, mtype, flags) (Linux の do_msgrcv: id が負か大きさが負なら EINVAL、MSG_COPY はない (手本の
/// 設定に CHECKPOINT_RESTORE がない: ENOSYS)、許しがなければ EACCES、合うものが大きさより大きければ E2BIG (MSG_NOERROR なら
/// 切って渡す)、なければ待つ (IPC_NOWAIT なら ENOMSG))。答えは写した本文の長さ
fn msgrcv(id: i64, msgp: usize, size: i64, mtype: i64, flags: u64) -> Result<i64, i64> {
    if id < 0 || size < 0 {
        return Err(crate::why::inval());
    }
    if flags & MSG_COPY != 0 {
        if flags & MSG_EXCEPT != 0 || flags & IPC_NOWAIT == 0 {
            return Err(crate::why::inval());
        }
        return Err(-38);
    }
    let t = table();
    let idx = t.find(id)?;
    let q = t.items.get_mut(&idx).unwrap();
    q.perm.check(0o444)?;
    let (size, who, w) = (size as usize, proc::current().tgid, Want::new(mtype, flags));
    let m = if let Some(i) = pick(q, w) {
        if q.msgs[i].data.len() > size && flags & MSG_NOERROR == 0 {
            return Err(-E2BIG);
        }
        let m = q.msgs.remove(i).unwrap();
        q.cbytes -= m.data.len();
        (q.rtime, q.lrpid) = (now(), who);
        q.refill();
        m
    } else if flags & IPC_NOWAIT != 0 {
        return Err(-ENOMSG);
    } else {
        let (no, me) = (crate::ipc::turn(), Rc::new(Taker { flags, size, who, seat: Seat::new() }));
        q.takers.entry(w).or_insert_with(Line::new).join(no, me.clone());
        me.seat.wait(None, || _ = table().items.get_mut(&idx).and_then(|q| q.leave(w, no)))?
    };
    let n = m.data.len().min(size);
    let pt = proc::current().pt();
    pt.copy_out(msgp, &m.mtype.to_le_bytes()).ok_or(-EFAULT)?;
    pt.copy_out(msgp + 8, &m.data[..n]).ok_or(-EFAULT)?;
    Ok(n as i64)
}

/// struct msqid64_ds (120 バイト: ipc64_perm 48、stime、rtime、ctime、cbytes、qnum、qbytes、lspid、lrpid)
fn stat_bytes(q: &Queue) -> [u8; 120] {
    let mut b = [0u8; 120];
    q.perm.put(&mut b);
    let mut put = |o: usize, v: &[u8]| b[o..o + v.len()].copy_from_slice(v);
    put(48, &q.stime.to_le_bytes());
    put(56, &q.rtime.to_le_bytes());
    put(64, &q.ctime.to_le_bytes());
    put(72, &(q.cbytes as u64).to_le_bytes());
    put(80, &(q.msgs.len() as u64).to_le_bytes());
    put(88, &(q.qbytes as u64).to_le_bytes());
    put(96, &crate::ns::local_or_0(q.lspid).to_le_bytes());
    put(100, &crate::ns::local_or_0(q.lrpid).to_le_bytes());
    b
}

/// msgctl(id, cmd, buf) (Linux の ksys_msgctl)
fn msgctl(id: i64, cmd: i64, buf: usize) -> Result<i64, i64> {
    let cmd = cmd & !IPC_64;
    if cmd < 0 || id < 0 {
        return Err(crate::why::inval());
    }
    let t = table();
    match cmd {
        IPC_INFO | MSG_INFO => {
            // struct msginfo: msgpool、msgmap、msgmax、msgmnb、msgmni、msgssz、msgtql、msgseg (MSG_INFO は使っている列の数、
            // メッセージの数、バイト数)
            let (pool, map, tql) = if cmd == MSG_INFO {
                (t.items.len() as i32, t.items.values().map(|q| q.msgs.len()).sum::<usize>() as i32, t.items.values().map(|q| q.cbytes).sum::<usize>() as i32)
            } else {
                ((MSGMNI * MSGMNB / 1024) as i32, MSGMNB as i32, MSGMNB as i32)
            };
            let mut b = [0u8; 32];
            for (i, v) in [pool, map, MSGMAX as i32, MSGMNB as i32, MSGMNI as i32, 16, tql, 0xffff].iter().enumerate() {
                b[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
            }
            let last = t.top();
            proc::put_user(buf, &b)?;
            Ok(last)
        }
        MSG_STAT | MSG_STAT_ANY => {
            let q = t.items.get(&(id as usize)).ok_or_else(crate::why::inval)?;
            if cmd == MSG_STAT {
                q.perm.check(0o444)?;
            }
            let at = q.perm.id(id as usize);
            proc::put_user(buf, &stat_bytes(q))?;
            Ok(at)
        }
        IPC_STAT => {
            let idx = t.find(id)?;
            let q = &t.items[&idx];
            q.perm.check(0o444)?;
            proc::put_user(buf, &stat_bytes(q))?;
            Ok(0)
        }
        IPC_SET => {
            let mut b = [0u8; 120];
            proc::current().pt().copy_in(&mut b, buf).ok_or(-EFAULT)?;
            let t = table();
            let idx = t.find(id)?;
            let q = t.items.get_mut(&idx).unwrap();
            q.perm.control()?;
            let qbytes = u64::from_le_bytes(b[88..96].try_into().unwrap()) as usize;
            if qbytes > MSGMNB && !crate::cred::current().capable(CAP_SYS_RESOURCE) {
                return Err(-EPERM);
            }
            q.perm.update(&b)?;
            q.qbytes = qbytes;
            q.ctime = now();
            // 入るようになったかもしれない
            q.refill();
            Ok(0)
        }
        IPC_RMID => {
            let idx = t.find(id)?;
            t.items[&idx].perm.control()?;
            if let Some(q) = t.take(idx) {
                crate::ipc::dismiss(q.takers.values().flat_map(|l| &l.0).map(|t| &t.1.seat));
                crate::ipc::dismiss(q.givers.0.iter().map(|g| &g.1.seat));
            }
            Ok(0)
        }
        _ => Err(crate::why::inval()),
    }
}

/// /proc/sysvipc/msg (Linux の sysvipc_msg_proc_show の形)
pub fn proc_text() -> Result<alloc::string::String, i64> {
    let t = table();
    let mut s = alloc::string::String::from("       key      msqid perms      cbytes       qnum lspid lrpid   uid   gid  cuid  cgid      stime      rtime      ctime\n");
    for (&idx, q) in &t.items {
        let [uid, gid, cuid, cgid] = q.perm.ids();
        crate::heap::line(&mut s, format_args!("{:>10} {:>10}  {:>4o}  {:>10} {:>10} {:>5} {:>5} {:>5} {:>5} {:>5} {:>5} {:>10} {:>10} {:>10}\n",
            q.perm.key,
            q.perm.id(idx),
            q.perm.mode,
            q.cbytes,
            q.msgs.len(),
            crate::ns::local_or_0(q.lspid),
            crate::ns::local_or_0(q.lrpid),
            uid,
            gid,
            cuid,
            cgid,
            q.stime,
            q.rtime,
            q.ctime
        ))?;
    }
    Ok(s)
}

/// なくなった IPC の namespace の列を 1 つ捨てる (ipc.rs)
pub fn shed_one(ns: u64) -> bool {
    crate::ipc::Table::shed_one(&TABLES, ns)
}

/// システムコール (main.rs が syscall::register で置く。Linux の ipc/msg.c、CONFIG_SYSVIPC)
pub const SYSCALLS: &[u64] = {
    use crate::syscall::nr::*;
    &[MSGGET, MSGCTL, MSGRCV, MSGSND]
};

pub fn sys(n: u64, a: &[u64; 6]) -> Result<i64, i64> {
    use crate::syscall::nr::*;
    match n {
        MSGGET => msgget(a[0] as i32, a[1] as u32 as u64),
        MSGCTL => msgctl(a[0] as i32 as i64, a[1] as i32 as i64, a[2] as usize),
        MSGSND => msgsnd(a[0] as i32 as i64, a[1] as usize, a[2] as i64, a[3] as u32 as u64),
        MSGRCV => msgrcv(a[0] as i32 as i64, a[1] as usize, a[2] as i64, a[3] as i64, a[4] as u32 as u64),
        _ => Err(-38),
    }
}
