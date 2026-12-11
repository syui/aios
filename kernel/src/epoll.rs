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
const EBADF: i64 = 9;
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

const EPOLL_CTL_ADD: u64 = 1;
const EPOLL_CTL_DEL: u64 = 2;
const EPOLL_CTL_MOD: u64 = 3;

/// aarch64 の struct epoll_event (パックされない: u32 + 詰め物 + u64 = 16 バイト)
const EVENT_SIZE: usize = 16;

struct Entry {
    file: Weak<RefCell<file::OpenFile>>,
    events: u32,
    data: u64,
    /// EPOLLET 用: 前に知らせたビットと世代
    last: u32,
    last_gen: u64,
    /// ファイルシステムに聞くもの (FUSE)
    fs: Option<FsEntry>,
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
    /// 知らせることのある (fd, events, data) を集める。consume なら EPOLLET/ONESHOT の状態を進める
    fn collect(&mut self, max: usize, consume: bool) -> alloc::vec::Vec<(u32, u64)> {
        let mut out = alloc::vec::Vec::new();
        self.entries.retain(|_, e| e.file.strong_count() > 0);
        for e in self.entries.values_mut() {
            if out.len() >= max {
                break;
            }
            let want = e.events | EPOLLERR | EPOLLHUP;
            // ファイルシステムに聞くもの: ready list にいて、聞いたビットがあれば知らせる。知らせたら、EPOLLET と
            // ONESHOT でなければ ready list に残る (Linux の ep_send_events)
            if let Some(fs) = &mut e.fs {
                let ready = fs.mask & want;
                if !fs.ready || e.events & !(EPOLLET | EPOLLONESHOT) == 0 {
                    continue;
                }
                if consume && (ready == 0 || e.events & (EPOLLET | EPOLLONESHOT) != 0) {
                    fs.ready = false;
                }
                if ready != 0 {
                    out.push((ready, e.data));
                    if consume && e.events & EPOLLONESHOT != 0 {
                        e.events &= EPOLLET | EPOLLONESHOT;
                    }
                }
                continue;
            }
            let Some(f) = e.file.upgrade() else { continue };
            let now = mask_of(&f);
            let now_gen = f.borrow().event_gen();
            let mut ready = now & want;
            if e.events & EPOLLET != 0 && now_gen == e.last_gen {
                ready &= !e.last;
            }
            if consume {
                e.last = now;
                e.last_gen = now_gen;
            }
            if e.events & !(EPOLLET | EPOLLONESHOT) == 0 {
                // ONESHOT で止められているもの
                continue;
            }
            if ready != 0 {
                out.push((ready, e.data));
                if consume && e.events & EPOLLONESHOT != 0 {
                    e.events &= EPOLLET | EPOLLONESHOT;
                }
            }
        }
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
                let on = events & !(EPOLLET | EPOLLONESHOT) != 0;
                let fs = e.fs.as_mut()?;
                let ino = fs.ino.upgrade()?;
                let w = ino.poll_wakes().map_or(0, |w| w.1);
                if w != fs.wakes {
                    fs.wakes = w;
                    fs.ready |= on;
                }
                (fs.ready && on).then_some((fd, ino, events | EPOLLERR | EPOLLHUP))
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
    let Some(e) = b.entries.get_mut(&fd) else { return };
    let want = e.events | EPOLLERR | EPOLLHUP;
    let Some(fs) = e.fs.as_mut().filter(|fs| fs.ino.upgrade().is_some_and(|i| Rc::ptr_eq(&i, ino))) else { return };
    fs.mask = m;
    if insert {
        fs.ready |= m & want != 0;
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

fn epoll_of(fd: i64) -> Result<EpollRef, i64> {
    let f = proc::current().files().get(fd as u64).cloned().ok_or(-EBADF)?;
    let b = f.borrow();
    match b.kind.ops::<EpollFile>() {
        Some(e) => Ok(e.0.clone()),
        _ => Err(crate::why::inval()),
    }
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

pub fn ctl(epfd: i64, op: u64, fd: i64, ev: usize) -> Result<i64, i64> {
    let ep = epoll_of(epfd)?;
    let key = Rc::as_ptr(&ep) as usize;
    let target = proc::current().files().get(fd as u64).cloned().ok_or(-EBADF)?;
    // poll のできないもの (ふつうのファイルやディレクトリ、/dev/null など) は EPERM (Linux の file_can_poll。前の aios は
    // 入れて、いつも読める・書けると答えていた)
    if !pollable(&target.borrow()) {
        return Err(-EPERM);
    }
    // 自分を入れるのは EINVAL (Linux の do_epoll_ctl の f.file == tf.file。輪になる入れ子は ep_loop_check の ELOOP)
    let target_ep = target.borrow().kind.ops::<EpollFile>().map(|e| e.0.clone());
    if target_ep.as_ref().is_some_and(|e| Rc::ptr_eq(e, &ep)) {
        return Err(crate::why::inval());
    }
    let (events, data) = if op == EPOLL_CTL_DEL {
        (0, 0)
    } else {
        let mut b = [0u8; EVENT_SIZE];
        proc::current().pt().copy_in(&mut b, ev).ok_or(-EFAULT)?;
        (u32::from_le_bytes(b[0..4].try_into().unwrap()), u64::from_le_bytes(b[8..16].try_into().unwrap()))
    };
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
            ep.entries.insert(fd, Entry { file: Rc::downgrade(&target), events, data, last: 0, last_gen: target.borrow().event_gen().wrapping_sub(1), fs });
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
        let m = ino.poll(events | EPOLLERR | EPOLLHUP);
        set_fs_mask(&ep_rc, fd, &ino, m, true);
    }
    let _ = EPOLLPRI;
    // この epoll で眠っているものを起こしなおす (見張るものが変わった。印はこの epoll の場所)
    proc::poll_wake(key);
    Ok(0)
}

/// epoll_pwait (timeout はミリ秒、-1 で無限) / epoll_pwait2 (timespec)
pub fn pwait(epfd: i64, events: usize, max: i64, timeout_ns: Option<u64>) -> Result<i64, i64> {
    if max <= 0 {
        return Err(crate::why::inval());
    }
    let ep = epoll_of(epfd)?;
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
                buf[i * EVENT_SIZE + 8..i * EVENT_SIZE + 16].copy_from_slice(&data.to_le_bytes());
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
        s.push_str(&alloc::format!("tfd: {:8} events: {:8x} data: {:16x}  pos:{} ino:{:x} sdev:{:x}\n", fd, e.events | EPOLLERR | EPOLLHUP, e.data, pos, st.ino, st.kdev()));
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

pub fn write(e: &EventFdRef, src: &[u8], nonblock: bool) -> Result<usize, i64> {
    if src.len() < 8 {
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
