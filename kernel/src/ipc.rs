// System V の IPC (shm.rs、msg.rs、sem.rs) の、どれも同じところ: 持ち主と許し (Linux の ipc/util.c の kern_ipc_perm)、番号と鍵の表
// (ipc_ids)、待つ席。
// 番号はみな外の (はじめのユーザーの namespace の) もので持ち、見せるときと受けるときに、見る人の namespace の番号に直す。
// 力 (CAP_IPC_OWNER と CAP_SYS_ADMIN) は、その IPC の namespace を作ったユーザーの namespace のもの: 自分で作った中 (コンテナ) の
// root は、中のみなのものを使えて、外のものには使えない
use crate::cell::Bkl;
use crate::cred::{self, CAP_SYS_ADMIN};
use crate::{ns, proc};
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::Cell;

const EPERM: i64 = 1;
const ENOENT: i64 = 2;
const EINTR: i64 = 4;
const EAGAIN: i64 = 11;
const EACCES: i64 = 13;
const EEXIST: i64 = 17;
const ENOSPC: i64 = 28;
const EIDRM: i64 = 43;
const EOVERFLOW: i64 = 75;
const CAP_IPC_OWNER: u32 = 15;

pub const IPC_PRIVATE: i32 = 0;
pub const IPC_CREAT: u64 = 0o1000;
pub const IPC_EXCL: u64 = 0o2000;
pub const IPC_RMID: i64 = 0;
pub const IPC_SET: i64 = 1;
pub const IPC_STAT: i64 = 2;
pub const IPC_INFO: i64 = 3;
/// 古い形と分ける印 (musl や glibc が足すことがある。aarch64 はいつも 64 の形)
pub const IPC_64: i64 = 0x100;
/// 番号 = seq << 15 | 表の位置 (Linux の IPCMNI_SHIFT)
const SEQ_SHIFT: u32 = 15;
const MIN_CYCLE: usize = 64;

pub struct Perm {
    pub key: i32,
    pub seq: u16,
    pub mode: u32,
    uid: u32,
    gid: u32,
    cuid: u32,
    cgid: u32,
}

/// uid と gid が、いまの IPC の namespace の持ち主のユーザーの namespace に写っているか。写っていなければ EOVERFLOW (Linux 7.5 の
/// kuid_has_mapping: 前は、中からは 65534 に見えるものができた)
fn mapped(uid: u32, gid: u32) -> Result<(), i64> {
    if ns::ipc_maps(uid, gid) { Ok(()) } else { Err(-EOVERFLOW) }
}

impl Perm {
    /// 作る (持ち主は、いまの人。ipcget_new)
    pub fn new(key: i32, seq: u16, flags: u64) -> Perm {
        let c = cred::current();
        Perm { key, seq, mode: (flags & 0o777) as u32, uid: c.euid, gid: c.egid, cuid: c.euid, cgid: c.egid }
    }

    /// 表の位置 idx にあるものの番号
    pub fn id(&self, idx: usize) -> i64 {
        (((self.seq as i32) << SEQ_SHIFT) + idx as i32) as i64
    }

    /// いまの人が作ってよいか (あふれや大きさより先に)
    pub fn may_create() -> Result<(), i64> {
        let c = cred::current();
        mapped(c.euid, c.egid)
    }

    /// Linux の ipcperms: flag の rwx (持ち主・組・ほかのどれでも) を、持ち主 (cuid か uid) なら上の 3 つ、組なら中の 3 つ、
    /// ほかは下の 3 つでくらべる。足りなければ CAP_IPC_OWNER。なければ EACCES
    pub fn check(&self, flag: u32) -> Result<(), i64> {
        let c = cred::current();
        let want = ((flag >> 6) | (flag >> 3) | flag) & 7;
        let mut have = self.mode;
        if self.mine() {
            have >>= 6;
        } else if c.in_group(self.cgid) || c.in_group(self.gid) {
            have >>= 3;
        }
        if want & !have & 7 == 0 || Self::capable(CAP_IPC_OWNER) { Ok(()) } else { Err(-EACCES) }
    }

    /// 持ち主か、作った人か
    pub fn mine(&self) -> bool {
        let c = cred::current();
        c.euid == self.cuid || c.euid == self.uid
    }

    /// いまの IPC の namespace に cap の力を持つか (ns_capable(ns->user_ns, cap))
    pub fn capable(cap: u32) -> bool {
        ns::ipc_may(cap)
    }

    /// IPC_SET と IPC_RMID を許すか (Linux の ipcctl_obtain_check: 持ち主か作った人か CAP_SYS_ADMIN)
    pub fn control(&self) -> Result<(), i64> {
        if self.mine() || Self::capable(CAP_SYS_ADMIN) { Ok(()) } else { Err(-EPERM) }
    }

    /// IPC_SET の ipc64_perm (b のはじめ) の持ち主と組と mode に変える (ipc_update_perm)。番号は呼んだ人の namespace のもので、
    /// 地図にないものと -1 は EINVAL
    pub fn update(&mut self, b: &[u8]) -> Result<(), i64> {
        let w = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        let (uid, gid) = (ns::take_uid(w(4))?, ns::take_gid(w(8))?);
        mapped(uid, gid)?;
        (self.uid, self.gid) = (uid, gid);
        self.mode = (self.mode & !0o777) | (w(20) & 0o777);
        Ok(())
    }

    /// uid、gid、cuid、cgid を、見る人の番号で (from_kuid_munged)
    pub fn ids(&self) -> [u32; 4] {
        [ns::show_uid(self.uid), ns::show_gid(self.gid), ns::show_uid(self.cuid), ns::show_gid(self.cgid)]
    }

    /// struct ipc64_perm (asm-generic: key、uid、gid、cuid、cgid、mode、seq) を b のはじめに
    pub fn put(&self, b: &mut [u8]) {
        b[..4].copy_from_slice(&self.key.to_le_bytes());
        for (i, v) in self.ids().iter().chain([&self.mode]).enumerate() {
            b[4 + i * 4..8 + i * 4].copy_from_slice(&v.to_le_bytes());
        }
        b[24..26].copy_from_slice(&self.seq.to_le_bytes());
    }
}

/// 表に入るもの (shm のかたまり、msg の列、sem の組)
pub trait Item {
    fn perm(&self) -> &Perm;
    fn perm_mut(&mut self) -> &mut Perm;
}

/// IPC の namespace 1 つの表 (Linux の struct ipc_ids)
pub struct Table<T> {
    pub items: BTreeMap<usize, T>,
    /// 鍵 (IPC_PRIVATE でないもの) から位置
    keys: BTreeMap<i32, usize>,
    /// さいごに配った位置
    last: Option<usize>,
    seq: u16,
}

/// IPC の namespace の番号ごとの表
pub type Tables<T> = BTreeMap<u64, Table<T>>;

impl<T: Item> Table<T> {
    /// いまのプロセスの IPC の namespace の表
    pub fn here(all: &'static Bkl<Tables<T>>) -> &'static mut Table<T> {
        all.get().entry(ns::ipc()).or_insert_with(|| Table { items: BTreeMap::new(), keys: BTreeMap::new(), last: None, seq: 0 })
    }

    /// 番号から位置 (なければ、または古い番号なら EINVAL)
    pub fn find(&self, id: i64) -> Result<usize, i64> {
        let idx = id as usize & ((1 << SEQ_SHIFT) - 1);
        self.items.get(&idx).filter(|x| x.perm().id(idx) == id).map(|_| idx).ok_or_else(crate::why::inval)
    }

    /// 鍵のものの番号 (Linux の ipcget の順: なければ IPC_CREAT で作る (なければ ENOENT)、あれば IPC_CREAT | IPC_EXCL で EEXIST、
    /// fits でなければ EINVAL、許しがなければ EACCES)。新しく作るなら None (IPC_PRIVATE はいつも)
    pub fn by_key(&self, key: i32, flags: u64, fits: impl Fn(&T) -> bool) -> Result<Option<i64>, i64> {
        if let Some(&idx) = self.keys.get(&key) {
            if flags & IPC_CREAT != 0 && flags & IPC_EXCL != 0 {
                return Err(-EEXIST);
            }
            let x = &self.items[&idx];
            if !fits(x) {
                return Err(crate::why::inval());
            }
            x.perm().check((flags & 0o777) as u32)?;
            return Ok(Some(x.perm().id(idx)));
        }
        if key != IPC_PRIVATE && flags & IPC_CREAT == 0 {
            return Err(-ENOENT);
        }
        Perm::may_create()?;
        Ok(None)
    }

    /// from から to の前までの、はじめの空き
    fn gap(&self, from: usize, to: usize) -> Option<usize> {
        let mut at = from;
        for &i in self.items.range(from..to).map(|x| x.0) {
            if i != at {
                break;
            }
            at += 1;
        }
        (at < to).then_some(at)
    }

    /// 新しいものを置いて、その番号を返す (max こまで: こえれば ENOSPC)。位置は、前に配ったものの次から、空いているもの
    /// (ipc_idr_alloc の idr_alloc_cyclic: 回る幅は max(使っている数 * 3 / 2, 64)。0 に戻ったら seq を進める)
    pub fn put(&mut self, key: i32, flags: u64, max: usize, item: impl FnOnce(Perm) -> Result<T, i64>) -> Result<i64, i64> {
        if self.items.len() >= max {
            return Err(-ENOSPC);
        }
        let span = (self.items.len() * 3 / 2).max(MIN_CYCLE).min(max);
        let start = self.last.map_or(0, |l| (l + 1) % span);
        let idx = self.gap(start, span).or_else(|| self.gap(0, start)).ok_or(-ENOSPC)?;
        let round = self.last.is_some_and(|l| idx <= l);
        let seq = self.seq.wrapping_add(round as u16);
        let x = item(Perm::new(key, seq, flags))?;
        (self.last, self.seq) = (Some(idx), seq);
        if key != IPC_PRIVATE {
            self.keys.insert(key, idx);
        }
        let id = x.perm().id(idx);
        self.items.insert(idx, x);
        Ok(id)
    }

    /// 鍵を外して IPC_PRIVATE に (もう by_key で見つからない)
    pub fn unkey(&mut self, idx: usize) {
        if let Some(x) = self.items.get_mut(&idx) {
            self.keys.remove(&core::mem::replace(&mut x.perm_mut().key, IPC_PRIVATE));
        }
    }

    pub fn take(&mut self, idx: usize) -> Option<T> {
        self.unkey(idx);
        self.items.remove(&idx)
    }

    /// いちばん後ろの位置 (*_INFO の答え)
    pub fn top(&self) -> i64 {
        self.items.keys().next_back().map_or(0, |&i| i as i64)
    }

    /// なくなった namespace の表から 1 つ捨てる。もう何もなければ false
    pub fn shed_one(all: &Bkl<Tables<T>>, ns: u64) -> bool {
        let Some(t) = all.get().get_mut(&ns) else { return false };
        let x = t.items.pop_first();
        if x.is_none() {
            all.get().remove(&ns);
        }
        true
    }
}

/// なくなった IPC の namespace の中身 (Linux の free_ipcs): 手放した人のシステムコールの終わりに、すこしずつ (vfs::later)。前は、次に
/// だれかが System V の IPC を呼ぶまで、終わったコンテナの共有メモリがのこった
struct Gone(u64);

impl crate::vfs::Later for Gone {
    fn shed(&self, until: u64) -> bool {
        while [crate::shm::shed_one, crate::msg::shed_one, crate::sem::shed_one].iter().any(|f| f(self.0)) {
            if crate::timer::uptime_ns() >= until {
                return false;
            }
            proc::give_way();
        }
        true
    }
}

/// IPC の namespace がなくなった (ns.rs の register_ipc_gone)
pub fn gone(ns: u64) {
    crate::vfs::later(Rc::new(Gone(ns)));
}

/// 待つ人の列: 鍵 (おしまいは、来た順の番号) の順にならんだもの。人の数までなので、木にしなくてよい
pub struct Line<K, T>(pub Vec<(K, Rc<T>)>);

impl<K: Ord + Copy, T> Line<K, T> {
    pub const fn new() -> Self {
        Line(Vec::new())
    }

    /// k より前にいる人の数 (k のいる所)
    pub fn at(&self, k: K) -> usize {
        self.0.partition_point(|x| x.0 < k)
    }

    pub fn join(&mut self, k: K, x: Rc<T>) {
        self.0.insert(self.at(k), (k, x));
    }

    pub fn leave(&mut self, k: K) -> Option<Rc<T>> {
        let i = self.at(k);
        (self.0.get(i)?.0 == k).then(|| self.0.remove(i).1)
    }
}

/// 待つ人に配る、来た順の番号
pub fn turn() -> usize {
    static NEXT: Bkl<usize> = Bkl::new(0);
    *NEXT.get() += 1;
    *NEXT.get()
}

/// なくなったもの (IPC_RMID) を待っていた人を、みな EIDRM で起こす (何千人いてもゆずりながら: 何も借りていないところで)
pub fn dismiss<'a, T: 'a>(seats: impl Iterator<Item = &'a Seat<T>>) {
    for (i, s) in seats.enumerate() {
        s.answer(Err(-EIDRM));
        if i % 64 == 63 {
            proc::give_way();
        }
    }
}

/// 待つ人の席: できるようにした人が、代わりにして答えを置き、その人だけを起こす (Linux の sem_queue の status、msg_receiver の r_msg)
pub struct Seat<T>(Cell<Option<Result<T, i64>>>);

impl<T> Seat<T> {
    pub fn new() -> Self {
        Seat(Cell::new(None))
    }

    pub fn answer(&self, r: Result<T, i64>) {
        self.0.set(Some(r));
        proc::wakeup(self as *const _ as usize);
    }

    /// 答えが来るまで眠る。シグナルなら EINTR、deadline (tick) をすぎれば EAGAIN で、gone を呼ぶ (待つ人の列から外す)。答えが先なら、答え
    pub fn wait(&self, deadline: Option<u64>, gone: impl FnOnce()) -> Result<T, i64> {
        loop {
            let r = proc::sleep_until(self as *const _ as usize, deadline.unwrap_or(0));
            if let Some(r) = self.0.take() {
                return r;
            }
            if r != Ok(true) {
                gone();
                return Err(if r.is_err() { -EINTR } else { -EAGAIN });
            }
        }
    }
}
