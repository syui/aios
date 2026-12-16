// epoll と eventfd (tokio / mio がこれで待つ)
//
// epoll は登録された fd の OpenFile を弱い参照で持ち、待つたびに readiness を見て回る
// (poll と同じく poll_chan で起こされる)。EPOLLET は「前に知らせたときから新しく立った
// ビットがあるか、ファイルの世代 (書かれた回数など) が進んだとき」に知らせる。
// eventfd は書くたびに新しいイベントになる (mio の Waker はこれを当てにしている)。
// ファイルシステムに聞くもの (FUSE の POLL: Inode::polls) だけは Linux の ready list のとおり: 入れたとき・変えたときと、
// サーバーに起こされたときに聞き、知らせることがあったもの (EPOLLET でなければ) だけを次の待ちでまた聞く。
use crate::file::{self, FileRef, Kind};
use crate::proc;
use alloc::collections::BTreeMap;
use alloc::rc::{Rc, Weak};
use core::cell::RefCell;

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
    /// ready list (Linux の rdllist) の中の順 (0 はいない)
    rd: u64,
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
    /// この epoll を入れた epoll (上へたどる深さのため。もう入れていないもの、消えたものもまじる: 見るときに確かめる)
    parents: alloc::vec::Vec<Weak<RefCell<Epoll>>>,
    /// busy poll の決まり (EPIOCSPARAMS: busy_poll_usecs、busy_poll_budget、prefer_busy_poll。aios は覚えて返すだけ)
    params: (u32, u16, u8),
    /// ready list の順の数 (Entry::rd)
    seq: u64,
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

impl Epoll {
    /// 見張っているものの poll の印をまとめて (me はこの epoll の場所)。わからないものがあれば None
    fn keys(&self, me: usize) -> Option<alloc::vec::Vec<usize>> {
        let mut v = alloc::vec![me];
        for e in self.entries.values() {
            let Some(f) = e.file.upgrade() else { continue };
            v.extend(f.borrow().poll_keys()?);
        }
        Some(v)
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

impl Epoll {
    /// 知らせることのある (events, data) を Linux の ready list (rdllist) の順で集める。ready list にいなくて知らせる
    /// ことのあるものは、起こされた (Linux の ep_poll_callback) として、さいごに起こされた順 (proc::poll_woken_at) で
    /// 終わりへ。consume なら Linux の ep_send_events と同じに list を動かす: 知らせることのなかったものは外し、
    /// EPOLLET と ONESHOT のものは知らせたら外し、ほかは終わりへ。max で見なかったものは前のまま。EPOLLET と
    /// ONESHOT の状態も進める
    fn collect(&mut self, max: usize, consume: bool) -> alloc::vec::Vec<(u32, u64)> {
        let mut out = alloc::vec::Vec::new();
        self.entries.retain(|_, e| e.file.strong_count() > 0);
        let mut seq = self.seq;
        // (list の順、fd、知らせるビット、いまのビット、世代)。新しく入るものは、まず (起こされた順、fd) を
        let mut list = alloc::vec::Vec::new();
        let mut fresh = alloc::vec::Vec::new();
        for (&fd, e) in self.entries.iter_mut() {
            // ONESHOT で止められているものは list に入らない (Linux の ep_poll_callback も入れない)
            if e.events & !EP_PRIVATE == 0 {
                e.rd = 0;
                continue;
            }
            let (ready, now, g) = if let Some(fs) = &e.fs {
                // ファイルシステムに聞くもの: ready list にいれば、前に聞いたビットで
                if !fs.ready {
                    e.rd = 0;
                    continue;
                }
                (fs.mask & e.events, 0, 0)
            } else {
                let Some(f) = e.file.upgrade() else { continue };
                let now = mask_of(&f);
                let g = f.borrow().event_gen();
                let mut ready = now & e.events;
                if e.events & EPOLLET != 0 && g == e.last_gen {
                    ready &= !e.last;
                }
                (ready, now, g)
            };
            if e.rd == 0 && (ready != 0 || e.fs.is_some()) {
                let at = match (&e.fs, e.file.upgrade().and_then(|f| f.borrow().poll_keys())) {
                    (None, Some(keys)) => keys.iter().map(|&k| proc::poll_woken_at(k)).max().unwrap_or(0),
                    _ => u64::MAX,
                };
                fresh.push((at, fd, ready, now, g));
            } else if e.rd != 0 {
                list.push((e.rd, fd, ready, now, g));
            }
        }
        fresh.sort_unstable_by_key(|x| (x.0, x.1));
        for (_, fd, ready, now, g) in fresh {
            seq += 1;
            if let Some(e) = self.entries.get_mut(&fd) {
                e.rd = seq;
            }
            list.push((seq, fd, ready, now, g));
        }
        list.sort_unstable_by_key(|x| x.0);
        for (_, fd, ready, now, g) in list {
            if out.len() >= max {
                break;
            }
            let Some(e) = self.entries.get_mut(&fd) else { continue };
            if !consume {
                if ready != 0 {
                    out.push((ready, e.data));
                }
                continue;
            }
            if e.fs.is_none() {
                e.last = now;
                e.last_gen = g;
            }
            if ready != 0 {
                out.push((ready, e.data));
                if let Some(f) = e.file.upgrade() {
                    f.borrow().poll_shown();
                }
            }
            if ready == 0 || e.events & (EPOLLET | EPOLLONESHOT) != 0 {
                e.rd = 0;
                if let Some(fs) = &mut e.fs {
                    fs.ready = false;
                }
                if ready != 0 && e.events & EPOLLONESHOT != 0 {
                    e.events &= EP_PRIVATE;
                }
            } else {
                seq += 1;
                e.rd = seq;
            }
        }
        self.seq = seq;
        out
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
        !self.collect(1, false).is_empty()
    }

    /// ファイルシステムに聞くもので、前に聞いてから起こされたものがある (Linux の ep_poll_callback で ready list に)
    fn woken(&self) -> bool {
        self.entries.values().any(|e| e.fs.as_ref().is_some_and(|fs| fs.ino.upgrade().and_then(|i| i.poll_wakes()).is_some_and(|w| w.1 != fs.wakes)))
    }
}

/// ファイルシステムに聞くもの (FUSE) のうち、ready list にいるもの (と起こされたもの) に聞く。聞くと眠るので、epoll も
/// ファイルも借りずに。止められた ONESHOT は聞かない
fn ask_fs(ep: &EpollRef) {
    let todo: alloc::vec::Vec<(i32, crate::vfs::InodeRef, u32)> = {
        let mut b = ep.borrow_mut();
        b.entries
            .iter_mut()
            .filter_map(|(&fd, e)| {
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
            b.seq += 1;
            e.rd = b.seq;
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
    let f = file::new(Kind::Ops(Rc::new(EpollFile(Rc::new(RefCell::new(Epoll::default()))))), file::O_RDWR);
    let fd = proc::current().files().add(f, flags & EPOLL_CLOEXEC != 0, 0).ok_or(-24)?;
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
            if ino.poll_event().is_some() {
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
    let key = Rc::as_ptr(&ep) as usize;
    let target_ep = target.borrow().kind.ops::<EpollFile>().map(|e| e.0.clone());
    if target_ep.as_ref().is_some_and(|e| Rc::ptr_eq(e, &ep)) {
        return Err(crate::why::inval());
    }
    // EPOLLEXCLUSIVE (Linux の do_epoll_ctl): 入れるときだけ (MOD は EINVAL)。epoll は入れられず (入れ子の exclusive は
    // ない)、いっしょに使えるのは EXCLUSIVE_OK の印だけ。起こすのは Linux では 1 つ以上で、aios は待つものをみな起こす
    // (待つたびに見て回るので)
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
    let stale = ep.entries.get(&fd).is_some_and(|e| !e.file.upgrade().is_some_and(|f| Rc::ptr_eq(&f, &target)));
    if stale {
        ep.entries.remove(&fd);
    }
    match op {
        EPOLL_CTL_ADD => {
            if ep.entries.contains_key(&fd) {
                return Err(-EEXIST);
            }
            file::mark_epolled(&target);
            // epoll は開いたファイルを弱い参照で見る (閉じて落ちたら登録も消える): 棚にしまうと落ちないので、しまわない
            file::no_reuse(&target);
            let fs = target.borrow().fs_poll().map(|i| FsEntry::new(&i));
            let rd = if ready_now {
                ep.seq += 1;
                ep.seq
            } else {
                0
            };
            ep.entries.insert(fd, Entry { file: Rc::downgrade(&target), events, data, last: 0, last_gen: target.borrow().event_gen().wrapping_sub(1), fs, rd });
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
            if ready_now && e.rd == 0 {
                ep.seq += 1;
                let s = ep.seq;
                if let Some(e) = ep.entries.get_mut(&fd) {
                    e.rd = s;
                }
            }
        }
        EPOLL_CTL_DEL => {
            ep.entries.remove(&fd).ok_or(-ENOENT)?;
        }
        _ => return Err(crate::why::inval()),
    }
    drop(ep);
    // ファイルシステムに聞くもの (FUSE) は、入れたときと変えたときに聞く (Linux の ep_insert と ep_modify の ep_item_poll。
    // 眠るので、借りずに)
    let fsi = if op != EPOLL_CTL_DEL { target.borrow().fs_poll() } else { None };
    if let Some(ino) = fsi {
        let m = ino.poll(events);
        set_fs_mask(&ep_rc, fd, &ino, m, true);
    }
    let _ = EPOLLPRI;
    // この epoll で眠っているものを起こしなおす (見張るものが変わった。印はこの epoll の場所)
    proc::poll_wake(key);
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
    loop {
        ask_fs(&ep);
        let got = {
            let _p = crate::prof::span("epoll:collect");
            ep.borrow_mut().collect(max as usize, true)
        };
        if !got.is_empty() {
            let mut buf = alloc::vec![0u8; got.len() * EVENT_SIZE];
            for (i, (ev, data)) in got.iter().enumerate() {
                buf[i * EVENT_SIZE..i * EVENT_SIZE + 4].copy_from_slice(&ev.to_le_bytes());
                buf[i * EVENT_SIZE + EVENT_DATA..i * EVENT_SIZE + EVENT_DATA + 8].copy_from_slice(&data.to_le_bytes());
            }
            proc::current().pt().copy_out(events, &buf).ok_or(-EFAULT)?;
            return Ok(got.len() as i64);
        }
        if deadline.is_some_and(|d| crate::timer::uptime_ns() >= d) {
            return Ok(0);
        }
        // 聞いているあいだに起こされていたら、眠らずにもう 1 回
        if ep.borrow().woken() {
            continue;
        }
        // 見張っているものの印 (と、epoll_ctl で起こしなおすためのこの epoll の場所) で眠る。
        // 印のわからないものがあれば、何でも起こしてもらう。印がないと、どこかのパイプに書くたびに
        // 起こされる (Firefox の AudioIPC のスレッドが 1 秒に何百回も起きていた)
        // (借りたまま眠らないように、印は先に)
        let _p = crate::prof::span("epoll:sleep");
        let keys = ep.borrow().keys(Rc::as_ptr(&ep) as usize);
        proc::poll_sleep_ns(keys, deadline.unwrap_or(0))?;
    }
}

/// epoll_pwait2: 待つ時間は timespec (NULL なら無限)
pub fn pwait2(epfd: i64, events: usize, max: i64, ts: usize) -> Result<i64, i64> {
    let t = if ts == 0 {
        None
    } else {
        let mut b = [0u8; 16];
        proc::current().pt().copy_in(&mut b, ts).ok_or(-EFAULT)?;
        let ns = u64::from_le_bytes(b[..8].try_into().unwrap()) * 1_000_000_000 + u64::from_le_bytes(b[8..].try_into().unwrap());
        Some(ns)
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
pub fn fdinfo(ep: &EpollRef) -> alloc::string::String {
    let mut s = alloc::string::String::new();
    for (fd, e) in ep.borrow().entries.iter() {
        let Some(f) = e.file.upgrade() else { continue };
        let (pos, st) = {
            let f = f.borrow();
            (f.offset, f.stat())
        };
        s.push_str(&alloc::format!("tfd: {:8} events: {:8x} data: {:16x}  pos:{} ino:{:x} sdev:{:x}\n", fd, e.events, e.data, pos, st.ino, st.kdev()));
    }
    s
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
    let fd = proc::current().files().add(file::new(Kind::Ops(Rc::new(EventFdFile(e))), fl), flags & EFD_CLOEXEC != 0, 0).ok_or(-24)?;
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
    fn fdinfo(&self) -> alloc::string::String {
        fdinfo(&self.0)
    }
    fn debug_state(&self, _desc: &str, _rw: &str) -> Option<alloc::string::String> {
        Some(alloc::format!("epoll{}", self.0.borrow().debug()))
    }
    fn readiness(&self) -> (bool, bool, bool) {
        (self.0.borrow_mut().readable(), false, false)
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
    fn stream(&self) -> bool {
        true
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
    fn fdinfo(&self) -> alloc::string::String {
        eventfd_fdinfo(&self.0)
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
}
