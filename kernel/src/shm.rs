// System V の共有メモリ (shmget、shmat、shmdt、shmctl)。Linux の ipc/shm.c と同じ形と答え (CONFIG_SYSVIPC)。
// かたまり (segment) の中身は、名前のない tmpfs のファイル (memfd と同じ: tmpfs::anon_file)。shmat はそれを MAP_SHARED で
// 写す (/proc/PID/maps では /SYSV%08x (deleted))。つないでいる数 (shm_nattch) は、そのファイルを写した領域 (vm::Vma) の
// 数を、みなのアドレス空間で数える: fork で増え、shmdt・munmap・exec・終わりで減り、munmap で領域が分かれれば増える
// (Linux の shm_open / shm_close と同じ)。ちがい: Linux は fork と終わりでも shm_lpid と shm_dtime を変えるが、aios は
// shmat と shmdt でだけ変える。IPC_RMID のときにつないでいるものがあれば、SHM_DEST の印をつけて鍵を IPC_PRIVATE に
// (もう shmget で見つからない)、表は弱い参照だけを持ち、さいごの写しが外れたときに中身が消える (表の行は、番号で引いたときか、
// あとで shmget がすこしずつ消す)。
// PostgreSQL は、いつも小さなかたまりをとる (データのディレクトリの印: 前の postmaster がまだつないでいるかを shm_nattch で
// 見る)。表は IPC の namespace ごと (CLONE_NEWIPC: 番号も 0 から。namespace がなくなれば、その表のかたまりも消える:
// つないでいる写しは外れるまで残る。Linux の shm_exit_ns と同じ)
use crate::cell::Bkl;
use crate::ipc::{IPC_64, IPC_INFO, IPC_RMID, IPC_SET, IPC_STAT, Item, Perm, Tables};
use crate::proc;
use crate::vfs::{Inode, InodeRef};
use alloc::collections::BTreeMap;
use alloc::rc::{Rc, Weak};
use core::ops::Bound::{Excluded, Unbounded};

const EPERM: i64 = 1;
const EFAULT: i64 = 14;
const EACCES: i64 = 13;
const ENOMEM: i64 = 12;
const EIDRM: i64 = 43;

const SHM_LOCK: i64 = 11;
const SHM_UNLOCK: i64 = 12;
const SHM_STAT: i64 = 13;
const SHM_INFO: i64 = 14;
const SHM_STAT_ANY: i64 = 15;

const SHM_RDONLY: u64 = 0o10000;
const SHM_RND: u64 = 0o20000;
const SHM_REMAP: u64 = 0o40000;
const SHM_EXEC: u64 = 0o100000;
/// shm_perm.mode の印: IPC_RMID したが、まだつないでいるものがある / SHM_LOCK した
const SHM_DEST: u32 = 0o1000;
const SHM_LOCKED: u32 = 0o2000;

const CAP_IPC_LOCK: u32 = 14;

/// Linux の既定 (ipc_namespace の shm_ctlmax、shm_ctlall、shm_ctlmni と SHMMIN)
pub const SHMMAX: u64 = u64::MAX - (1 << 24);
pub const SHMALL: u64 = u64::MAX - (1 << 24);
pub const SHMMNI: usize = 4096;
const SHMMIN: usize = 1;
/// arm64 の SHMLBA (asm-generic: ページの大きさ)
const SHMLBA: usize = 4096;
const PGSIZE: usize = 4096;
/// 約束 (commit.rs) を数えない
const SHM_NORESERVE: u64 = 0o10000;

struct Seg {
    perm: Perm,
    size: usize,
    /// 中身。IPC_RMID したあとは弱い参照だけ: 写しだけが中身を持つ
    ino: Weak<dyn Inode>,
    live: Option<InodeRef>,
    atime: i64,
    dtime: i64,
    ctime: i64,
    /// 作った / さいごに shmat・shmdt したプロセス (本当の番号)
    cpid: u32,
    lpid: u32,
}

impl Item for Seg {
    fn perm(&self) -> &Perm {
        &self.perm
    }

    fn perm_mut(&mut self) -> &mut Perm {
        &mut self.perm
    }
}

impl Seg {
    /// つないでいる写しの数: ino を写した領域の数 (アドレス空間ごとに 1 度: スレッドは同じ空間を持つ)
    fn nattch(&self) -> usize {
        self.ino.upgrade().map_or(0, |i| crate::vm::file_maps(i.id(), |_| true))
    }
}

/// かたまりのファイルから: どの表のどこか (shmdt と、消えたものさがし)。つないだまま、ほかの IPC の namespace へ移っても、その
/// namespace がなくなっても、外せる
struct Place {
    ns: u64,
    idx: usize,
    size: usize,
    ino: Weak<dyn Inode>,
}

type FileId = (usize, u64);
static PLACES: Bkl<BTreeMap<FileId, Place>> = Bkl::new(BTreeMap::new());
static TABLES: Bkl<Tables<Seg>> = Bkl::new(BTreeMap::new());

/// いまのプロセスの IPC の namespace の表。眠ったあと (ユーザーのメモリを写したあとも) は取りなおす: そのあいだに、ほかの
/// namespace ができたり消えたりすると動く
fn table() -> &'static mut crate::ipc::Table<Seg> {
    crate::ipc::Table::here(&TABLES)
}

impl Place {
    /// 表の行 (まだあれば)
    fn seg(&self) -> Option<&'static mut Seg> {
        TABLES.get().get_mut(&self.ns)?.items.get_mut(&self.idx).filter(|s| Weak::ptr_eq(&s.ino, &self.ino))
    }
}

/// PLACES の、まわる針のつぎの 2 こを見て、もうないもの (IPC_RMID のあと、さいごの写しが外れた) を、表からも消す。1 つ作るたびに見れば、
/// のこるのは、いまあるものの数まで
fn sweep() {
    static HAND: Bkl<FileId> = Bkl::new((0, 0));
    for _ in 0..2 {
        let all = PLACES.get();
        let Some((&k, p)) = all.range((Excluded(*HAND.get()), Unbounded)).next().or_else(|| all.first_key_value()) else { return };
        *HAND.get() = k;
        if p.ino.strong_count() == 0 {
            if let Some(t) = TABLES.get().get_mut(&p.ns).filter(|_| p.seg().is_some()) {
                t.take(p.idx);
            }
            all.remove(&k);
        }
    }
}

/// 表の、もうないものをみな消す (4096 こまでなので、かるい)
fn clean(t: &mut crate::ipc::Table<Seg>) {
    let gone: alloc::vec::Vec<usize> = t.items.iter().filter(|(_, s)| s.ino.strong_count() == 0).map(|x| *x.0).collect();
    gone.into_iter().for_each(|i| _ = t.take(i));
}

/// 番号からかたまり (なければ、古い番号なら、もう消えたものなら EINVAL)
fn find(t: &mut crate::ipc::Table<Seg>, id: i64) -> Result<(usize, &mut Seg), i64> {
    let idx = t.find(id)?;
    t.items.get_mut(&idx).filter(|s| s.ino.strong_count() > 0).map(|s| (idx, s)).ok_or_else(crate::why::inval)
}

fn now() -> i64 {
    (crate::timer::stamp_ns() / 1_000_000_000) as i64
}

/// shmget(key, size, flags) (Linux の ipcget と newseg)
fn shmget(key: i32, size: usize, flags: u64) -> Result<i64, i64> {
    if let Some(id) = table().by_key(key, flags, |s| size <= s.size)? {
        return Ok(id);
    }
    if size < SHMMIN || size as u64 > SHMMAX {
        return Err(crate::why::inval());
    }
    sweep();
    let t = table();
    if t.items.len() >= SHMMNI {
        clean(t);
    }
    t.put(key, flags, SHMMNI, |perm| {
        // 大きさは、mmap と同じ約束の中で (Linux の shmem_acct_size)
        let pages = size.div_ceil(PGSIZE);
        let reserve = flags & SHM_NORESERVE == 0 || !crate::commit::noreserve();
        if reserve && !proc::current().pt().commit_ok(pages) {
            return Err(-ENOMEM);
        }
        let live = crate::tmpfs::shared_anon(size, reserve);
        let ino = Rc::downgrade(&live);
        Ok(Seg { perm, size, ino, live: Some(live), atime: 0, dtime: 0, ctime: now(), cpid: proc::current().tgid, lpid: 0 })
    })
    .inspect(|&id| {
        let idx = t.find(id).unwrap();
        let s = &t.items[&idx];
        PLACES.get().insert(s.live.as_ref().unwrap().id(), Place { ns: crate::ns::ipc(), idx, size, ino: s.ino.clone() });
    })
}

/// shmat(id, addr, flags): かたまりを写して、その番地を返す (Linux の do_shmat)
fn shmat(id: i64, addr: usize, flags: u64) -> Result<i64, i64> {
    let mut addr = addr;
    if id < 0 {
        return Err(crate::why::inval());
    }
    if addr != 0 {
        if addr & (SHMLBA - 1) != 0 {
            if flags & SHM_RND != 0 {
                addr &= !(SHMLBA - 1);
                if addr == 0 && flags & SHM_REMAP != 0 {
                    return Err(crate::why::inval());
                }
            } else {
                return Err(crate::why::inval());
            }
        }
    } else if flags & SHM_REMAP != 0 {
        return Err(crate::why::inval());
    }
    let (mut prot, mut acc) = if flags & SHM_RDONLY != 0 { (1u8, 0o444) } else { (3u8, 0o666) };
    if flags & SHM_EXEC != 0 {
        prot |= 4;
        acc |= 0o111;
    }
    let t = table();
    let (_, s) = find(t, id)?;
    s.perm.check(acc)?;
    let ino = s.ino.upgrade().ok_or(-EIDRM)?;
    let len = s.size.div_ceil(PGSIZE) * PGSIZE;
    let name = crate::home::Spot::nowhere(alloc::format!("SYSV{:08x} (deleted)", s.perm.key as u32));
    let m = proc::current().mm();
    let wx = m.mdwe_denies(prot);
    let va = if addr != 0 {
        if addr.checked_add(len).is_none() || (flags & SHM_REMAP == 0 && m.pt.overlaps(addr, addr + len)) {
            return Err(crate::why::inval());
        }
        crate::syscall::fixed_ok(addr, len)?;
        if wx {
            return Err(-EACCES);
        }
        if m.pt.sealed_in(addr, addr + len) {
            return Err(-EPERM);
        }
        addr
    } else if wx {
        return Err(-EACCES);
    } else {
        let va = m.pt.free_area(m.mmap_next, len);
        m.mmap_next = va + len;
        va
    };
    let back = crate::vm::Backing::File { ver: crate::vm::file_ver(&ino), ino, off: 0, fend: usize::MAX };
    m.pt.map(va, va + len, prot, true, back).ok_or(-ENOMEM)?;
    if flags & SHM_RDONLY != 0 {
        m.pt.set_nowrite(va);
    }
    m.pt.set_name(va, name.into());
    s.atime = now();
    s.lpid = proc::current().tgid;
    Ok(va as i64)
}

/// shmdt(addr): addr から写したかたまりを外す (Linux の ksys_shmdt: addr からの番地と、ファイルの中の位置が同じ、かたまりの写しを見つけ
/// (はじめのページだけ外してあってもよい)、その大きさのうちの同じかたまりの写し (mprotect や munmap で分かれたもの) をみな外す)。
/// なければ EINVAL
fn shmdt(addr: usize) -> Result<i64, i64> {
    if addr & (PGSIZE - 1) != 0 {
        return Err(crate::why::inval());
    }
    let pt = proc::current().pt();
    let hold = pt.hold();
    let part = |(&start, v): (&usize, &crate::vm::Vma)| match &v.back {
        crate::vm::Backing::File { ino, off, .. } if start.checked_sub(addr) == Some(*off) => Some((start, v.end, ino.id())),
        _ => None,
    };
    let Some((id, p)) = pt.vmas_in(addr, usize::MAX).filter_map(part).find_map(|x| Some((x.2, PLACES.get().get(&x.2)?))) else { return Err(crate::why::inval()) };
    let end = addr.saturating_add(p.size.div_ceil(PGSIZE) * PGSIZE);
    let spans: alloc::vec::Vec<_> = pt.vmas_in(addr, end).filter_map(part).filter(|x| x.1 <= end && x.2 == id).collect();
    if let Some(s) = p.seg() {
        s.dtime = now();
        s.lpid = proc::current().tgid;
    }
    drop(hold);
    for (s, e, _) in spans {
        pt.unmap(s, e);
    }
    Ok(0)
}

/// struct shmid64_ds (asm-generic の 64 ビット、112 バイト): ipc64_perm (key、uid、gid、cuid、cgid、mode、seq) と
/// shm_segsz、atime、dtime、ctime、cpid、lpid、nattch
fn stat_bytes(s: &Seg) -> [u8; 112] {
    let mut b = [0u8; 112];
    s.perm.put(&mut b);
    let mut put = |o: usize, v: &[u8]| b[o..o + v.len()].copy_from_slice(v);
    put(48, &(s.size as u64).to_le_bytes());
    put(56, &s.atime.to_le_bytes());
    put(64, &s.dtime.to_le_bytes());
    put(72, &s.ctime.to_le_bytes());
    put(80, &crate::ns::local_or_0(s.cpid).to_le_bytes());
    put(84, &crate::ns::local_or_0(s.lpid).to_le_bytes());
    put(88, &(s.nattch() as u64).to_le_bytes());
    b
}


/// shmctl(id, cmd, buf) (Linux の ksys_shmctl)
fn shmctl(id: i64, cmd: i64, buf: usize) -> Result<i64, i64> {
    let cmd = cmd & !IPC_64;
    if cmd < 0 || id < 0 {
        return Err(crate::why::inval());
    }
    let t = table();
    match cmd {
        IPC_INFO => {
            // struct shminfo64: shmmax、shmmin、shmmni、shmseg、shmall (と 4 つの空き)
            let mut b = [0u8; 72];
            clean(t);
            for (i, v) in [SHMMAX, SHMMIN as u64, SHMMNI as u64, SHMMNI as u64, SHMALL].iter().enumerate() {
                b[i * 8..i * 8 + 8].copy_from_slice(&v.to_le_bytes());
            }
            let last = t.top();
            proc::put_user(buf, &b)?;
            Ok(last)
        }
        SHM_INFO => {
            // struct shm_info: used_ids、shm_tot、shm_rss、shm_swp (ページ)、swap_attempts、swap_successes
            let mut b = [0u8; 48];
            clean(t);
            let tot: u64 = t.items.values().map(|s| s.size.div_ceil(PGSIZE) as u64).sum();
            let rss: u64 = t.items.values().filter_map(|s| s.ino.upgrade()).map(|i| i.meta().blocks * 512 / PGSIZE as u64).sum();
            b[0..4].copy_from_slice(&(t.items.len() as i32).to_le_bytes());
            b[8..16].copy_from_slice(&tot.to_le_bytes());
            b[16..24].copy_from_slice(&rss.to_le_bytes());
            let last = t.top();
            proc::put_user(buf, &b)?;
            Ok(last)
        }
        // 位置で見る (ipcs)。答えは番号
        SHM_STAT | SHM_STAT_ANY => {
            let s = t.items.get(&(id as usize)).filter(|s| s.ino.strong_count() > 0).ok_or_else(crate::why::inval)?;
            if cmd == SHM_STAT {
                s.perm.check(0o444)?;
            }
            let at = s.perm.id(id as usize);
            proc::put_user(buf, &stat_bytes(s))?;
            Ok(at)
        }
        IPC_STAT => {
            let (_, s) = find(t, id)?;
            s.perm.check(0o444)?;
            proc::put_user(buf, &stat_bytes(s))?;
            Ok(0)
        }
        IPC_SET => {
            let mut b = [0u8; 112];
            proc::current().pt().copy_in(&mut b, buf).ok_or(-EFAULT)?;
            let t = table();
            let (_, s) = find(t, id)?;
            s.perm.control()?;
            s.perm.update(&b)?;
            s.ctime = now();
            Ok(0)
        }
        IPC_RMID => {
            let (idx, s) = find(t, id)?;
            s.perm.control()?;
            s.perm.mode |= SHM_DEST;
            drop(s.live.take());
            if s.ino.strong_count() == 0 {
                t.take(idx);
            } else {
                t.unkey(idx);
            }
            Ok(0)
        }
        SHM_LOCK | SHM_UNLOCK => {
            let (_, s) = find(t, id)?;
            // Linux: CAP_IPC_LOCK がなければ、持ち主で、RLIMIT_MEMLOCK があること (aios は数えないので持ち主なら)
            if !s.perm.mine() && !Perm::capable(CAP_IPC_LOCK) {
                return Err(-EPERM);
            }
            if cmd == SHM_LOCK {
                s.perm.mode |= SHM_LOCKED;
            } else {
                s.perm.mode &= !SHM_LOCKED;
            }
            Ok(0)
        }
        _ => Err(crate::why::inval()),
    }
}

/// /proc/sysvipc/shm (Linux の sysvipc_shm_proc_show の形。ipcs が読む)
pub fn proc_text() -> Result<alloc::string::String, i64> {
    // つないでいる数は、アドレス空間を 1 度ずつ見て、みなまとめて数える (1 つずつ数えると、かたまりの数 × 領域の数)
    let ns = crate::ns::ipc();
    let mut seen = alloc::vec![0u32; SHMMNI];
    let mut from = 0;
    while let Some((n, mm)) = crate::mappers::next(from, None) {
        from = n + 1;
        let pt = &mm.get().pt;
        let hold = pt.hold();
        for (_, v) in pt.vmas_iter() {
            if let Some(p) = v.file_id().and_then(|id| PLACES.get().get(&id)).filter(|p| p.ns == ns) {
                seen[p.idx] += 1;
            }
        }
        drop(hold);
        drop(mm);
        proc::give_way();
    }
    let t = table();
    let mut s = alloc::string::String::from(
        "       key      shmid perms                  size  cpid  lpid nattch   uid   gid  cuid  cgid      atime      dtime      ctime                   rss                  swap\n",
    );
    for (&idx, g) in &t.items {
        let Some(ino) = g.ino.upgrade() else { continue };
        let [uid, gid, cuid, cgid] = g.perm.ids();
        let rss = ino.meta().blocks * 512;
        crate::heap::line(&mut s, format_args!("{:>10} {:>10}  {:>4o} {:>21} {:>5} {:>5}  {:>5} {:>5} {:>5} {:>5} {:>5} {:>10} {:>10} {:>10} {:>21} {:>21}\n",
            g.perm.key,
            g.perm.id(idx),
            g.perm.mode,
            g.size,
            crate::ns::local_or_0(g.cpid),
            crate::ns::local_or_0(g.lpid),
            seen[idx],
            uid,
            gid,
            cuid,
            cgid,
            g.atime,
            g.dtime,
            g.ctime,
            rss,
            0
        ))?;
    }
    Ok(s)
}

/// なくなった IPC の namespace のかたまりを 1 つ捨てる (ipc.rs)。PLACES には、つないでいる写しが外れて、針が来るまでのこる
pub fn shed_one(ns: u64) -> bool {
    crate::ipc::Table::shed_one(&TABLES, ns)
}

/// システムコール (main.rs が syscall::register で置く。Linux の ipc/shm.c、CONFIG_SYSVIPC)
pub const SYSCALLS: &[u64] = {
    use crate::syscall::nr::*;
    &[SHMGET, SHMCTL, SHMAT, SHMDT]
};

pub fn sys(n: u64, a: &[u64; 6]) -> Result<i64, i64> {
    use crate::syscall::nr::*;
    match n {
        SHMGET => shmget(a[0] as i32, a[1] as usize, a[2] as u32 as u64),
        SHMCTL => shmctl(a[0] as i32 as i64, a[1] as i32 as i64, a[2] as usize),
        SHMAT => shmat(a[0] as i32 as i64, a[1] as usize, a[2] as u32 as u64),
        SHMDT => shmdt(a[0] as usize),
        _ => Err(-38),
    }
}
