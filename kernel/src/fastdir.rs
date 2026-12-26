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
// ほかと分けている、ext4 でない、パスが statc の表で引けない (.. のあるもの、/dev や /proc、開いたディレクトリからのもの)、
// 名前がもうある (O_CREAT だけなら開く)、ないものを消す、ディレクトリ、索引 (htree) のあるディレクトリ、いま使われている
// もの (開いている、パスの覚えにある、棚にある)、読むブロックがキャッシュにない、そろそろ書き出すころ
use crate::file::{self, Kind};
use crate::proc::Proc;
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// 数: [0] 作った、[1] 消した、ふつうの道へ: [2] 形 (フラグ、見張り、砂場、マウント、fd の表)、[3] 親が statc の表にない、
/// [4] ext4 が断った (名前がある / ない、すき間、キャッシュにない、使われている、許し ...)。/proc/bkl に出す
pub static FAST_NS: [AtomicU64; 5] = [const { AtomicU64::new(0) }; 5];

fn note(i: usize) {
    FAST_NS[i].fetch_add(1, Relaxed);
}

const O_ACCMODE: u64 = 0o3;
const O_CREAT: u64 = 0o100;
const O_EXCL: u64 = 0o200;
const O_NOCTTY: u64 = 0o400;
const O_TRUNC: u64 = 0o1000;
const O_LARGEFILE: u64 = crate::arch::abi::O_LARGEFILE as u64;
const O_CLOEXEC: u64 = 0o2000000;

/// ロックなしの作る・消す・開く・stat の相手 (ルートの ext4: extfs.rs がルートをマウントしたときに register でつなぐ。
/// Linux の RCU-walk と、そこから呼ぶファイルシステムの i_op にあたる)。ext4 の中は ext4 のロックをいっしょに持って
pub trait FastFs {
    /// vfs の id の 1 つめ (このファイルシステムの番号)
    fn fs_id(&self) -> usize;
    /// dir に name を作る (作ったもの、その stat、inode の版)。できなければ None (ふつうの道へ)
    // [lockless]
    fn fast_create(&self, dir: u32, name: &str, mode: u32, c: &crate::cred::Cred) -> Option<(crate::vfs::InodeRef, file::Stat, u64)>;
    /// dir の name を消す
    // [lockless]
    fn fast_unlink(&self, dir: u32, name: &str, c: &crate::cred::Cred) -> FastUnlink;
    /// 覚えている inode の様子
    fn cached_meta(&self, ino: u32) -> Option<crate::vfs::Meta>;
    /// 開いているもの (なくならない inode) の様子。覚えになければ inode から
    // [lockless]
    fn inode_meta(&self, ino: u32) -> Option<crate::vfs::Meta>;
    /// dir の name が ino をさすことを dir のロックの中で確かめて、その様子
    fn fast_meta(&self, dir: u32, name: &str, ino: u32) -> Option<crate::vfs::Meta>;
    /// dir の name を引く (ないなら Some(None)、あれば Some((inode の番号, 様子, 版)))
    fn fast_lookup(&self, dir: u32, name: &str, c: &crate::cred::Cred) -> Option<Option<(u32, crate::vfs::Meta, u64)>>;
    /// dir の name (ino) を開く (want_dir ならディレクトリを、でなければふつうのファイルを)
    // [lockless]
    fn fast_open(&self, dir: u32, name: &str, ino: u32, perm: u32, want_dir: bool, c: &crate::cred::Cred) -> Option<crate::vfs::InodeRef>;
    /// dir の位置 pos から先の項目 ((位置, inode, mode, 名前の始まり, 名前の長さ)、名前は names に。max バイトに入るぶんと、
    /// 入らなかったはじめの 1 つ)
    // [lockless]
    fn fast_readdir(&self, dir: u32, pos: u64, max: usize, names: &mut alloc::vec::Vec<u8>) -> Option<alloc::vec::Vec<(u64, u32, u32, u32, u8)>>;
}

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

static ROOT: crate::cell::Once<&'static dyn FastFs> = crate::cell::Once::new();

/// ルートの ext4 をつなぐ (extfs.rs: ルートをマウントしたとき)
pub fn register(fs: &'static dyn FastFs) {
    if ROOT.get().is_none() {
        ROOT.set(fs);
    }
}

// [lockless]
fn root_fs() -> Option<&'static dyn FastFs> {
    ROOT.get().copied()
}

/// 作る・消すに要るもの (ロックの外で見られるもの)。だめなら None
// [lockless]
fn usable(me: &Proc) -> Option<&'static dyn FastFs> {
    if !me.files.as_ref()?.private() {
        return None;
    }
    usable_any(me)
}

/// 開くのに要るもの (fd の表はほかのスレッドと分けていてもよい: file::fast_open が門を通って見る)
// [lockless]
fn usable_any(me: &Proc) -> Option<&'static dyn FastFs> {
    if crate::debug::FAIL_ON.load(Relaxed) || me.has_cred_work(crate::proc::CRED_SANDBOX) || !watch_free() {
        return None;
    }
    root_fs()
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
    let Some(fs) = usable(me).filter(|_| file::roomy()) else {
        note(2);
        return None;
    };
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
    let epoch = crate::statc::epoch();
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
    let before = crate::statc::box_ver(crate::statc::name_box((fs.fs_id(), dir), crate::vfs::name_hash(name)));
    let guard = crate::smp::fs_lock_shared();
    let seen = crate::vfs::mounts_ver();
    let made = if !still(epoch) { None } else { fs.fast_create(dir as u32, name, mode, &me.cred) };
    let Some((ino, st, ver)) = made else {
        drop(guard);
        note(4);
        return None;
    };
    // 開いたファイル (ふつうの道の open_found と同じ: パスは先頭 / なしの畳んだもの) を fd に置くのも ext4 のロックの中で:
    // リースを置く人は、このロックをひとりで取って、途中の open が fd を置くのを待つ (locks::Placing)
    let id = ino.id();
    let key = core::str::from_utf8(&norm[..klen]).unwrap_or("");
    let full = if key.is_empty() { alloc::string::String::from(name) } else { alloc::format!("{}/{}", key, name) };
    let f = file::new(Kind::Inode(ino, crate::home::Spot::fast(full, mnt, crate::vfs::mnt_tag(me), seen)), crate::sysfile::file_flags(flags));
    file::fast_install(t, fd, f, flags & O_CLOEXEC != 0);
    drop(guard);
    // 書きかえたあとに (ext4 のロックの外でよい: 版を進めるのは、書きかえたあとならいつでも)
    crate::vfs::name_changed((fs.fs_id(), dir), name);
    // 作ったばかりのファイルの stat も、ロックなしで答えられるように (Linux の d_instantiate)
    crate::statc::learn_new(me, &norm[..klen], name, (fs.fs_id(), dir), before, id, st, ver);
    note(0);
    Some(fd as i64)
}

/// 大きなロックなしの open の、棚にないもの (file::fast_open から): statc の表で、畳んだパス key がいまも ino (ext4 の
/// ふつうのファイル) をさし、リンクをたどらずに着くと確かめたもの。親のディレクトリを表で引き、ext4 のロック (いっしょに)
/// の中で、名前がいまも ino をさして呼んだ人が読めれば (書く口なら書けて、動かしているプログラムでもなければ:
/// ExtFs::fast_open)、ふつうの道の open_found と同じ OpenFile (パスは key。読むだけの口なら、閉じたら棚にしまってよい印
/// つき) を fd に置く。Linux の open が dcache と inode だけで開くのと同じ。だめなら None (ふつうの道へ)。base は開いている
/// ディレクトリから引いたときのそのディレクトリ (statc::parent_dir)、mnt は表の答えのマウントの語、epoch は表を引く前に
/// 読んだ全体の版
#[allow(clippy::too_many_arguments)]
pub fn fast_open(me: &Proc, slot: file::Slot, key: &[u8], ino: u64, flags: u64, base: Option<(usize, u64)>, mnt: u64, epoch: u64) -> Option<i64> {
    let fs = usable_any(me)?;
    let perm = match flags & O_ACCMODE {
        0 => crate::cred::R,
        1 => crate::cred::W,
        _ => crate::cred::R | crate::cred::W,
    };
    let write = perm & crate::cred::W != 0;
    // 読むだけのマウントのものはふつうの道が EROFS を、動かしているかもしれないプログラムは ETXTBSY を。マウントがわからないものも
    // ふつうの道で
    if mnt == 0 || !file::roomy() || write && (!writable(mnt) || crate::proc::maybe_executing((fs.fs_id(), ino))) {
        return None;
    }
    let (parent, name) = match key.iter().rposition(|&b| b == b'/') {
        Some(c) => (&key[..c], &key[c + 1..]),
        None => (&key[..0], key),
    };
    let name = core::str::from_utf8(name).ok().filter(|n| !n.is_empty())?;
    let path = core::str::from_utf8(key).ok()?;
    let dir = crate::statc::parent_dir(me, parent, base)?;
    // 開くのも fd に置くのも ext4 のロックの中で (ふつうの道の unlink は、ひとりで持つそのロックの中で、棚と表のものから
    // 印を落とす: file::shelf_forget)。fd を置くときに通る門は、ext4 のロックより先に (順は proc::Gate)
    let _gate = file::gate_wait(me.files.as_ref()?);
    let _e = crate::smp::fs_lock_shared();
    let ver = crate::vfs::mounts_ver();
    if !still(epoch) {
        return None;
    }
    // O_DIRECTORY (opendir) はディレクトリを (呼ぶ側の file::fast_open が、表でディレクトリと確かめたもの)
    let want_dir = flags & crate::arch::abi::O_DIRECTORY as u64 != 0;
    let ino = fs.fast_open(dir as u32, name, ino as u32, perm, want_dir, &me.cred)?;
    let f = file::new(Kind::Inode(ino, crate::home::Spot::fast(alloc::string::String::from(path), mnt, crate::vfs::mnt_tag(me), ver)), crate::sysfile::file_flags(flags));
    // 閉じたら棚にしまってよいのは、読むだけの口のふつうのファイル (ふつうの道の open_found と同じ)
    if !write && !want_dir {
        file::reuse_on(&f);
    }
    let fd = file::place(slot, f, flags & O_CLOEXEC != 0);
    Some(fd as i64)
}

/// 大きなロックなしの stat で、表の答えの stat が古いもの (inode を書いたあと。名前と inode の番号は正しい): ディレクトリ
/// dir の名前 name がいまも ino をさしていれば、ext4 の inode の覚えからいまの stat (Linux の stat が dentry の先の inode
/// から読むのと同じ)。だめなら None (ふつうの道へ)
// [lockless]
pub fn fresh_stat(dir: u64, name: &str, ino: u64) -> Option<file::Stat> {
    let fs = root_fs()?;
    let _e = crate::smp::fs_lock_shared();
    fs.fast_meta(dir as u32, name, ino as u32).map(|m| file::Stat::of_meta(&m, fs.fs_id()))
}

/// 大きなロックなしの fstat (file::fast_fstat): 開いているファイルの inode id が、ルートの ext4 のものなら、いまの stat
// [lockless]
pub fn open_stat(id: (usize, u64)) -> Option<file::Stat> {
    let fs = root_fs().filter(|fs| fs.fs_id() == id.0)?;
    let _e = crate::smp::fs_lock_shared();
    fs.inode_meta(id.1 as u32).map(|m| file::Stat::of_meta(&m, id.0))
}

/// 表の答えの stat が古いもの (inode を書いたあと) を、ext4 の inode の覚え (metas) から (覚えになければ None)。名前が
/// いまもその inode をさすかは、呼ぶ側が読んだあとで表の版を見なおして確かめる (statc::now_stat)
// [lockless]
pub fn cached_stat(ino: u64) -> Option<file::Stat> {
    let fs = root_fs()?;
    let _e = crate::smp::fs_lock_shared();
    fs.cached_meta(ino as u32).map(|m| file::Stat::of_meta(&m, fs.fs_id()))
}

/// ルートの ext4 の vfs の id の 1 つめ (statc が (ディレクトリ, 名前) の箱を引くため)
// [lockless]
pub fn root_fs_id() -> Option<usize> {
    root_fs().map(|fs| fs.fs_id())
}

/// ルートの ext4 のものの stat か
// [lockless]
pub fn on_root(st: &file::Stat) -> bool {
    root_fs().is_some_and(|fs| crate::vfs::st_dev(fs.fs_id()) == st.dev)
}

/// ルートの ext4 (fs がその番号) の dir が、いまもある (消されていない) ディレクトリか: 読み終えた口の getdents64 (0 を返すだけ。
/// 消したディレクトリなら ENOENT をふつうの道で) に
// [lockless]
pub fn dir_alive(fs: usize, dir: u64) -> bool {
    open_stat((fs, dir)).is_some_and(|s| s.nlink != 0 && s.mode & 0o170000 == 0o040000)
}

/// 大きなロックなしの getdents64 (file::fast_getdents): ルートの ext4 (fs がその番号) のディレクトリ dir の、位置 pos
/// から先の項目 ((位置, inode, mode, 名前の始まり, 名前の長さ)。名前は names に続けて。linux_dirent64 で max バイトに
/// 入るぶんと、入らなかったはじめの 1 つ)。ext4 のロック (いっしょに) と dir のロックの中で (ExtFs::fast_readdir)。
/// 読めなければ None (ふつうの道へ)
// [lockless]
pub fn readdir(fs: usize, dir: u64, pos: u64, max: usize, names: &mut alloc::vec::Vec<u8>) -> Option<alloc::vec::Vec<(u64, u32, u32, u32, u8)>> {
    let root = root_fs().filter(|r| r.fs_id() == fs)?;
    let _e = crate::smp::fs_lock_shared();
    root.fast_readdir(u32::try_from(dir).ok()?, pos, max, names)
}

/// 表にない名前を 1 つ引く (statc::learn_lookup: 親のディレクトリ dir は表で確かめたもの): ext4 のロック (いっしょに) と
/// dir のロックの中で (ExtFs::fast_lookup)、ないなら Some(None)、あれば Some((inode の番号, stat, 読む前に取った inode の
/// 版))。引けなければ None (ふつうの道へ)
// [lockless]
pub fn lookup_name(me: &Proc, dir: u64, name: &str) -> Option<Option<(u64, file::Stat, u64)>> {
    let fs = root_fs()?;
    let _e = crate::smp::fs_lock_shared();
    fs.fast_lookup(dir as u32, name, &me.cred).map(|r| r.map(|(ino, m, ver)| (ino as u64, file::Stat::of_meta(&m, fs.fs_id()), ver)))
}

/// syscall::fast の unlinkat (flags が 0 のもの)
pub fn fast_unlink(me: &Proc, dirfd: i64, pathp: usize, flags: u64) -> Option<i64> {
    if flags != 0 {
        note(2);
        return None;
    }
    let Some(fs) = usable(me) else {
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
    let epoch = crate::statc::epoch();
    let Some((dir, _, mnt)) = crate::statc::dir_lookup(me, dirfd, &buf[..dlen], &mut norm) else {
        note(3);
        return None;
    };
    if !writable(mnt) {
        note(2);
        return None;
    }
    let mut done = {
        let _e = crate::smp::fs_lock_shared();
        if still(epoch) { fs.fast_unlink(dir as u32, name, &me.cred) } else { FastUnlink::No }
    };
    // リンクがいくつもあるか、中身のブロックがあるもの: ext4 のロックをひとりで持って
    if done == FastUnlink::Alone {
        let _e = crate::smp::fs_lock();
        done = if still(epoch) { fs.fast_unlink(dir as u32, name, &me.cred) } else { FastUnlink::No };
    }
    if done != FastUnlink::Done {
        note(4);
        return None;
    }
    crate::vfs::name_changed((fs.fs_id(), dir), name);
    note(1);
    Some(0)
}
