// devpts: mount -t devpts ごとに別の、疑似端末の組 (Linux の fs/devpts/inode.c)。部屋 (aibox) やコンテナの /dev/pts に
//   ptmx   開くと、この組に新しい端末が 1 つできる (/dev/ptmx は pts/ptmx へのリンクに。mode は ptmxmode、既定 000)
//   N      子の口。番号は組ごとに 0 から
// ほかの組と、機械の /dev/pts (tty.rs。/dev の tmpfs の中) の端末は、番号が同じでも開けない。子の口は端末そのものをさすので、
// 端末が閉じたあとに同じ番号のものができても、前に取っておいた口 (bind や O_PATH) からは開けない (EIO)。
// 名前を変える、リンク、消す、作るのは断る (Linux の simple_dir_inode_operations)
use crate::file::{Kind, O_NOCTTY};
use crate::tty::{self, Group, TtyRef};
use crate::cred::EACCES;
use crate::vfs::*;
use alloc::format;
use alloc::rc::{Rc, Weak};
use alloc::string::String;
use alloc::vec::Vec;
use core::any::Any;
use crate::cell::RefCell;
use core::cell::Cell;

const DEVPTS_MAGIC: u64 = 0x1cd1;
/// 1 つの組の端末の数 (装置の番号の minor が 8 ビットなので)
const MAX: usize = 256;
const NR_UNIX98_PTY_MAX: usize = 1 << 20;
/// みなの組をあわせた数 (Linux の pty.max 4096 から、はじめの namespace のための 1024 を引いたもの)。機械の /dev/pts は別に数える
pub const ALL_MAX: usize = 3072;
pub const RESERVE: usize = 1024;

#[derive(Clone, Copy)]
struct Attr {
    mode: u32,
    uid: u32,
    gid: u32,
    mtime: u64,
    ctime: u64,
}

impl Attr {
    fn new(mode: u32, uid: u32, gid: u32) -> Attr {
        let now = crate::timer::stamp_ns();
        Attr { mode, uid, gid, mtime: now, ctime: now }
    }
}

/// マウントのオプション (Linux の devpts_param_specs)
struct Opts {
    uid: Option<u32>,
    gid: Option<u32>,
    mode: u32,
    max: usize,
}

/// 子の口。組から外れたあとも (端末が閉じた)、取っておいた口の属性のために残る
struct Slave {
    index: usize,
    tty: TtyRef,
    attr: Cell<Attr>,
    gone: Cell<bool>,
}

/// 端末の組 1 つ
pub struct PtsFs {
    me: Weak<PtsFs>,
    fs: usize,
    opts: Opts,
    root: Cell<Attr>,
    ptmx: Cell<Attr>,
    ptys: RefCell<Vec<Option<Rc<Slave>>>>,
}

impl Drop for PtsFs {
    fn drop(&mut self) {
        fs_gone(self.fs);
    }
}

impl PtsFs {
    /// 新しい端末を、空いているいちばん小さい番号に置く。持ち主は開いた人 (オプションがあればそれ)
    fn add(self: &Rc<Self>) -> Result<TtyRef, i64> {
        if tty::all().len() >= ALL_MAX {
            return Err(-ENOSPC);
        }
        let mut v = self.ptys.borrow_mut();
        let i = v.iter().position(|p| p.is_none()).unwrap_or(v.len());
        if i >= self.opts.max.min(MAX) {
            return Err(-ENOSPC);
        }
        let c = crate::cred::current();
        let tty = tty::new_pty(i, Some(self.clone()));
        let attr = Cell::new(Attr::new(self.opts.mode, self.opts.uid.unwrap_or(c.fsuid), self.opts.gid.unwrap_or(c.fsgid)));
        let e = Some(Rc::new(Slave { index: i, tty: tty.clone(), attr, gone: Cell::new(false) }));
        if i == v.len() { v.push(e) } else { v[i] = e }
        Ok(tty)
    }
}

impl Group for PtsFs {
    fn ttys(&self) -> Vec<TtyRef> {
        self.ptys.borrow().iter().flatten().map(|s| s.tty.clone()).collect()
    }

    fn remove(&self, i: usize) {
        let gone = self.ptys.borrow_mut().get_mut(i).and_then(|p| p.take());
        if let Some(s) = gone {
            s.gone.set(true);
        }
    }

    fn inode(&self, i: usize, tty: &TtyRef, master: bool) -> InodeRef {
        let fs = self.me.upgrade().unwrap();
        let node = if master {
            Node::Ptmx
        } else {
            let now = self.ptys.borrow().get(i).cloned().flatten().filter(|s| Rc::ptr_eq(&s.tty, tty));
            // 親の口が先に閉じた
            Node::Slave(now.unwrap_or_else(|| Rc::new(Slave { index: i, tty: tty.clone(), attr: Cell::new(Attr::new(self.opts.mode, 0, 0)), gone: Cell::new(true) })))
        };
        Rc::new(PtsInode { fs, node })
    }
}

enum Node {
    Root,
    Ptmx,
    Slave(Rc<Slave>),
}

pub struct PtsInode {
    fs: Rc<PtsFs>,
    node: Node,
}

/// mount(2): いつも新しい組 (Linux 4.7 から、newinstance は書いても書かなくても同じ)
pub fn mount(data: &str) -> Result<InodeRef, i64> {
    let mut o = Opts { uid: None, gid: None, mode: 0o600, max: NR_UNIX98_PTY_MAX };
    let mut ptmxmode = 0;
    for kv in data.split(',').filter(|s| !s.is_empty()) {
        let (k, v) = kv.split_once('=').unwrap_or((kv, ""));
        let bad = |_| crate::why::inval();
        match k {
            "newinstance" | "ro" | "rw" | "source" => {}
            "uid" => o.uid = Some(crate::ns::take_uid(v.parse().map_err(bad)?)?),
            "gid" => o.gid = Some(crate::ns::take_gid(v.parse().map_err(bad)?)?),
            "mode" => o.mode = u32::from_str_radix(v, 8).map_err(bad)? & 0o7777,
            "ptmxmode" => ptmxmode = u32::from_str_radix(v, 8).map_err(bad)? & 0o7777,
            "max" => o.max = v.parse().ok().filter(|n| (1..=NR_UNIX98_PTY_MAX).contains(n)).ok_or_else(|| crate::why::inval())?,
            _ => return Err(crate::why::inval()),
        }
    }
    // 根の持ち主は機械の root (Linux の new_inode のまま)、ptmx はマウントした人
    let c = crate::cred::current();
    let mut show = String::new();
    if let Some(u) = o.uid {
        show += &format!(",uid={}", u);
    }
    if let Some(g) = o.gid {
        show += &format!(",gid={}", g);
    }
    show += &format!(",mode={:03o},ptmxmode={:03o}", o.mode, ptmxmode);
    if o.max < NR_UNIX98_PTY_MAX {
        show += &format!(",max={}", o.max);
    }
    let fs = Rc::new_cyclic(|me| PtsFs { me: me.clone(), fs: new_fs_id(), opts: o, root: Cell::new(Attr::new(0o755, 0, 0)), ptmx: Cell::new(Attr::new(ptmxmode, c.fsuid, c.fsgid)), ptys: RefCell::new(Vec::new()) });
    set_fs_opts(fs.fs, show);
    set_fs_owner(fs.fs);
    let w: Weak<PtsFs> = Rc::downgrade(&fs);
    tty::add_group(w);
    Ok(Rc::new(PtsInode { fs, node: Node::Root }))
}

impl PtsInode {
    fn is_dir(&self) -> bool {
        matches!(self.node, Node::Root)
    }

    /// Linux と同じ番号: 根が 1、ptmx が 2、端末 N が N + 3
    fn ino(&self) -> u64 {
        match self.node {
            Node::Root => 1,
            Node::Ptmx => 2,
            Node::Slave(ref s) => s.index as u64 + 3,
        }
    }

    fn attr(&self) -> &Cell<Attr> {
        match &self.node {
            Node::Root => &self.fs.root,
            Node::Ptmx => &self.fs.ptmx,
            Node::Slave(s) => &s.attr,
        }
    }

    fn change(&self, f: impl FnOnce(&mut Attr)) -> Result<(), i64> {
        let mut a = self.attr().get();
        f(&mut a);
        a.ctime = crate::timer::stamp_ns();
        self.attr().set(a);
        Ok(())
    }
}

impl Inode for PtsInode {
    fn id(&self) -> (usize, u64) {
        (self.fs.fs, self.ino())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn meta(&self) -> Meta {
        let a = self.attr().get();
        let (kind, rdev, nlink) = match &self.node {
            Node::Root => (S_IFDIR, 0, 2),
            Node::Ptmx => (S_IFCHR, (5 << 8) | 2, 1),
            Node::Slave(s) => (S_IFCHR, crate::vfs::encode_dev((136, s.index as u32)), !s.gone.get() as u32),
        };
        Meta { ino: self.ino(), mode: kind | a.mode, nlink, uid: a.uid, gid: a.gid, size: 0, rdev, blocks: 0, mtime: a.mtime, ctime: a.ctime, atime: a.mtime, btime: None }
    }

    fn own_dev(&self) -> bool {
        !self.is_dir()
    }

    fn open_dev(&self, flags: u32) -> Result<Kind, i64> {
        match &self.node {
            Node::Root => Err(-EISDIR),
            Node::Ptmx => self.fs.add().map(Kind::PtyMaster),
            Node::Slave(s) => {
                tty::open_slave(&s.tty)?;
                if flags & O_NOCTTY == 0 {
                    tty::maybe_acquire(&s.tty);
                }
                Ok(Kind::Tty(s.tty.clone()))
            }
        }
    }

    fn read_at(&self, _: usize, _: &mut [u8]) -> Result<usize, i64> {
        Err(if self.is_dir() { -EISDIR } else { crate::why::inval() })
    }

    fn write_at(&self, _: usize, _: &[u8]) -> Result<usize, i64> {
        Err(if self.is_dir() { -EISDIR } else { crate::why::inval() })
    }

    fn truncate(&self, _: usize) -> Result<(), i64> {
        Err(if self.is_dir() { -EISDIR } else { crate::why::inval() })
    }

    fn readlink(&self) -> Result<String, i64> {
        Err(crate::why::inval())
    }

    fn lookup(&self, name: &str) -> Result<InodeRef, i64> {
        if !self.is_dir() {
            return Err(-ENOTDIR);
        }
        let node = if name == "ptmx" {
            Node::Ptmx
        } else {
            let i: usize = name.parse().map_err(|_| -ENOENT)?;
            // 「01」や「+1」は、その名前のものではない
            if format!("{}", i) != name {
                return Err(-ENOENT);
            }
            Node::Slave(self.fs.ptys.borrow().get(i).cloned().flatten().ok_or(-ENOENT)?)
        };
        Ok(Rc::new(PtsInode { fs: self.fs.clone(), node }))
    }

    fn readdir(&self) -> Result<Vec<DirEntry>, i64> {
        if !self.is_dir() {
            return Err(-ENOTDIR);
        }
        let mut v = alloc::vec![DirEntry { name: "ptmx".into(), ino: 2, mode: S_IFCHR }];
        for (i, p) in self.fs.ptys.borrow().iter().enumerate() {
            if p.is_some() {
                v.push(DirEntry { name: format!("{}", i), ino: i as u64 + 3, mode: S_IFCHR });
            }
        }
        Ok(v)
    }

    fn create(&self, _: &str, _: u32, node: NewNode) -> Result<InodeRef, i64> {
        Err(if matches!(node, NewNode::File) { -EACCES } else { -EPERM })
    }

    fn link(&self, _: &str, _: &InodeRef) -> Result<(), i64> {
        Err(-EPERM)
    }

    fn unlink(&self, _: &str, _: bool) -> Result<(), i64> {
        Err(-EPERM)
    }

    fn rename(&self, _: &str, _: &InodeRef, _: &str) -> Result<(), i64> {
        Err(-EPERM)
    }

    fn set_mode(&self, mode: u32) -> Result<(), i64> {
        self.change(|a| a.mode = mode & 0o7777)
    }

    fn set_owner(&self, uid: Option<u32>, gid: Option<u32>) -> Result<(), i64> {
        self.change(|a| {
            a.uid = uid.unwrap_or(a.uid);
            a.gid = gid.unwrap_or(a.gid);
        })
    }

    fn set_mtime(&self, ns: u64) -> Result<(), i64> {
        self.change(|a| a.mtime = ns)
    }

    fn statfs(&self) -> [u8; 120] {
        crate::tmpfs::statfs_bytes(DEVPTS_MAGIC, 4096, 0, 0, 0, 0)
    }
}
