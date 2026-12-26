//! ディスクの割りあて (Linux の project quota: fs/quota と ext4 の prjquota)。ディレクトリの木 1 つ (箱の volume) が使ってよいブロックと inode の
//! 数を決める。番号 (projid) は inode にあり (FS_IOC_FSSETXATTR。PROJINHERIT のディレクトリの中に作るものは受けつぐ)、番号ごとに使った量と上限をここに持つ。
//!
//! aios がえらんだちがい (quota-in-memory): 量と上限をディスクに置かない (doc/linux.md): 起動のたびに、上限を決める人 (aiosd) が 1 度数えて
//! Q_SETQUOTA でわたす。ディスクの形も、書きこみごとのジャーナルのブロックも増えず、電源が切れてもずれない。ユーザーとグループの割りあてはない
use crate::spinlock::SpinLock;
use crate::vfs::Quota;
use alloc::collections::BTreeMap;
use core::sync::atomic::{AtomicUsize, Ordering};

pub const EDQUOT: i64 = 122;

/// ファイルシステム 1 つの、番号ごとの割りあて
pub struct Table {
    /// 番号の数 (0 なら、ブロックを取るたびに見るものはない)
    n: AtomicUsize,
    t: SpinLock<BTreeMap<u32, Quota>>,
}

impl Table {
    pub const fn new() -> Table {
        Table { n: AtomicUsize::new(0), t: SpinLock::new(BTreeMap::new()) }
    }

    /// 割りあてが 1 つでもあるか
    #[inline]
    // [lockless]
    pub fn on(&self) -> bool {
        self.n.load(Ordering::Relaxed) != 0
    }

    /// 番号 id が、space バイトと inodes こ、使った (負なら返した)
    // [lockless]
    pub fn add(&self, id: u32, space: i64, inodes: i64) {
        if let Some(q) = self.t.lock().get_mut(&id) {
            q.space = q.space.saturating_add_signed(space);
            q.inodes = q.inodes.saturating_add_signed(inodes);
        }
    }

    /// 番号 id が、あと使ってよい (バイト, inode)。上限がないか、CAP_SYS_RESOURCE を持つ人 (Linux の ignore_hardlimit) なら、いくらでも
    // [lockless]
    pub fn left(&self, id: u32) -> (u64, u64) {
        const ALL: u64 = u64::MAX;
        let Some(q) = self.get(id).filter(|q| q.bhard | q.ihard != 0) else { return (ALL, ALL) };
        if crate::cred::current().capable(crate::cred::CAP_SYS_RESOURCE) {
            return (ALL, ALL);
        }
        let rest = |hard: u64, used: u64| if hard == 0 { ALL } else { hard.saturating_sub(used) };
        (rest(q.bhard, q.space), rest(q.ihard, q.inodes))
    }

    // [lockless]
    pub fn get(&self, id: u32) -> Option<Quota> {
        self.t.lock().get(&id).copied()
    }

    /// id か、それより大きい番号のうち、いちばん小さいもの
    fn next(&self, id: u32) -> Option<(u32, Quota)> {
        self.t.lock().range(id..).next().map(|(&i, &q)| (i, q))
    }

    /// 変える (なければ作る)。みな 0 になったら、なくす
    fn set(&self, id: u32, f: &dyn Fn(&mut Quota)) {
        let mut t = self.t.lock();
        let q = t.entry(id).or_default();
        f(q);
        if *q == Quota::default() {
            t.remove(&id);
        }
        self.n.store(t.len(), Ordering::Relaxed);
    }

    /// Inode::project_quota の中身
    pub fn ask(&self, id: u32, next: bool, set: Option<&dyn Fn(&mut Quota)>) -> Option<(u32, Quota)> {
        if let Some(f) = set {
            self.set(id, f);
        }
        if next { self.next(id) } else { Some((id, self.get(id).unwrap_or_default())) }
    }
}

pub const SYSCALLS: &[u64] = &[crate::syscall::nr::QUOTACTL_FD];

/// quotactl_fd(fd, cmd, id, addr) の、project の Q_GETQUOTA、Q_GETNEXTQUOTA、Q_SETQUOTA。ユーザーとグループの割りあては、いつも止まっている (ESRCH)。
/// 決めるのも聞くのも CAP_SYS_ADMIN (Linux の check_quotactl_permission)
pub fn sys(_: u64, a: &[u64; 6]) -> Result<i64, i64> {
    const PRJQUOTA: u32 = 2;
    const Q_GETQUOTA: u32 = 0x80_0007;
    const Q_SETQUOTA: u32 = 0x80_0008;
    const Q_GETNEXTQUOTA: u32 = 0x80_0009;
    const EPERM: i64 = 1;
    const ENOENT: i64 = 2;
    const ESRCH: i64 = 3;
    const EFAULT: i64 = 14;
    const ERANGE: i64 = 34;
    const ENOSYS: i64 = 38;
    /// struct if_dqblk (上限は 1 KiB 単位、使った量はバイト) と、if_nextdqblk の番号
    const LEN: usize = 72;
    let (cmd, ty, id, addr) = (a[1] as u32 >> 8, a[1] as u32 & 0xff, a[2] as u32, a[3] as usize);
    let (path, ino) = {
        let f = crate::sysfile::file_of(a[0])?;
        let b = f.borrow();
        match &b.kind {
            crate::file::Kind::Inode(i, p) => (p.clone(), i.clone()),
            _ => return if ty > PRJQUOTA { Err(crate::why::inval()) } else { Err(-ENOSYS) },
        }
    };
    if ty > PRJQUOTA {
        return Err(crate::why::inval());
    }
    if cmd == Q_SETQUOTA {
        crate::vfs::check_writable(&path.here())?;
    }
    // 持たないファイルシステムは ENOSYS
    ino.project_quota(0, false, None).ok_or(-ENOSYS)?;
    if !matches!(cmd, Q_GETQUOTA | Q_SETQUOTA | Q_GETNEXTQUOTA) {
        return Err(crate::why::inval());
    }
    if !crate::cred::current().capable(crate::cred::CAP_SYS_ADMIN) {
        return Err(-EPERM);
    }
    if ty != PRJQUOTA {
        return Err(-ESRCH);
    }
    let pt = crate::proc::current().pt();
    let mut b = [0u8; LEN + 8];
    if cmd == Q_SETQUOTA {
        pt.copy_in(&mut b[..LEN], addr).ok_or(-EFAULT)?;
        let at = |i: usize| u64::from_le_bytes(b[i * 8..i * 8 + 8].try_into().unwrap());
        let (valid, now) = (at(8) as u32, [at(0), at(1), at(2), at(3), at(4), at(5)]);
        if valid & 1 != 0 && now[..2].iter().any(|&k| k > i64::MAX as u64 >> 10) {
            return Err(-ERANGE);
        }
        let set = move |q: &mut Quota| {
            if valid & 1 != 0 {
                (q.bhard, q.bsoft) = (now[0] << 10, now[1] << 10);
            }
            if valid & 2 != 0 {
                q.space = now[2];
            }
            if valid & 4 != 0 {
                (q.ihard, q.isoft) = (now[3], now[4]);
            }
            if valid & 8 != 0 {
                q.inodes = now[5];
            }
        };
        ino.project_quota(id, false, Some(&set)).ok_or(-ENOSYS)?;
        return Ok(0);
    }
    let next = cmd == Q_GETNEXTQUOTA;
    let (id, q) = ino.project_quota(id, next, None).ok_or(-ENOENT)?;
    for (i, v) in [q.bhard >> 10, q.bsoft >> 10, q.space, q.ihard, q.isoft, q.inodes, 0, 0, 0x3f | (id as u64) << 32].into_iter().enumerate() {
        b[i * 8..i * 8 + 8].copy_from_slice(&v.to_le_bytes());
    }
    // if_nextdqblk は、valid のすぐあとに番号 (if_dqblk では、詰めものの 0)
    if !next {
        b[68..72].fill(0);
    }
    pt.copy_out(addr, &b[..LEN]).ok_or(-EFAULT)?;
    Ok(0)
}
