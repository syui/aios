// 大きなロックなしの作る・消す: O_CREAT の openat と unlinkat (syscall::fast から)。
// ふつうの道は大きなロック (smp.rs) の中で、パスをたどり (vfs)、ext4 を書きかえ、fd を置く。いくつもの CPU でそれぞれの
// ディレクトリにファイルを作って消すと、1 つずつしか動かない (doc/bench/smp.md の create-unlink: 4 つで Linux の 1.47 倍の時間。
// Linux はディレクトリごとの i_rwsem と、グループごとのロックで、ちがうディレクトリなら同時に動く)。
// ここでは、ext4 の中は ext4 のロックをいっしょに持って (extfs.rs の fs_lock_shared: ちがうディレクトリなら同時に、同じ
// ディレクトリはディレクトリごとのロックで 1 つずつ)、そのほかはロックなしで:
//   - 親のディレクトリは statc の表で引く (ふつうの道の O_CREAT の openat と unlinkat が statc::learn_dir で覚えさせる)。
//     通ったディレクトリの版とマウントの版が同じなら、パスはいまもその inode をさす。許し (書けて通れるか) と、
//     いまもディレクトリかは、ext4 のロックの中で inode から読む
//   - ext4 の中は ExtFs::fast_create / fast_unlink: ふつうの道と同じ書きかたで、書きかえる前にみな確かめる (読むブロックが
//     みなキャッシュにある、名前がある / ない、すき間がある、使われていない ...)。どれかがだめなら何も変えずにふつうの道へ
//   - 名前が変わったことは、ふつうの道と同じく vfs::name_changed で、書きかえたあとに知らせる (パスの覚えの版、getdents の
//     版、statc の版の順)。statc の表に書くふつうの道は、statc の版を読んでから、パスの覚えがいまも正しいかを確かめる
//     (vfs::fast_stat_trail) ので、引いたあとにここで変えたものは、確かめで落ちるか、読んだ版が古いかのどちらか
//   - 読むだけのマウントか (EROFS) は、statc の答えのマウントの語 (vfs::mount_word) で (わからないものも、ふつうの道へ)。
//     引いたあとでマウントの表が変わったかは、ext4 のロックの中で全体の版をくらべる (still): 表を変えるほうは、版を進めて
//     から ext4 のロックを取って、ここの書きかえが終わるのを待つ (vfs::mounts_changed)
//   - fd は、大きなロックなしの open (file::fast_open) と同じく、表ごとのスピンロックの中で、いちばん小さい空いたところに
// ふつうの道へ行くもの (答えはふつうの道が出す: しくじりのわけも /proc/ai/why に): 作るもの・消すもののできごとを待つ
// inotify の見張りがいまある (inotify::count の数)、砂場 (landlock)、読むだけのマウントの中、fail の決まりがある、fd の表を
// ほかと分けている、ext4 でも tmpfs でもない、パスが statc の表で引けない (.. のあるもの、/dev や /proc、開いたディレクトリからのもの)、
// 名前がもうある (O_CREAT だけなら開く)、ないものを消す、ディレクトリ、索引 (htree) のあるディレクトリ、いま使われている
// もの (開いている、パスの覚えにある、棚にある)、読むブロックがキャッシュにない、そろそろ書き出すころ
// tmpfs (tmpfs::Fast) も同じ道で: ext4 のロックのかわりのものはないので、同じファイルシステムのロックをいっしょに持って (ふつうの道の
// tmpfs は、名前を変えるあいだ、ひとりで持つ)、ディレクトリのロックの中で
use crate::file::{self, Kind};
use crate::proc::Proc;
use crate::statc::Id;
use core::sync::atomic::Ordering::Relaxed;

/// 数: [0] 作った、[1] 消した、ふつうの道へ: [2] 形 (フラグ、見張り、砂場、マウント、fd の表)、[3] 親が statc の表にない、
/// [4] ext4 が断った (名前がある / ない、すき間、キャッシュにない、使われている、許し ...)。/proc/bkl に出す
pub static FAST_NS: crate::cell::Tally<5> = crate::cell::Tally::new();

fn note(i: usize) {
    FAST_NS.count(i);
}

const O_ACCMODE: u64 = 0o3;
const O_CREAT: u64 = 0o100;
const O_EXCL: u64 = 0o200;
const O_NOCTTY: u64 = 0o400;
const O_TRUNC: u64 = 0o1000;
const O_LARGEFILE: u64 = crate::arch::abi::O_LARGEFILE as u64;
const O_CLOEXEC: u64 = 0o2000000;

/// ロックなしの作る・消す・開く・stat の相手 (ext4 は 1 つずつ: extfs.rs がルートをマウントしたときに、さがしかたを register で
/// つなぐ。tmpfs はみなで 1 つ: tmpfs::Fast。Linux の RCU-walk と、そこから呼ぶファイルシステムの i_op にあたる)。どちらも、
/// ファイルシステムのロック (smp::fs_lock_shared) をいっしょに持って。番号 (Id) は (ファイルシステム, inode)
pub trait FastFs {
    /// dir に name を作る (作ったもの、その stat、inode の版)。できなければ None (ふつうの道へ)
    // [lockless]
    fn fast_create(&self, dir: Id, name: &str, mode: u32, c: &crate::cred::Cred) -> Option<(crate::vfs::InodeRef, file::Stat, u64)>;
    /// dir の name を消す
    // [lockless]
    fn fast_unlink(&self, dir: Id, name: &str, c: &crate::cred::Cred) -> FastUnlink;
    /// 覚えている inode の様子
    fn cached_meta(&self, ino: Id) -> Option<crate::vfs::Meta>;
    /// 開いているもの (なくならない inode) の様子。覚えになければ inode から
    // [lockless]
    fn inode_meta(&self, ino: Id) -> Option<crate::vfs::Meta>;
    /// dir の name が ino をさすことを dir のロックの中で確かめて、その様子
    fn fast_meta(&self, dir: Id, name: &str, ino: u64) -> Option<crate::vfs::Meta>;
    /// dir の name を引く (ないなら Some(None)、あれば Some((inode の番号, 様子, 版)))
    fn fast_lookup(&self, dir: Id, name: &str, c: &crate::cred::Cred) -> Option<Option<(u64, crate::vfs::Meta, u64)>>;
    /// dir の name (ino) を開く (want_dir ならディレクトリを、でなければふつうのファイルを)
    // [lockless]
    fn fast_open(&self, dir: Id, name: &str, ino: u64, perm: u32, want_dir: bool, c: &crate::cred::Cred) -> Option<crate::vfs::InodeRef>;
    /// dir の位置 pos から先の項目 ((位置, inode, mode, 名前の始まり, 名前の長さ)、名前は names に。max バイトに入るぶんと、
    /// 入らなかったはじめの 1 つ)
    // [lockless]
    fn fast_readdir(&self, dir: Id, pos: u64, max: usize, names: &mut alloc::vec::Vec<u8>) -> Option<Entries>;
    /// 終わりまで読んだディレクトリの位置
    // [lockless]
    fn dir_end(&self) -> u64 {
        i64::MAX as u64
    }
}

/// ディレクトリの項目: (位置, inode, mode, 名前の始まり, 名前の長さ)
pub type Entries = alloc::vec::Vec<(u64, u64, u32, u32, u8)>;

/// FastFs::fast_unlink の答え
#[derive(Clone, Copy, PartialEq)]
pub enum FastUnlink {
    /// 消した
    Done,
    /// ふつうの道へ (何も変えていない)
    No,
    /// ext4 のロックをひとりで持ちなおせば消せる (何も変えていない)
    Alone,
}

/// マウントしている、番号 fs の ext4 (ext4 のロックを持っているあいだだけ。外すほうは、ひとりで持って外す)
type Find = fn(&crate::smp::FsGuard, usize) -> Option<&dyn FastFs>;
static FIND: crate::cell::Once<Find> = crate::cell::Once::new();

/// さがしかたをつなぐ (extfs.rs: ルートをマウントしたとき)
pub fn register(find: Find) {
    if FIND.get().is_none() {
        FIND.set(find);
    }
}

/// 番号 fs のファイルシステム。ext4 でなければ tmpfs に聞く (tmpfs でもなければ、何を聞いても None)
// [lockless]
fn find(e: &crate::smp::FsGuard, fs: usize) -> &dyn FastFs {
    FIND.get().and_then(|f| f(e, fs)).unwrap_or(&crate::tmpfs::Fast)
}

/// 作る・消すに要るもの (ロックの外で見られるもの)
// [lockless]
fn usable(me: &Proc) -> bool {
    me.files.as_ref().is_some_and(|f| f.private()) && usable_any(me)
}

/// 開くのに要るもの (fd の表はほかのスレッドと分けていてもよい: file::fast_open が門を通って見る)
// [lockless]
fn usable_any(me: &Proc) -> bool {
    !crate::debug::FAIL_ON.load(Relaxed) && !me.has_cred_work(crate::proc::CRED_SANDBOX) && watch_free()
}

/// 作る・消すのできごとを待つ見張りも、こわすかもしれないリースや delegation もない (ext4 のロックの中でもう一度見る:
/// inotify::add_watch は、印を立ててから ext4 のロックを取って、いま書きかえているものが終わるのを待つ)
// [lockless]
fn watch_free() -> bool {
    crate::vfs::notify::NAME_WATCHED.load(Relaxed) == 0 && file::OPEN_WATCHED.load(Relaxed) == 0 && file::LEASES.load(Relaxed) == 0
}

/// マウントの語 mnt のところに書いてよいか (わからなければ false)
fn writable(mnt: u64) -> bool {
    mnt != 0 && mnt & crate::vfs::WORD_RO == 0
}

/// 書きかえる前に、ext4 のロックの中で: 見張りがなく、マウントの表が、statc で引く前に読んだ全体の版 epoch のときのまま
fn still(epoch: u64) -> bool {
    watch_free() && crate::statc::epoch() == epoch
}

/// ユーザーのパスを buf に写して、(親のディレクトリの部分の長さ, 最後の名前) に分ける (/name の親は /、name の親は
/// いまのディレクトリ: 長さ 0)。最後が / のもの、. や .. は None
fn split<'a>(me: &Proc, pathp: usize, buf: &'a mut [u8; 256]) -> Option<(usize, &'a str)> {
    let n = crate::statc::user_path(me, pathp, buf)?;
    let path = &buf[..n];
    if path.is_empty() || path.ends_with(b"/") {
        return None;
    }
    let cut = path.iter().rposition(|&b| b == b'/');
    let name = core::str::from_utf8(&path[cut.map_or(0, |c| c + 1)..]).ok()?;
    if name == "." || name == ".." || name.len() > 255 {
        return None;
    }
    let dlen = match cut {
        Some(0) => 1,
        Some(c) => c,
        None => 0,
    };
    Some((dlen, name))
}

/// 名前を別のところへ写す (buf の親の部分を statc に渡すあいだも使えるように)
fn copy_name<'a>(name: &str, out: &'a mut [u8; 256]) -> &'a str {
    out[..name.len()].copy_from_slice(name.as_bytes());
    core::str::from_utf8(&out[..name.len()]).unwrap_or("")
}

/// syscall::fast の openat で O_CREAT のもの (file::fast_open が引けなかったとき)
pub fn fast_create(me: &Proc, dirfd: i64, pathp: usize, flags: u64, mode: u64) -> Option<i64> {
    if flags & O_CREAT == 0 {
        return None;
    }
    if flags & !(O_ACCMODE | O_CREAT | O_EXCL | O_NOCTTY | O_TRUNC | O_LARGEFILE | O_CLOEXEC) != 0 || flags & O_ACCMODE == O_ACCMODE {
        note(2);
        return None;
    }
    // 開いたものが多ければ、数えるふつうの道 (file::room)
    if !usable(me) || !file::roomy() {
        note(2);
        return None;
    }
    let files = me.files.as_ref()?;
    let t = files.get();
    // いちばん小さい空いた fd (表を伸ばすのはふつうの道で)。表はこのスレッドだけのものなので、作るあいだも空いたまま
    let Some(fd) = t.free_fd(0, t.fds.len().min(t.nofile)) else {
        note(2);
        return None;
    };
    let mut buf = [0u8; 256];
    let mut name_buf = [0u8; 256];
    let Some((dlen, name)) = split(me, pathp, &mut buf).map(|(d, n)| (d, copy_name(n, &mut name_buf))) else {
        note(2);
        return None;
    };
    let mut norm = [0u8; crate::statc::PATH];
    let (epoch, seen) = (crate::statc::epoch(), crate::vfs::mounts_ver());
    let Some((dir, klen, mnt)) = crate::statc::dir_lookup(me, dirfd, &buf[..dlen], &mut norm) else {
        note(3);
        return None;
    };
    if !writable(mnt) {
        note(2);
        return None;
    }
    let mode = mode as u32 & 0o7777 & !t.umask;
    // 作る前の (親, 名前) の箱の版 (作ったあとに statc::learn_new で、新しい名前を表に書くかどうか)
    let before = crate::statc::box_ver(crate::statc::name_box(dir, crate::vfs::name_hash(name)));
    let guard = crate::smp::fs_lock_shared();
    // 引いてから、だれも名前を変えはじめていないか (vfs::renaming): 引いたパスが、この親の名前のままなら、作ったものの名前にしてよい
    let made = if still(epoch) && crate::vfs::mounts_ver() == seen { find(&guard, dir.0).fast_create(dir, name, mode, &me.cred) } else { None };
    let Some((ino, st, ver)) = made else {
        drop(guard);
        note(4);
        return None;
    };
    // 開いたファイル (ふつうの道の open_found と同じ: パスは先頭 / なしの畳んだもの) を fd に置くのも ext4 のロックの中で:
    // リースを置く人は、このロックをひとりで取って、途中の open が fd を置くのを待つ (file::Quiet)
    let id = ino.id();
    let key = core::str::from_utf8(&norm[..klen]).unwrap_or("");
    let full = if key.is_empty() { alloc::string::String::from(name) } else { alloc::format!("{}/{}", key, name) };
    let f = file::new(Kind::Inode(ino, crate::home::Spot::fast(full, mnt, crate::vfs::mnt_tag(me), seen)), crate::sysfile::file_flags(flags));
    file::fast_install(t, fd, f, flags & O_CLOEXEC != 0);
    drop(guard);
    // 書きかえたあとに (ext4 のロックの外でよい: 版を進めるのは、書きかえたあとならいつでも)
    crate::vfs::name_changed(dir, name);
    // 作ったばかりのファイルの stat も、ロックなしで答えられるように (Linux の d_instantiate)
    crate::statc::learn_new(me, &norm[..klen], name, dir, before, id, st, ver);
    note(0);
    Some(fd as i64)
}

/// 大きなロックなしの open の、棚にないもの (file::fast_open から): statc の表で、畳んだパス key がいまも at (st_dev と
/// inode の番号。ext4 のふつうのファイル) をさし、リンクをたどらずに着くと確かめたもの。親のディレクトリを表で引き、ext4 のロック (いっしょに)
/// の中で、名前がいまも ino をさして呼んだ人が読めれば (書く口なら書けて、動かしているプログラムでもなければ:
/// ExtFs::fast_open)、ふつうの道の open_found と同じ OpenFile (パスは key。読むだけの口なら、閉じたら棚にしまってよい印
/// つき) を fd に置く。Linux の open が dcache と inode だけで開くのと同じ。だめなら None (ふつうの道へ)。base は開いている
/// ディレクトリから引いたときのそのディレクトリ (statc::parent_dir)、mnt は表の答えのマウントの語、epoch と seen は表を引く前に
/// 読んだ statc の全体の版と、名前の版 (vfs::mounts_ver)
#[allow(clippy::too_many_arguments)]
pub fn fast_open(me: &Proc, slot: file::Slot, key: &[u8], at: (u64, u64), flags: u64, base: Option<(usize, Id)>, mnt: u64, (epoch, seen): (u64, u64)) -> Option<i64> {
    if !usable_any(me) {
        return None;
    }
    let id = (crate::vfs::dev_fs(at.0)?, at.1);
    let perm = match flags & O_ACCMODE {
        0 => crate::cred::R,
        1 => crate::cred::W,
        _ => crate::cred::R | crate::cred::W,
    };
    let write = perm & crate::cred::W != 0;
    // 読むだけのマウントのものはふつうの道が EROFS を、動かしているかもしれないプログラムは ETXTBSY を。マウントがわからないものも
    // ふつうの道で
    if mnt == 0 || !file::roomy() || write && (!writable(mnt) || crate::proc::maybe_executing(id)) {
        return None;
    }
    let (parent, name) = match key.iter().rposition(|&b| b == b'/') {
        Some(c) => (&key[..c], &key[c + 1..]),
        None => (&key[..0], key),
    };
    let name = core::str::from_utf8(name).ok().filter(|n| !n.is_empty())?;
    let path = core::str::from_utf8(key).ok()?;
    // 親とちがうファイルシステムのもの (ファイルの上にかぶせたもの) は、親の中の名前でない
    let dir = crate::statc::parent_dir(me, parent, base).filter(|d| d.0 == id.0)?;
    // 開くのも fd に置くのも ext4 のロックの中で (ふつうの道の unlink は、ひとりで持つそのロックの中で、棚と表のものから
    // 印を落とす: file::shelf_forget)。fd を置くときに通る門は、ext4 のロックより先に (順は proc::Gate)
    let _gate = file::gate_wait(me.files.as_ref()?);
    let e = crate::smp::fs_lock_shared();
    if !still(epoch) || crate::vfs::mounts_ver() != seen {
        return None;
    }
    // O_DIRECTORY (opendir) はディレクトリを (呼ぶ側の file::fast_open が、表でディレクトリと確かめたもの)
    let want_dir = flags & crate::arch::abi::O_DIRECTORY as u64 != 0;
    let ino = find(&e, id.0).fast_open(dir, name, id.1, perm, want_dir, &me.cred)?;
    let f = file::new(Kind::Inode(ino, crate::home::Spot::fast(alloc::string::String::from(path), mnt, crate::vfs::mnt_tag(me), seen)), crate::sysfile::file_flags(flags));
    // 閉じたら棚にしまってよいのは、読むだけの口のふつうのファイル (ふつうの道の open_found と同じ)
    if !write && !want_dir {
        file::reuse_on(&f);
    }
    let fd = file::place(slot, f, flags & O_CLOEXEC != 0);
    Some(fd as i64)
}

/// 大きなロックなしの stat で、表の答えの stat が古いもの (inode を書いたあと。名前と inode の番号は正しい): ディレクトリ
/// dir の名前 name がいまも id をさしていれば、ext4 の inode の覚えからいまの stat (Linux の stat が dentry の先の inode
/// から読むのと同じ)。だめなら None (ふつうの道へ)
// [lockless]
pub fn fresh_stat(dir: Id, name: &str, id: Id) -> Option<file::Stat> {
    let e = crate::smp::fs_lock_shared();
    if dir.0 != id.0 {
        return None;
    }
    find(&e, id.0).fast_meta(dir, name, id.1).map(|m| file::Stat::of_meta(&m, id.0))
}

/// 表の答えの stat が古いもの (inode を書いたあと) を、ext4 の inode の覚え (metas) から (覚えになければ None)。名前が
/// いまもその inode をさすかは、呼ぶ側が読んだあとで表の版を見なおして確かめる (statc::now_stat)
// [lockless]
pub fn cached_stat(id: Id) -> Option<file::Stat> {
    let e = crate::smp::fs_lock_shared();
    find(&e, id.0).cached_meta(id).map(|m| file::Stat::of_meta(&m, id.0))
}

/// dir が、いまもある (消されていない) ディレクトリか: 読み終えた口の getdents64 (0 を返すだけ。消したディレクトリなら ENOENT を
/// ふつうの道で) に
// [lockless]
pub fn dir_alive(dir: Id) -> bool {
    let e = crate::smp::fs_lock_shared();
    find(&e, dir.0).inode_meta(dir).is_some_and(|m| m.nlink != 0 && m.mode & 0o170000 == 0o040000)
}

/// 大きなロックなしの getdents64 (file::fast_getdents): ディレクトリ dir の、位置 pos から先の項目 (名前は names に続けて。
/// linux_dirent64 で max バイトに入るぶんと、入らなかったはじめの 1 つ) と、終わりの位置。ファイルシステムのロック (いっしょに) と
/// dir のロックの中で (FastFs::fast_readdir)。読めなければ None (ふつうの道へ)
// [lockless]
pub fn readdir(dir: Id, pos: u64, max: usize, names: &mut alloc::vec::Vec<u8>) -> Option<(Entries, u64)> {
    let e = crate::smp::fs_lock_shared();
    let fs = find(&e, dir.0);
    fs.fast_readdir(dir, pos, max, names).map(|l| (l, fs.dir_end()))
}

/// 表にない名前を 1 つ引く (statc::learn_lookup: 親のディレクトリ dir は表で確かめたもの): ext4 のロック (いっしょに) と
/// dir のロックの中で (ExtFs::fast_lookup)、ないなら Some(None)、あれば Some((inode の番号, stat, 読む前に取った inode の
/// 版))。引けなければ None (ふつうの道へ)
// [lockless]
pub fn lookup_name(me: &Proc, dir: Id, name: &str) -> Option<Option<(u64, file::Stat, u64)>> {
    let e = crate::smp::fs_lock_shared();
    find(&e, dir.0).fast_lookup(dir, name, &me.cred).map(|r| r.map(|(ino, m, ver)| (ino, file::Stat::of_meta(&m, dir.0), ver)))
}

/// syscall::fast の unlinkat (flags が 0 のもの)
pub fn fast_unlink(me: &Proc, dirfd: i64, pathp: usize, flags: u64) -> Option<i64> {
    if flags != 0 {
        note(2);
        return None;
    }
    if !usable(me) {
        note(2);
        return None;
    }
    let mut buf = [0u8; 256];
    let mut name_buf = [0u8; 256];
    let Some((dlen, name)) = split(me, pathp, &mut buf).map(|(d, n)| (d, copy_name(n, &mut name_buf))) else {
        note(2);
        return None;
    };
    let mut norm = [0u8; crate::statc::PATH];
    let epoch = crate::statc::epoch();
    let Some((dir, klen, mnt)) = crate::statc::dir_lookup(me, dirfd, &buf[..dlen], &mut norm) else {
        note(3);
        return None;
    };
    if !writable(mnt) {
        note(2);
        return None;
    }
    file::shelf_let_go(me, &norm[..klen], name);
    let unlink = |e: crate::smp::FsGuard| if still(epoch) { find(&e, dir.0).fast_unlink(dir, name, &me.cred) } else { FastUnlink::No };
    let mut done = unlink(crate::smp::fs_lock_shared());
    // リンクがいくつもあるか、大きいもの (extfs の SHARED_FREE): ext4 のロックをひとりで持って
    if done == FastUnlink::Alone {
        done = unlink(crate::smp::fs_lock());
    }
    if done != FastUnlink::Done {
        note(4);
        return None;
    }
    crate::vfs::name_changed(dir, name);
    note(1);
    Some(0)
}
