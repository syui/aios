// inotify: ファイルとディレクトリの変化を知らせる (Linux の inotify_init1 / inotify_add_watch / inotify_rm_watch)
//
// watch は inode (InodeRef::id) ごと。ディレクトリを見張ると、その中のものの変化も名前つきで届く。
// できごとは VFS の操作 (sysfile.rs と file.rs) が知らせる: 作る、消す、名前を変える、書く、開く、閉じる、属性。
// read は struct inotify_event (wd, mask, cookie, len, name) を並べて返す。名前は 16 バイトにそろえる (Linux と同じ)。
// 同じできごとが続けば 1 つにまとめる (書くたびの IN_MODIFY があふれないように)。
// 見張っている人がいなければ、知らせるところはすぐ戻る
use crate::cell::{Bkl, RefCell};
use crate::file::{self, Kind};
use crate::ns::Count;
use crate::proc;
use crate::vfs::{self, InodeRef};
use alloc::collections::{BTreeMap, VecDeque};
use alloc::rc::{Rc, Weak};
use alloc::vec::Vec;

const EAGAIN: i64 = 11;
const EEXIST: i64 = 17;
const ENOTDIR: i64 = 20;
const EMFILE: i64 = 24;

// できごとの番号と見張りの数は core の入り口 (vfs::notify。Linux の fsnotify) のもの
pub use crate::vfs::notify::{ACCESS_WATCHED, IN_ACCESS, IN_ATTRIB, IN_CLOSE_NOWRITE, IN_CLOSE_WRITE, IN_CREATE, IN_DELETE, IN_DELETE_SELF, IN_ISDIR, IN_MODIFY, IN_MOVED_FROM, IN_MOVED_TO, IN_OPEN, NAME_WATCHED};
const IN_ALL_EVENTS: u32 = 0xfff;
const IN_Q_OVERFLOW: u32 = 0x4000;
const IN_IGNORED: u32 = 0x8000;
const IN_ONLYDIR: u32 = 0x0100_0000;
const IN_DONT_FOLLOW: u32 = 0x0200_0000;
const IN_EXCL_UNLINK: u32 = 0x0400_0000;
const IN_MASK_CREATE: u32 = 0x1000_0000;
const IN_MASK_ADD: u32 = 0x2000_0000;
const IN_ONESHOT: u32 = 0x8000_0000;

const IN_NONBLOCK: u64 = 0o4000;
const IN_CLOEXEC: u64 = 0o2000000;

// ためておくできごとの数 (こえたら IN_Q_OVERFLOW) と、1 人の inotify と見張りの数は
// /proc/sys/fs/inotify/max_queued_events、max_user_instances、max_user_watches (sysctl.rs)

/// inode (InodeRef::id)
type Id = (usize, u64);

struct Watch {
    /// 見張っている inode
    id: Id,
    mask: u32,
}

pub struct Inotify {
    /// wd ごと
    watches: BTreeMap<i32, Watch>,
    /// できごと (struct inotify_event の形のバイト列)
    queue: VecDeque<Vec<u8>>,
    next_wd: i32,
    /// ためたできごとの数 (epoll の EPOLLET が新しいできごとを知るため)
    generation: u64,
    /// 作った人の、inotify と見張りの数 (fs.inotify.max_user_instances と max_user_watches)
    _one: Count,
    marks: Count,
    /// 作った人の札: できごとをためるのは、起こした人でなく、読まずにいる人のもの
    stamp: crate::heap::Stamp,
}

impl Inotify {
    /// 見張りを外した: 数を合わせる
    fn unmark(&mut self) {
        self.marks.put(self.watches.len() as u32);
    }
}

pub type InotifyRef = Rc<RefCell<Inotify>>;

/// /proc/PID/fdinfo の行 (Linux の inotify_show_fdinfo): 見張りごとに wd、inode、dev、待つできごと。file handle (Linux の
/// CONFIG_EXPORTFS の fhandle-bytes など) は、aios に name_to_handle_at がないので出さない
pub fn fdinfo(n: &InotifyRef) -> Result<alloc::string::String, i64> {
    const USER_MASK: u32 = 0xfff | 0x0400_0000 | 0x8000_0000;
    let mut s = alloc::string::String::new();
    for (wd, w) in n.borrow().watches.iter() {
        let (ma, mi) = crate::vfs::fs_dev(w.id.0);
        crate::heap::line(&mut s, format_args!("inotify wd:{:x} ino:{:x} sdev:{:x} mask:{:x} ignored_mask:0 \n", wd, w.id.1, ma << 20 | mi, w.mask & USER_MASK))?;
    }
    Ok(s)
}

/// ためておくできごとの数。こえたら IN_Q_OVERFLOW (/proc/sys は sysctl.rs)
pub static INOTIFY_MAX_QUEUED: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(16384);

const NAME_BITS: u32 = IN_CREATE | IN_DELETE | IN_ATTRIB | IN_DELETE_SELF;
const OPEN_BITS: u32 = IN_OPEN | IN_CLOSE_WRITE | IN_CLOSE_NOWRITE;

/// 見張り 1 つ (mask) のぶん、ACCESS_WATCHED、NAME_WATCHED、file::OPEN_WATCHED、file::MODIFY_WATCHED を足す (add) か引く。前は「一度でも置かれた」の
/// 印で、見張りを外しても inotify を閉じても、大きなロックなしの道は切れたままだった (先に inotify を使ったテストのあとで、
/// test/createrace.c の fast-path が落ちた)。足すのは見張りを置く前、引くのは外したあと。数なので、大きなロックの外で
/// inotify が捨てられても (Drop) よい
fn count(mask: u32, add: bool) {
    use core::sync::atomic::{AtomicUsize, Ordering::SeqCst};
    let f = |a: &AtomicUsize, bits: u32| {
        if mask & bits != 0 {
            if add {
                a.fetch_add(1, SeqCst);
            } else {
                a.fetch_sub(1, SeqCst);
            }
        }
    };
    f(&ACCESS_WATCHED, IN_ACCESS);
    f(&NAME_WATCHED, NAME_BITS);
    f(&crate::file::OPEN_WATCHED, OPEN_BITS);
    f(&crate::file::MODIFY_WATCHED, IN_MODIFY);
    for (i, a) in WAITING.iter().enumerate() {
        f(a, 1 << i);
    }
}

/// できごと (IN_ALL_EVENTS の 1 ビット) ごとの、待っている見張りの数
static WAITING: [core::sync::atomic::AtomicUsize; IN_ALL_EVENTS.count_ones() as usize] = [const { core::sync::atomic::AtomicUsize::new(0) }; _];

/// inode ごとの、見張っている inotify とその wd (Linux の i_fsnotify_marks)。できごとのたびに見るのは、その inode のものだけ: 前は機械じゅうの
/// 見張りを見て回り、1 人が 25000 こ置くと、ほかの人の open と close が 0.7 us から 92 us になった
static BY_INODE: Bkl<BTreeMap<Id, Vec<(Weak<RefCell<Inotify>>, i32)>>> = Bkl::new(BTreeMap::new());

/// id を見張っているもの
fn watchers(id: Id) -> Vec<(InotifyRef, i32)> {
    BY_INODE.get().get(&id).into_iter().flatten().filter_map(|(n, wd)| Some((n.upgrade()?, *wd))).collect()
}

/// id を見張っているものから、on でないものを外す
fn leave(id: Id, on: impl Fn(&Weak<RefCell<Inotify>>) -> bool) {
    let all = BY_INODE.get();
    if let Some(v) = all.get_mut(&id) {
        v.retain(|(n, _)| on(n));
        if v.is_empty() {
            all.remove(&id);
        }
    }
}

/// 見張りを外す (なければ false)
fn unwatch(n: &InotifyRef, wd: i32) -> bool {
    let w = {
        let mut b = n.borrow_mut();
        let Some(w) = b.watches.remove(&wd) else { return false };
        b.unmark();
        w
    };
    count(w.mask, false);
    leave(w.id, |x| !core::ptr::eq(x.as_ptr(), Rc::as_ptr(n)));
    true
}

impl Drop for Inotify {
    fn drop(&mut self) {
        for w in self.watches.values() {
            count(w.mask, false);
            leave(w.id, |n| n.strong_count() > 0);
        }
    }
}

static COOKIE: Bkl<u32> = Bkl::new(0);

/// poll で見張るときの印 (poll_keys) にも
pub fn chan(n: &InotifyRef) -> usize {
    Rc::as_ptr(n) as usize
}

/// inotify_init1(flags)
pub fn init1(flags: u64) -> Result<i64, i64> {
    if flags & !(IN_NONBLOCK | IN_CLOEXEC) != 0 {
        return Err(crate::why::inval());
    }
    let c = crate::cred::current();
    let mut one = Count::of(c, crate::ns::INOTIFY);
    one.resize(1).map_err(|_| -EMFILE)?;
    let n = Rc::new(RefCell::new(Inotify { watches: BTreeMap::new(), queue: VecDeque::new(), next_wd: 1, generation: 0, _one: one, marks: Count::of(c, crate::ns::WATCHES), stamp: crate::heap::Stamp::new() }));
    let fl = file::O_RDONLY | if flags & IN_NONBLOCK != 0 { file::O_NONBLOCK } else { 0 };
    let fd = proc::current().files().add(file::new(Kind::Ops(Rc::new(InotifyFile(n))), fl), flags & IN_CLOEXEC != 0, 0)?;
    Ok(fd as i64)
}

fn of_fd(fd: u64) -> Result<InotifyRef, i64> {
    let f = file::fget(fd)?;
    let f = f.borrow();
    match f.kind.ops::<InotifyFile>() {
        Some(n) => Ok(n.0.clone()),
        _ => Err(crate::why::inval()),
    }
}

/// inotify_add_watch(fd, path, mask) → wd。Linux の順: inotify の印でないビットがある、印がひとつもない (EINVAL)、fd
/// (EBADF。O_PATH も)、IN_MASK_ADD と IN_MASK_CREATE をいっしょに (EINVAL)、inotify でない (EINVAL)、パス。できごとの
/// ない印 (IN_DONT_FOLLOW だけなど) でも見張りは作る
pub fn add_watch(fd: u64, path: &str, mask: u32) -> Result<i64, i64> {
    const IN_UNMOUNT: u32 = 0x2000;
    const IN_ISDIR: u32 = 0x4000_0000;
    const ALL_INOTIFY_BITS: u32 = IN_ALL_EVENTS
        | IN_UNMOUNT
        | IN_Q_OVERFLOW
        | IN_IGNORED
        | IN_ONLYDIR
        | IN_DONT_FOLLOW
        | IN_EXCL_UNLINK
        | IN_MASK_CREATE
        | IN_MASK_ADD
        | IN_ISDIR
        | IN_ONESHOT;
    if mask & !ALL_INOTIFY_BITS != 0 || mask & ALL_INOTIFY_BITS == 0 {
        return Err(crate::why::inval());
    }
    let f = file::fget(fd)?;
    if mask & IN_MASK_ADD != 0 && mask & IN_MASK_CREATE != 0 {
        return Err(crate::why::inval());
    }
    let n = f.borrow().kind.ops::<InotifyFile>().map(|n| n.0.clone()).ok_or_else(crate::why::inval)?;
    let cwd = proc::current().files().cwd();
    let (_, ino) = vfs::lookup(&cwd, path, mask & IN_DONT_FOLLOW == 0)?;
    if mask & IN_ONLYDIR != 0 && !ino.meta().is_dir() {
        return Err(-ENOTDIR);
    }
    // 見張るには読めること
    crate::cred::current().check(&ino.meta(), crate::cred::R)?;
    // 見はらせないファイルシステム (Linux の FS_DISALLOW_NOTIFY)
    if crate::nullfs::is(&ino) {
        return Err(crate::why::inval());
    }
    let id = ino.id();
    let keep = mask & (IN_ALL_EVENTS | IN_ONESHOT | IN_EXCL_UNLINK);
    // 同じ inode の見張りがあれば、その印をかえる (IN_MASK_ADD なら足す)
    let was = BY_INODE.get().get(&id).and_then(|v| v.iter().find(|(x, _)| core::ptr::eq(x.as_ptr(), Rc::as_ptr(&n)))).map(|(_, wd)| *wd);
    let old = was.and_then(|wd| n.borrow().watches.get(&wd).map(|w| w.mask));
    if old.is_some() && mask & IN_MASK_CREATE != 0 {
        return Err(-EEXIST);
    }
    if old.is_none() {
        let mut n = n.borrow_mut();
        let more = n.watches.len() as u32 + 1;
        n.marks.resize(more)?;
    }
    let new = match old {
        Some(m) if mask & IN_MASK_ADD != 0 => m | keep,
        _ => keep,
    };
    // 大きなロックなしの read は IN_ACCESS を、pwrite は IN_MODIFY を、作る・消すはそのできごとを、open / close (file の棚) は
    // IN_OPEN と IN_CLOSE を出さない: 見張りの数を先に足して、これからはふつうの道で
    if new & IN_MODIFY != 0 {
        crate::vm::write_permits_revoke();
    }
    count(new, true);
    // 棚にしまってあるものは、ここで閉じる (見張りが置かれる前なので、できごとはない)
    if new & OPEN_BITS != 0 {
        crate::file::shelf_flush_all();
    }
    // いま大きなロックなしで作っている・消しているもの (fastdir.rs) が終わるのを待つ (ext4 のロック): あとから来るものは、
    // ロックを取ってから数を見るので、ふつうの道へ行く
    drop(crate::smp::fs_lock());
    let mut b = n.borrow_mut();
    if let Some(wd) = was
        && let Some(w) = b.watches.get_mut(&wd)
    {
        count(w.mask, false);
        w.mask = new;
        return Ok(wd as i64);
    }
    let wd = b.next_wd;
    b.next_wd += 1;
    b.watches.insert(wd, Watch { id, mask: new });
    drop(b);
    BY_INODE.get().entry(id).or_default().push((Rc::downgrade(&n), wd));
    vfs::notify::watched(&ino);
    Ok(wd as i64)
}

/// inotify_rm_watch(fd, wd)
pub fn rm_watch(fd: u64, wd: i32) -> Result<i64, i64> {
    let n = of_fd(fd)?;
    if !unwatch(&n, wd) {
        return Err(crate::why::inval());
    }
    push(&n, wd, IN_IGNORED, 0, None);
    Ok(0)
}

/// できごとを 1 つためる (直前と同じなら、まとめる)
fn push(n: &InotifyRef, wd: i32, mask: u32, cookie: u32, name: Option<&str>) {
    let _tag = crate::heap::as_tag(n.borrow().stamp.tag());
    let mut ev = Vec::with_capacity(16);
    ev.extend_from_slice(&wd.to_le_bytes());
    ev.extend_from_slice(&mask.to_le_bytes());
    ev.extend_from_slice(&cookie.to_le_bytes());
    let len = name.map_or(0, |s| (s.len() + 1).next_multiple_of(16));
    ev.extend_from_slice(&(len as u32).to_le_bytes());
    if let Some(s) = name {
        ev.extend_from_slice(s.as_bytes());
        ev.resize(16 + len, 0);
    }
    {
        let mut b = n.borrow_mut();
        if b.queue.back() == Some(&ev) {
            return;
        }
        // (置く所が取れないときも、あふれたことに: Linux の fsnotify_queue_overflow)
        let room = b.queue.len() < b.queue.capacity() || {
            let _f = crate::heap::fallible();
            b.queue.try_reserve(1).is_ok()
        };
        if !room || b.queue.len() >= INOTIFY_MAX_QUEUED.load(core::sync::atomic::Ordering::Relaxed) {
            // あふれた: 最後に 1 つだけ IN_Q_OVERFLOW (wd は -1)
            let mut o = Vec::with_capacity(16);
            o.extend_from_slice(&(-1i32).to_le_bytes());
            o.extend_from_slice(&IN_Q_OVERFLOW.to_le_bytes());
            o.extend_from_slice(&[0; 8]);
            if b.queue.back() == Some(&o) {
                return;
            }
            if !room {
                b.queue.pop_back();
            }
            b.queue.push_back(o);
        } else {
            b.queue.push_back(ev);
        }
        b.generation += 1;
    }
    proc::wakeup(chan(n));
    proc::poll_wake(chan(n));
    // O_ASYNC (Linux の fsnotify_add_event の kill_fasync。まとめたものはのぞく)
    crate::fasync::kill(chan(n), crate::signal::SIGIO, crate::fasync::POLL_IN);
}

/// 見張っている inotify があるか (なければ知らせるところは何もしない)
pub fn active() -> bool {
    !dnotify().is_empty() || !BY_INODE.get().is_empty()
}

/// IN_MODIFY を待っている watch があるか (ext4 が大きなロックなしの pwrite を許すまえに: vm::write_permit)
pub fn modify_watched() -> bool {
    waiting(IN_MODIFY) != 0
}

/// ev を待っている見張り (F_NOTIFY も) の数 (ビットごとに数える)
fn waiting(ev: u32) -> usize {
    WAITING.iter().enumerate().filter(|(i, _)| ev >> i & 1 != 0).map(|(_, a)| a.load(core::sync::atomic::Ordering::Relaxed)).sum()
}

/// ev を待っている watch があるか、と、そのうち id 以外 (親ディレクトリかもしれない) のものがあるか
fn wanted(ev: u32, id: Id) -> (bool, bool) {
    let all = waiting(ev);
    if all == 0 {
        return (false, false);
    }
    let mut here: u32 = watchers(id).iter().filter_map(|(n, wd)| n.borrow().watches.get(wd).map(|w| (w.mask & ev).count_ones())).sum();
    // F_NOTIFY (ディレクトリを見張る: 中のもののできごとは親に)
    here += dnotify().get(&id).into_iter().flat_map(|v| v.values()).map(|d| (in_bits(d.mask) & ev).count_ones()).sum::<u32>();
    (true, all > here as usize)
}

/// id の inode を見張るものに、できごと (mask。IN_ISDIR はついていてよい) を届ける。name はディレクトリの中のもの
fn deliver(id: (usize, u64), mask: u32, cookie: u32, name: Option<&str>) {
    let ev = mask & IN_ALL_EVENTS;
    dn_deliver(id, mask, name.is_some());
    for (n, wd) in watchers(id) {
        let m = n.borrow().watches.get(&wd).map_or(0, |w| w.mask);
        if m & ev == 0 {
            continue;
        }
        push(&n, wd, mask, cookie, name);
        if m & IN_ONESHOT != 0 {
            unwatch(&n, wd);
            push(&n, wd, IN_IGNORED, 0, None);
        }
    }
}

/// ディレクトリの中の name で起きたこと (作る、消す、名前を変える)
pub fn dir_event(dir: &InodeRef, name: &str, mask: u32, cookie: u32) {
    if active() {
        deliver(dir.id(), mask, cookie, Some(name));
    }
}

/// inode そのものに起きたこと (見張っているのがその inode のとき。名前なし)
pub fn self_event(ino: &InodeRef, mask: u32) {
    if active() {
        deliver(ino.id(), mask, 0, None);
    }
}

/// 開いたファイルに起きたこと (書く、開く、閉じる、属性): 入っているディレクトリ (名前つき)、それからその inode に
/// (Linux の fsnotify_handle_event: 同じ inotify の fd の列では親が先)。path は開いたときのパス (先頭 / なし)
pub fn file_event(path: &str, ino: &InodeRef, mask: u32) {
    // 見張っている人がいても、このできごと (読むたびの IN_ACCESS など) をだれも待っていなければすぐ戻る。
    // 親ディレクトリを探す (パスをたどる) のは、ほかのものを見張っている (ディレクトリかもしれない) ときだけ
    let id = ino.id();
    let (wanted, others) = wanted(mask & IN_ALL_EVENTS, id);
    if !wanted {
        return;
    }
    let mask = if ino.meta().is_dir() { mask | IN_ISDIR } else { mask };
    if others
        && let Some((dir, name)) = vfs::notify::parent(path)
        && !name.is_empty()
    {
        deliver(dir.id(), mask, 0, Some(&name));
    }
    deliver(id, mask, 0, None);
}

/// inode がなくなった (リンクが 0 か、ディレクトリを消した): IN_DELETE_SELF、それから watch を外して IN_IGNORED
pub fn gone(ino: &InodeRef) {
    let id = ino.id();
    deliver(id, IN_DELETE_SELF, 0, None);
    for (n, wd) in watchers(id) {
        unwatch(&n, wd);
        push(&n, wd, IN_IGNORED, 0, None);
    }
}

/// rename の MOVED_FROM と MOVED_TO をつなぐ番号
pub fn cookie() -> u32 {
    let c = COOKIE.get();
    *c = c.wrapping_add(1).max(1);
    *c
}

pub fn read(n: &InotifyRef, dst: &mut [u8], nonblock: bool) -> Result<usize, i64> {
    loop {
        {
            let mut b = n.borrow_mut();
            if let Some(first) = b.queue.front() {
                if dst.len() < first.len() {
                    return Err(crate::why::inval());
                }
                let mut off = 0;
                while let Some(ev) = b.queue.front() {
                    if off + ev.len() > dst.len() {
                        break;
                    }
                    dst[off..off + ev.len()].copy_from_slice(ev);
                    // inotify のものでない印 (FS_OPEN_EXEC) は見せない (Linux の inotify_mask_to_arg。まとめるのは印ごと)
                    let m = u32::from_le_bytes(dst[off + 4..off + 8].try_into().unwrap()) & !crate::vfs::notify::FS_OPEN_EXEC;
                    dst[off + 4..off + 8].copy_from_slice(&m.to_le_bytes());
                    off += ev.len();
                    b.queue.pop_front();
                }
                return Ok(off);
            }
        }
        if nonblock {
            return Err(-EAGAIN);
        }
        proc::sleep(chan(n))?;
    }
}

pub fn readiness(n: &InotifyRef) -> (bool, bool, bool) {
    (!n.borrow().queue.is_empty(), false, false)
}

pub fn generation(n: &InotifyRef) -> u64 {
    n.borrow().generation
}

/// FIONREAD: 読めるバイト数
pub fn pending(n: &InotifyRef) -> usize {
    n.borrow().queue.iter().map(|e| e.len()).sum()
}

/// システムコール (main.rs が syscall::register で置く。Linux の fs/notify/inotify/inotify_user.c)
pub const SYSCALLS: &[u64] = {
    use crate::syscall::nr::*;
    &[INOTIFY_INIT1, INOTIFY_ADD_WATCH, INOTIFY_RM_WATCH]
};

pub fn sys(n: u64, a: &[u64; 6]) -> Result<i64, i64> {
    use crate::syscall::nr::*;
    match n {
        INOTIFY_INIT1 => init1(a[0]),
        INOTIFY_ADD_WATCH => {
            let b = crate::proc::current().pt().copy_in_str(a[1] as usize, 4096).ok_or(-14)?; // EFAULT
            add_watch(a[0], &alloc::string::String::from_utf8(b).map_err(|_| -2)?, a[2] as u32) // ENOENT
        }
        INOTIFY_RM_WATCH => rm_watch(a[0], a[1] as i32),
        _ => Err(-38),
    }
}

/// inotify の fd の中身 (file::Kind::Ops。Linux の inotify_fops)
pub struct InotifyFile(pub InotifyRef);

impl file::FileOps for InotifyFile {
    fn describe(&self) -> alloc::string::String {
        "anon_inode:inotify".into()
    }
    fn noop_seek(&self) -> bool {
        true
    }
    fn fasync_key(&self) -> Option<usize> {
        Some(chan(&self.0))
    }
    fn stream(&self) -> bool {
        true
    }
    fn read(&self, dst: &mut [u8], nonblock: bool) -> Result<usize, i64> {
        read(&self.0, dst, nonblock)
    }
    /// read だけ (Linux の inotify_fops: readv は入れ物ごと、preadv2 の flags は RWF_HIPRI のほかは EOPNOTSUPP)
    fn rw_iter(&self, _write: bool) -> Option<bool> {
        Some(false)
    }
    fn fdinfo(&self) -> Result<alloc::string::String, i64> {
        fdinfo(&self.0)
    }
    fn event_gen(&self) -> u64 {
        generation(&self.0)
    }
    fn pending(&self) -> Option<u64> {
        Some(pending(&self.0) as u64)
    }
    fn fionread(&self) -> Option<Result<usize, i64>> {
        Some(Ok(pending(&self.0)))
    }
    fn readiness(&self) -> (bool, bool, bool) {
        readiness(&self.0)
    }
    fn poll_keys(&self) -> Option<alloc::vec::Vec<usize>> {
        Some(alloc::vec![chan(&self.0)])
    }
}

/// core の入り口 (vfs::notify) につなぐもの (main.rs)
pub struct Ops;

pub static OPS: Ops = Ops;

impl crate::vfs::notify::Notify for Ops {
    fn active(&self) -> bool {
        active()
    }
    fn dir_event(&self, dir: &InodeRef, name: &str, mask: u32, cookie: u32) {
        dir_event(dir, name, mask, cookie);
    }
    fn self_event(&self, ino: &InodeRef, mask: u32) {
        self_event(ino, mask);
    }
    fn file_event(&self, path: &str, ino: &InodeRef, mask: u32) {
        file_event(path, ino, mask);
    }
    fn gone(&self, ino: &InodeRef) {
        gone(ino);
    }
    fn wants_gone(&self, id: (usize, u64)) -> bool {
        BY_INODE.get().contains_key(&id)
    }
    fn cookie(&self) -> u32 {
        cookie()
    }
    fn modify_watched(&self) -> bool {
        modify_watched()
    }
    fn dirnotify(&self, fd: i32, f: &file::FileRef, files: usize, arg: u32) -> Result<i64, i64> {
        dirnotify(fd, f, files, arg)
    }
    fn closed(&self, files: usize, file: usize) {
        dn_closed(files, file)
    }
}

// ---- dnotify (Linux の fs/notify/dnotify: fcntl の F_NOTIFY) ----
//
// ディレクトリの開いたものに F_NOTIFY で DN_* を置くと、その中のもの (と、そのディレクトリ自身) にできごとがあれば、
// ファイルの持ち主に知らせる (F_SETSIG のシグナルなら POLL_MSG と si_fd: fasync.rs)。DN_MULTISHOT がなければ 1 度で外れる。
// 置いたプロセス (ファイルの表) がその fd を閉じると外れる (dup したものを閉じても: Linux の dnotify_flush)

pub const DN_ACCESS: u32 = 0x1;
pub const DN_MODIFY: u32 = 0x2;
pub const DN_CREATE: u32 = 0x4;
pub const DN_DELETE: u32 = 0x8;
pub const DN_RENAME: u32 = 0x10;
pub const DN_ATTRIB: u32 = 0x20;
pub const DN_MULTISHOT: u32 = 0x8000_0000;

/// dir-notify-enable (sysctl.rs)
pub static DIR_NOTIFY_ENABLE: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(1);

struct Dn {
    file: Weak<RefCell<file::OpenFile>>,
    fd: i32,
    mask: u32,
}

/// (置いたプロセスのファイルの表, ファイル)
type Placed = (usize, usize);

/// 見張るディレクトリごと
static DNOTIFY: Bkl<BTreeMap<Id, BTreeMap<Placed, Dn>>> = Bkl::new(BTreeMap::new());
/// 置いたところから、見張るディレクトリ (fd を閉じると外れるので、閉じるたびに見る)
static DN_AT: Bkl<BTreeMap<Placed, Id>> = Bkl::new(BTreeMap::new());

fn dnotify() -> &'static mut BTreeMap<Id, BTreeMap<Placed, Dn>> {
    DNOTIFY.get()
}

/// inotify のできごとから DN_* (Linux の convert_arg の逆)
fn dn_bits(ev: u32) -> u32 {
    let mut b = 0;
    if ev & IN_ACCESS != 0 {
        b |= DN_ACCESS;
    }
    if ev & IN_MODIFY != 0 {
        b |= DN_MODIFY;
    }
    if ev & IN_ATTRIB != 0 {
        b |= DN_ATTRIB;
    }
    if ev & (IN_CREATE | IN_MOVED_TO) != 0 {
        b |= DN_CREATE;
    }
    if ev & (IN_DELETE | IN_MOVED_FROM) != 0 {
        b |= DN_DELETE;
    }
    if ev & IN_MOVED_FROM != 0 {
        b |= DN_RENAME;
    }
    b
}

/// DN_* を、ロックなしの道を止める数のための inotify のできごとに
fn in_bits(dn: u32) -> u32 {
    let mut b = 0;
    if dn & DN_ACCESS != 0 {
        b |= IN_ACCESS;
    }
    if dn & DN_MODIFY != 0 {
        b |= IN_MODIFY;
    }
    if dn & DN_ATTRIB != 0 {
        b |= IN_ATTRIB;
    }
    if dn & DN_CREATE != 0 {
        b |= IN_CREATE | IN_MOVED_TO;
    }
    if dn & (DN_DELETE | DN_RENAME) != 0 {
        b |= IN_DELETE | IN_MOVED_FROM;
    }
    b
}

fn dn_count() {
    crate::vfs::notify::DNOTIFY.store(DN_AT.get().len(), core::sync::atomic::Ordering::Relaxed);
}

/// 見張るディレクトリ id に届いたできごと: 中のもの (child) か、ディレクトリ自身 (IN_ISDIR) のものだけ (Linux の
/// dnotify_handle_event)。名前を変えたもの (IN_MOVED_FROM) は、DN_RENAME と DN_DELETE の 2 つのできごと (Linux の
/// FS_RENAME と FS_MOVED_FROM)
fn dn_deliver(id: (usize, u64), mask: u32, child: bool) {
    if !(child || mask & IN_ISDIR != 0) || !dnotify().contains_key(&id) {
        return;
    }
    let ev = mask & IN_ALL_EVENTS;
    let events: Vec<u32> = if ev & IN_MOVED_FROM != 0 { alloc::vec![DN_RENAME, DN_DELETE] } else { alloc::vec![dn_bits(ev)] };
    for e in events {
        let (mut send, mut once) = (Vec::new(), Vec::new());
        for (at, d) in dnotify().get(&id).into_iter().flatten().filter(|(_, d)| d.mask & e != 0) {
            send.push((d.file.clone(), d.fd));
            if d.mask & DN_MULTISHOT == 0 {
                once.push(*at);
            }
        }
        dn_remove(&once);
        for (f, fd) in send {
            if let Some(f) = f.upgrade() {
                crate::fasync::send_file(&f, fd, crate::fasync::POLL_MSG);
            }
        }
    }
}

/// at に置いたものを外す
fn dn_remove(at: &[Placed]) {
    for at in at {
        let Some(id) = DN_AT.get().remove(at) else { continue };
        let Some(v) = dnotify().get_mut(&id) else { continue };
        if let Some(d) = v.remove(at) {
            count(in_bits(d.mask), false);
        }
        if v.is_empty() {
            dnotify().remove(&id);
        }
    }
    dn_count();
}

/// fcntl の F_NOTIFY (Linux の fcntl_dirnotify)
pub fn dirnotify(fd: i32, f: &file::FileRef, files: usize, arg: u32) -> Result<i64, i64> {
    if DIR_NOTIFY_ENABLE.load(core::sync::atomic::Ordering::Relaxed) == 0 {
        return Err(crate::why::inval());
    }
    let ptr = Rc::as_ptr(f) as usize;
    // 0 (DN_MULTISHOT だけも) は外す
    if arg & !DN_MULTISHOT == 0 {
        dn_closed(files, ptr);
        return Ok(0);
    }
    let id = match &f.borrow().kind {
        Kind::Inode(i, _) if i.meta().is_dir() => i.id(),
        _ => return Err(-20), // ENOTDIR
    };
    // 持ち主がまだなければ自分のプロセスに (Linux の __f_setown の force 0)
    crate::fasync::set(f, proc::current().tgid, crate::fasync::PidType::Tgid, false);
    // 同じ表の同じファイルなら DN_* を足す (Linux の attach_dn)
    let d = dnotify().entry(id).or_default().entry((files, ptr)).or_insert_with(|| Dn { file: Rc::downgrade(f), fd, mask: 0 });
    count(in_bits(d.mask), false);
    d.fd = fd;
    d.mask |= arg;
    count(in_bits(d.mask), true);
    DN_AT.get().insert((files, ptr), id);
    dn_count();
    Ok(0)
}

/// fd を閉じた (file が 0 ならファイルの表がなくなった): その F_NOTIFY を外す
fn dn_closed(files: usize, file: usize) {
    let last = if file == 0 { usize::MAX } else { file };
    let at: Vec<Placed> = DN_AT.get().range((files, file)..=(files, last)).map(|(at, _)| *at).collect();
    if !at.is_empty() {
        dn_remove(&at);
    }
}
