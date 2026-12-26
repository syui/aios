// 箱の volume のディスクの上限 (ext4 の project の割りあて: doc/fs.md の「ディレクトリの木ごとの上限」)。aibox -b DIR:PATH:size=10g が
// aiosd に頼み (ask)、root の aiosd がつける (limit)
//
//   頼むほうは、そのディレクトリを開いた fd の番号だけを言う。aiosd は、つないだプロセスの pidfd からその fd を写しとる
//   (pidfd_getfd)。パスでは聞かないので、aiosd の目で、頼んだ人に見えないところをさわることはない。持ち主でなければ断る
//
//   project の番号は、そのディレクトリの inode の番号 (ファイルシステムの中で 1 つだけ。表はいらない)。はじめてのときは、木を 1 度
//   たどって番号をつける (Q_SETQUOTA を先にするので、そのあいだに書かれたものも数えられる)。割りあての量は、カーネルのメモリの中だけ
//   なので、起動のあとのはじめてのときも、たどって数える。そのあとは、上限を書くだけ
#![allow(dead_code)]
use serde_json::{Value, json};
use std::collections::HashSet;
use std::ffi::{CString, OsStr};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};

/// いちばん小さい上限
pub const LEAST: u64 = 1 << 20;

/// dir (中のものも) に、size バイトまでの上限をつけてもらう
pub fn ask(sock: &str, dir: &Path, size: u64) -> Result<(), String> {
    use std::io::{BufRead, BufReader, Write};
    let d = File::open(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut c = UnixStream::connect(sock).map_err(|e| format!("{sock}: {e}"))?;
    let mut line = String::new();
    writeln!(c, "{}", json!({ "op": "volume", "fd": d.as_raw_fd(), "size": size })).map_err(|e| format!("aiosd: {e}"))?;
    BufReader::new(&c).read_line(&mut line).map_err(|e| format!("aiosd: {e}"))?;
    let r: Value = serde_json::from_str(&line).unwrap_or_default();
    if r["ok"] == true { Ok(()) } else { Err(format!("{}: {}", dir.display(), r["err"].as_str().unwrap_or("no answer from aiosd"))) }
}

/// file_getattr / file_setattr の struct file_attr
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Attr {
    xflags: u64,
    extsize: u32,
    nextents: u32,
    projid: u32,
    cowextsize: u32,
}

/// quotactl_fd の struct if_dqblk
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Quota {
    bhard: u64,
    bsoft: u64,
    space: u64,
    ihard: u64,
    isoft: u64,
    inodes: u64,
    btime: u64,
    itime: u64,
    valid: u32,
    pad: u32,
}

const SYS_QUOTACTL_FD: libc::c_long = 443;
const SYS_FILE_GETATTR: libc::c_long = 468;
const SYS_FILE_SETATTR: libc::c_long = 469;
const SO_PEERPIDFD: libc::c_int = 77;
const XFLAG_PROJINHERIT: u64 = 0x200;
const PRJQUOTA: u32 = 2;
const Q_GETQUOTA: u32 = 0x80_0007;
const Q_SETQUOTA: u32 = 0x80_0008;
const BLIMITS: u32 = 1;
const SPACE: u32 = 2;
const ILIMITS: u32 = 4;
const INODES: u32 = 8;

fn sys(r: libc::c_long) -> io::Result<libc::c_long> {
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r) }
}

fn get(at: RawFd, name: &CString) -> io::Result<Attr> {
    let mut a = Attr::default();
    sys(unsafe { libc::syscall(SYS_FILE_GETATTR, at, name.as_ptr(), &mut a, size_of::<Attr>(), libc::AT_SYMLINK_NOFOLLOW) }).map(|_| a)
}

fn set(at: RawFd, name: &CString, a: &Attr) -> io::Result<()> {
    sys(unsafe { libc::syscall(SYS_FILE_SETATTR, at, name.as_ptr(), a, size_of::<Attr>(), libc::AT_SYMLINK_NOFOLLOW) }).map(|_| ())
}

fn quota(fd: RawFd, cmd: u32, id: u32, q: &mut Quota) -> io::Result<()> {
    sys(unsafe { libc::syscall(SYS_QUOTACTL_FD, fd, cmd << 8 | PRJQUOTA, id, q as *mut Quota) }).map(|_| ())
}

fn stat(at: RawFd, name: &CString) -> io::Result<libc::stat> {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    sys(unsafe { libc::fstatat(at, name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) }.into()).map(|_| st)
}

/// root の下の rel のディレクトリ (リンクを通らず、ほかのマウントに出ない)
fn dir_in(root: RawFd, rel: &Path) -> io::Result<OwnedFd> {
    let name = CString::new(rel.as_os_str().as_bytes())?;
    let mut how: libc::open_how = unsafe { std::mem::zeroed() };
    how.flags = (libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) as u64;
    how.resolve = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_SYMLINKS | libc::RESOLVE_NO_XDEV;
    let fd = sys(unsafe { libc::syscall(libc::SYS_openat2, root, name.as_ptr(), &how, size_of::<libc::open_how>()) })?;
    Ok(unsafe { OwnedFd::from_raw_fd(fd as RawFd) })
}

/// たどって番号 id をつけながら、もうついていたものの量を数える (つけたものは、カーネルが数える)
struct Walk {
    dev: u64,
    id: u32,
    /// もう見た、名前の 2 つ以上あるもの
    seen: HashSet<u64>,
    space: u64,
    inodes: u64,
}

impl Walk {
    /// at の中の name。old は、そのディレクトリに前から番号がついていたか。name がディレクトリなら、それに前から番号がついていたか
    fn one(&mut self, at: RawFd, name: &CString, old: bool) -> io::Result<Option<bool>> {
        let st = stat(at, name)?;
        let kind = st.st_mode & libc::S_IFMT;
        let dir = kind == libc::S_IFDIR;
        if st.st_dev as u64 != self.dev || !dir && st.st_nlink > 1 && !self.seen.insert(st.st_ino as u64) {
            return Ok(None);
        }
        let mut count = || {
            self.space += st.st_blocks as u64 * 512;
            self.inodes += 1;
        };
        if !dir && kind != libc::S_IFREG {
            // リンクや FIFO の番号は、見ることも、あとからつけることもできない (Linux と同じ)。番号のあるディレクトリに作ったものは持つ
            if old {
                count();
            }
            return Ok(None);
        }
        let a = get(at, name)?;
        let had = a.projid == self.id;
        if had {
            count();
        }
        let want = Attr { projid: self.id, xflags: a.xflags | if dir { XFLAG_PROJINHERIT } else { 0 }, ..a };
        if !had || want.xflags != a.xflags {
            set(at, name, &want)?;
        }
        Ok(dir.then_some(had))
    }

    fn tree(&mut self, root: RawFd) -> io::Result<()> {
        let mut todo = vec![(PathBuf::from("."), self.one(root, &c".".into(), false)?.unwrap_or(false))];
        while let Some((rel, old)) = todo.pop() {
            // 見ているあいだに消えたり、動いたりしたもの
            let gone = |e: &io::Error| matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR | libc::ELOOP | libc::ESTALE));
            let d = match dir_in(root, &rel) {
                Ok(d) => d,
                Err(e) if gone(&e) || e.raw_os_error() == Some(libc::EXDEV) => continue,
                Err(e) => return Err(e),
            };
            for e in std::fs::read_dir(format!("/proc/self/fd/{}", d.as_raw_fd()))? {
                let name = e?.file_name();
                match self.one(d.as_raw_fd(), &CString::new(OsStr::as_bytes(&name))?, old) {
                    Ok(Some(old)) => todo.push((rel.join(&name), old)),
                    Ok(None) => {}
                    Err(e) if gone(&e) => {}
                    Err(e) => return Err(io::Error::new(e.kind(), format!("{}: {e}", rel.join(&name).display()))),
                }
            }
        }
        Ok(())
    }
}

/// 頼んだ人 (uid。c の相手) のディレクトリに上限をつける (aiosd が呼ぶ)
pub fn limit(req: &Value, uid: u32, c: &UnixStream) -> Result<(), String> {
    let size = req["size"].as_u64().filter(|&s| s == 0 || s >= LEAST).ok_or("size: 1 MiB or more (0: no limit)")?;
    let theirs = req["fd"].as_i64().and_then(|n| RawFd::try_from(n).ok()).ok_or("fd: ?")?;
    let e = |what: &'static str| move |e: io::Error| format!("{what}: {e}");
    let mut pidfd: RawFd = -1;
    let mut len = size_of::<RawFd>() as libc::socklen_t;
    sys(unsafe { libc::getsockopt(c.as_raw_fd(), libc::SOL_SOCKET, SO_PEERPIDFD, (&raw mut pidfd).cast(), &mut len) }.into()).map_err(e("who asks"))?;
    let pidfd = unsafe { OwnedFd::from_raw_fd(pidfd) };
    let fd = sys(unsafe { libc::syscall(libc::SYS_pidfd_getfd, pidfd.as_raw_fd(), theirs, 0) }).map_err(e("the directory"))?;
    let given = unsafe { OwnedFd::from_raw_fd(fd as RawFd) };
    // 開きなおす (O_PATH のものかもしれず、位置と印は頼んだ人と同じもの)
    let dir = dir_in(given.as_raw_fd(), Path::new(".")).map_err(e("the directory"))?;
    let (d, here) = (dir.as_raw_fd(), CString::from(c"."));
    let st = stat(d, &here).map_err(e("the directory"))?;
    if st.st_uid != uid && uid != 0 {
        return Err("not your directory".into());
    }
    // 同じものを 2 つ同時に数えない (ほかの人のものは待たせない)
    sys(unsafe { libc::flock(d, libc::LOCK_EX) }.into()).map_err(e("lock"))?;
    let id = u32::try_from(st.st_ino).map_err(|_| "this file system has no project quotas")?;
    let no = |e: io::Error| match e.raw_os_error() {
        Some(libc::ENOSYS | libc::EOPNOTSUPP | libc::ENOTTY | libc::ESRCH) => "this file system has no project quotas (ext4 has)".to_string(),
        _ => format!("quota: {e}"),
    };
    let mut q = Quota::default();
    quota(d, Q_GETQUOTA, id, &mut q).map_err(no)?;
    let counted = q.inodes > 0 && get(d, &here).is_ok_and(|a| a.projid == id && a.xflags & XFLAG_PROJINHERIT != 0);
    if size == 0 && !counted {
        return Ok(());
    }
    // 中身のあるファイルは 1 ブロックは使うので、空のものだけで inode を使いきれないように
    let mut new = Quota { bhard: size / 1024, ihard: if size == 0 { 0 } else { (size / 4096).max(1024) }, valid: BLIMITS | ILIMITS, ..Default::default() };
    if counted {
        return quota(d, Q_SETQUOTA, id, &mut new).map_err(no);
    }
    new.valid |= SPACE | INODES;
    quota(d, Q_SETQUOTA, id, &mut new).map_err(no)?;
    let mut w = Walk { dev: st.st_dev as u64, id, seen: HashSet::new(), space: 0, inodes: 0 };
    let done = w.tree(d).and_then(|_| {
        quota(d, Q_GETQUOTA, id, &mut q)?;
        quota(d, Q_SETQUOTA, id, &mut Quota { space: q.space + w.space, inodes: q.inodes + w.inodes, valid: SPACE | INODES, ..Default::default() })
    });
    done.map_err(|e| {
        // とちゅうの数のままにしない (次は、はじめから数える)
        let _ = quota(d, Q_SETQUOTA, id, &mut Quota { valid: BLIMITS | ILIMITS | SPACE | INODES, ..Default::default() });
        no(e)
    })
}
