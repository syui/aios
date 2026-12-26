// 大きなロックなしの stat と statx (Linux の RCU-walk と seqcount の考え)。ふつうの道の newfstatat は大きなロック (smp.rs) の中で
// パスをたどるので、いくつもの CPU で stat を呼ぶと 1 つずつしか動かない (doc/bench/smp.md: 4 つで 1 つのときの 0.81 倍、
// Linux は 2.11 倍)。Linux は RCU-walk で、ロックを取らずにパスをたどり、とちゅうで変わっていれば (d_seq) ロックを取って
// たどりなおす。ここも同じ考えで、答えを覚えておく:
//   ふつうの道 (大きなロックの中) の newfstatat か statx が答えたら learn が、その答え (file::Stat) と、それが正しいあいだの印
//   (通ったところ (ディレクトリと、そこで引いた名前) の版、inode の中身の版、だれでもは通れないディレクトリの許し (gates)、
//   全体の版) を、ロックの外から
//   読める表 (TABLE) に書く。syscall::fast の newfstatat と statx は lookup で、表にあって印がみないまと同じで、呼んだ人が
//   gates を通れれば、ロックを取らずにそれを struct stat か struct statx にして返す (C の stat は newfstatat、Rust の
//   std::fs::metadata は statx)。ちがえば (と、表にないもの、書いている途中のもの) ふつうの道へ。
//   「ない」(ENOENT) も覚える (シェルの PATH さがし、ライブラリや locale のファイルさがし: いちばん多い stat)。答えるときは
//   ふつうの道と同じわけ (missing_cached) を /proc/ai/why に残す (why::fast_missing から whylog へ。取るのは輪のロックだけ)。
//   大きなロックなしの O_CREAT (fastdir.rs) が作ったファイルは learn_new が、親の答えに 1 つ足して書く。
//   答えの stat が古い (inode を書いて版が進んだ) だけなら、名前と inode の番号は正しいので、ext4 が親のディレクトリの
//   ロックの中で名前を確かめて、inode の覚えからいまの stat を読む (now_stat。Linux の stat も、dentry の先の inode から
//   読む)。開いているディレクトリ (dirfd) からのものは、そのディレクトリのパスがいまもその inode をさすときだけ、パスを
//   つないで引く (dir_base)。
// 版の箱 (NAMES、INOS) はハッシュで分けた AtomicU64: vfs が (ディレクトリ, 名前) を変える (作る・消す・名前を変える) たびに
// その NAMES を、ext4 が inode を書くたびに INOS を増やす (箱が同じほかのものが変わっても、古いとみなすだけで、まちがった
// 答えは出さない)。通ったところは名前ごと (Linux の dentry ごとの d_seq): ディレクトリに名前を足しても、ほかの名前の答えは
// 古くならない。マウントやルート、vfs の版の表を空にしたとき、ディレクトリの属性 (chmod、chown) を変えたときは EPOCH (みな古い)。
// 表の 1 つは AtomicU64 の並び (seqlock: 書く側は seq を CAS で奇数にしてから書いて偶数に (取れなければ、ほかの人が書いている
// ので書かない: 覚えなので、なくてもよい)。読む側は前後で
// seq を見て、ちがえばふつうの道へ)。Rc にも RefCell にもヒープにもさわらない。
// パスの答えはマウントの namespace ごと (鍵に vfs::mnt_tag: 部屋 (aibox) の中の /etc と外の /etc はべつのもの)。
// chroot しているものは使わない (fd の表 (cwd もそこ) をほかのスレッドと分けていれば、門を通って読む: ほかのスレッドの
// chdir は、読み終わるのを待つ)。ある答えは ext4 のファイルだけ (tmpfs や /proc
// は、中身が変わっても印が変わらない)。「ない」はパスの覚えにあるもの (名前が変われば、どのファイルシステムでも vfs が
// その名前の版を進める)。パスは 192 バイトまで、.. のあるものはふつうの道へ。/ で終わるもの (name/) と . で終わるもの
// (. や name/.) は、最後の名前をたどったディレクトリの答えだけ (Tail)
use crate::file::Stat;
use crate::proc::Proc;
use core::sync::atomic::{AtomicPtr, AtomicU64, AtomicUsize, Ordering::{Acquire, Relaxed, Release}};

/// 表の数 (1 つ 512 バイト: 4 MiB。64 語をみな使う)。WAYS こずつの組に分け、パスのハッシュで組を選び、組の中の
/// どれにでも入れる (前は 1024 で、1 つの場所に 1 つだけ: 1000 のファイルを順に stat すると、同じ場所になったものが
/// 追い出しあって、2 回目も 4 割しか当たらなかった。Linux の dcache は、ぶつかっても追い出さない)。4096 のときは、
/// 1000 のファイルとないもの 1000 (fsbench) で 3000 ほどになると、組の 4 つからあふれたものが 16% ほど追い出され、
/// それを開くとふつうの道 (50 us) へ行っていた。RAM の多い機械では、起動のときに大きな表に取りかえる (init)
const N: usize = 8192;
const WAYS: usize = 4;
const SETS: usize = N / WAYS;
/// init が取る表の上限 (256 MiB: RAM が 32 GiB から)。前は 65536 で、UE の木 (25 万のファイルと 3 万 7 千のディレクトリ) が
/// 入りきらず、2 回目の stat も名前を ext4 で引きなおしていた。Linux の dentry と inode は、使った数だけ増える (25 万で 300 MiB ほど)
const MAX_N: usize = 524288;
/// inode の版の箱の数
const BOXES: usize = 4096;
/// (ディレクトリ, 名前) の版の箱の数 (番号は 16 ビット: DIR0 の語の上。512 KiB)
const NAME_BOXES: usize = 65536;
/// パスの長さの上限 (先頭の / なし、cwd をつけたあと)
pub const PATH: usize = 192;
/// 覚える、通ったディレクトリと gates の数の上限。ディレクトリは 1 つの 64 語に入るだけ (12 のときは、/home/USER の下の
/// 10 段のパス (fsbench の deep-stat) がいつも入らず、そのたびに表を引いて外れ、ふつうの道で覚えようとして断っていた)。
/// 22 から 21 に: マウントの語 (MNT_W) のため。21 から 20 に: atime の語のため。20 から 19 に: btime の語のため
const DIRS_MAX: usize = 19;
const GATES_MAX: usize = 4;

// 1 つの並び (AtomicU64 の番号)
const SEQ: usize = 0;
/// パスの長さ | follow << 16 | ディレクトリの数 << 24 | gates の数 << 32 | mg << 40 (statx の時刻の出しかた。sysfile の mgtime)
/// | missing << 41 (答えは ENOENT。inode の版と STAT は見ない) | plain << 42 (リンクをたどらずに着いた: たどったパスが
/// パスそのもの。大きなロックなしの open が新しく開くときの、ファイルのパスにできる)
const SHAPE: usize = 1;
const EPOCH_W: usize = 2;
/// inode の箱の番号 | マウントの namespace の番号 (vfs::mnt_tag) << 16 (「ない」にも) と、その版
const INO_BOX: usize = 3;
const INO_GEN: usize = 4;
/// 通ったところ ((ディレクトリ, 名前) ごと): 箱の番号 (name_box) << 48 | 版 (48 ビット)
const DIR0: usize = 5;
/// gates: uid << 32 | gid と、mode を 4 つ (16 ビットずつ)
const GATE0: usize = DIR0 + DIRS_MAX;
const GATE_MODES: usize = GATE0 + GATES_MAX;
const PATH0: usize = GATE_MODES + 1;
/// file::Stat: ino、mode | nlink << 32、uid | gid << 32、rdev << 32 | dev (どちらもカーネルの形の 32 ビット: major << 20 |
/// minor)、size、blocks、mtime、ctime、atime、btime (ns + 1。0 はなし)
const STAT0: usize = PATH0 + PATH / 8;
/// stat の 10 のあとに、着いたところのマウント (vfs::mount_word: 番号、読むだけか、その根か。0 はわからない: statx と、
/// 書く open、作る、消すはふつうの道へ)
const MNT_W: usize = STAT0 + 10;
const WORDS: usize = STAT0 + 11;

/// st_dev の形 (encode_dev) とカーネルの形 (major << 20 | minor) を行き来する
// [lockless]
fn kdev(d: u64) -> u64 {
    let (ma, mi) = crate::vfs::decode_dev(d);
    ((ma as u64) << 20 | mi as u64) & 0xffff_ffff
}

// [lockless]
fn udev(k: u64) -> u64 {
    crate::vfs::encode_dev(((k >> 20) as u32, (k & 0xfffff) as u32))
}

/// Stat を表の 10 語に
// [lockless]
fn stat_words(st: &Stat) -> [u64; 10] {
    [st.ino, st.mode as u64 | (st.nlink as u64) << 32, st.uid as u64 | (st.gid as u64) << 32, kdev(st.rdev) << 32 | kdev(st.dev), st.size, st.blocks, st.mtime, st.ctime, st.atime, st.btime.map_or(0, |t| t + 1)]
}

// [lockless]
fn words_stat(w: &[u64]) -> Stat {
    Stat { dev: udev(w[3] & 0xffff_ffff), ino: w[0], mode: w[1] as u32, nlink: (w[1] >> 32) as u32, uid: w[2] as u32, gid: (w[2] >> 32) as u32, rdev: udev(w[3] >> 32), size: w[4], blocks: w[5], mtime: w[6], ctime: w[7], atime: w[8], btime: w[9].checked_sub(1), blksize: 4096 }
}

#[repr(align(64))]
struct Slot([AtomicU64; 64]);

const Z: AtomicU64 = AtomicU64::new(0);
static TABLE: [Slot; N] = [const { Slot([Z; 64]) }; N];
/// init が取った大きな表 (null なら TABLE) と、その組の数 (TAB より先に書く)
static TAB: AtomicPtr<Slot> = AtomicPtr::new(core::ptr::null_mut());
static TAB_SETS: AtomicUsize = AtomicUsize::new(SETS);
/// 組ごとの、次に追い出す番 (書く人 (大きなロックの中の learn と、ロックなしで作ったファイルの learn_new) がいっしょに
/// 進めても、追い出すものが同じになるだけ)
static NEXT: [core::sync::atomic::AtomicU8; MAX_N / WAYS] = [const { core::sync::atomic::AtomicU8::new(0) }; MAX_N / WAYS];
static NAMES: [AtomicU64; NAME_BOXES] = [Z; NAME_BOXES];
static INOS: [AtomicU64; BOXES] = [Z; BOXES];
static EPOCH: AtomicU64 = AtomicU64::new(1);

/// 起動のとき (kalloc のあと、ほかの CPU とユーザーのプログラムの前): 表の大きさを RAM から決める (Linux の dcache の
/// ハッシュ表も alloc_large_system_hash で RAM から)。RAM 64 KiB に 1 つ (2 の累乗に切り下げ。2 GiB で 32768: 16 MiB)、
/// MAX_N まで。N より大きくならなければ、取れなければ、TABLE のまま。zig の木 (2 万のファイル) の du は、8192 では
/// 3 割がふつうの道へ行っていた。起動の引数 dhash_entries=数 で決められる (Linux の dcache のハッシュ表の数と同じ名前)
pub fn init() {
    let asked = crate::dtb::arg("dhash_entries").and_then(|a| a.parse::<usize>().ok());
    let want = asked.unwrap_or(crate::memlayout::ram_size() / (64 * 1024)).clamp(1, MAX_N);
    let n = 1usize << want.ilog2();
    if n <= N {
        return;
    }
    let bytes = n * core::mem::size_of::<Slot>();
    let Some(p) = crate::kalloc::take_contiguous(bytes) else { return };
    // 0 にするのは seq だけ (0 は空き。空きのほかの語はだれも読まない): 256 MiB をみな書くと、起動が目に見えて遅くなる
    for i in 0..n {
        // SAFETY: take_contiguous の続いた bytes (だれも使っていない) の中
        unsafe { (*(p as *mut Slot).add(i)).0[SEQ] = AtomicU64::new(0) };
    }
    TAB_SETS.store(n / WAYS, Relaxed);
    TAB.store(p as *mut Slot, Release);
    crate::println!("statc: {} paths ({} MiB)", n, bytes >> 20);
}

/// いまの表 (TABLE か、init が取ったもの)
// [lockless]
fn table() -> &'static [Slot] {
    let p = TAB.load(Acquire);
    if p.is_null() {
        &TABLE
    } else {
        // SAFETY: init が 0 にしてから置いたもので、返さない
        unsafe { core::slice::from_raw_parts(p, TAB_SETS.load(Relaxed) * WAYS) }
    }
}

/// 表の数 (/proc/bkl に)
pub fn slots() -> usize {
    table().len()
}

/// 答えた数と、ふつうの道へ行った数 (/proc/bkl)
pub static HITS: AtomicU64 = AtomicU64::new(0);
pub static MISSES: AtomicU64 = AtomicU64::new(0);

const _: () = assert!(WORDS == 64);

// [lockless]
fn box_of(id: (usize, u64)) -> usize {
    ((id.1 ^ (id.0 as u64).rotate_left(40)).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 52) as usize % BOXES
}

/// (dir, name) の箱 (name は vfs::name_hash)
// [lockless]
pub fn name_box(dir: (usize, u64), name: u64) -> usize {
    ((dir.1 ^ (dir.0 as u64).rotate_left(40) ^ name.rotate_left(21)).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 48) as usize % NAME_BOXES
}

/// ディレクトリ dir の中の名前 name (vfs::name_hash) が変わった (vfs::name_changed)
// [lockless]
pub fn name_bump(dir: (usize, u64), name: u64) {
    NAMES[name_box(dir, name)].fetch_add(1, Release);
}

/// inode id の中身 (大きさ、時刻、許可、リンクの数 ...) が変わった (extfs の write_inode)
// [lockless]
pub fn ino_bump(id: (usize, u64)) {
    INOS[box_of(id)].fetch_add(1, Release);
}

/// id の inode の箱の版 (inode を書くたびに増える: ino_bump)。vm::write_fast の許しがまだ新しいか
// [lockless]
pub fn ino_ver(id: (usize, u64)) -> u64 {
    INOS[box_of(id)].load(Acquire)
}

/// atime を変えなくてよいとわかっている ext4 の inode (vfs::file_accessed が書き、大きなロックなしの read と getdents が
/// atime_fresh で見る)。1 つは seq (書いているあいだ奇数)、inode (fs << 40 ^ ino | 1 << 63)、そのときの inode の箱の版
/// (ino_ver)、その秒まで (relatime なら atime から 1 日)。inode を書けば (時刻が変われば) 版が進むので古くなる
#[repr(align(32))]
struct AtSlot([AtomicU64; 4]);

const AT_SLOTS: usize = 1024;
static ATIMES: [AtSlot; AT_SLOTS] = [const { AtSlot([Z; 4]) }; AT_SLOTS];

// [lockless]
fn at_key(id: (usize, u64)) -> u64 {
    ((id.0 as u64) << 40 ^ id.1) | 1 << 63
}

/// id の atime は、いま (now_s 秒) 変えなくてよいか
// [lockless]
pub fn atime_fresh(id: (usize, u64), now_s: u64) -> bool {
    let s = &ATIMES[box_of(id) % AT_SLOTS].0;
    let seq = s[0].load(Acquire);
    if seq & 1 != 0 {
        return false;
    }
    let (key, ver, until) = (s[1].load(Relaxed), s[2].load(Relaxed), s[3].load(Relaxed));
    core::sync::atomic::fence(Acquire);
    s[0].load(Relaxed) == seq && key == at_key(id) && ver == ino_ver(id) && now_s < until
}

/// id の atime は、版が ver のあいだ、until 秒まで変えなくてよい (ほかの人が書いている途中なら覚えない)
// [lockless]
pub fn atime_learn(id: (usize, u64), ver: u64, until: u64) {
    let s = &ATIMES[box_of(id) % AT_SLOTS].0;
    let seq = s[0].load(Relaxed);
    if seq & 1 != 0 || s[0].compare_exchange(seq, seq + 1, Acquire, Relaxed).is_err() {
        return;
    }
    s[1].store(at_key(id), Relaxed);
    s[2].store(ver, Relaxed);
    s[3].store(until, Relaxed);
    s[0].store(seq + 2, Release);
}

/// 箱 b (name_box) の版 (vfs::fast_stat_trail が、パスの覚えがいまも正しいかを確かめる前に読む)
pub fn box_ver(b: usize) -> u64 {
    NAMES[b % NAME_BOXES].load(Acquire)
}

/// 覚えをみな古くする (マウント、ルート、vfs の版の表を空にしたとき)
pub fn epoch_bump() {
    EPOCH.fetch_add(1, Release);
}

/// パスの終わり。name/ と . (. か name/.) は、最後の名前がディレクトリでなければならず (でなければ ENOTDIR)、リンクなら
/// たどる (Linux の LOOKUP_DIRECTORY | LOOKUP_FOLLOW)。. はそのディレクトリを通る (Linux の link_path_walk は、最後の名前を
/// 引く前にもいまのディレクトリで may_lookup): 呼んだ人がそこを通れなければ EACCES。git は opendir を name/ で、
/// いちばん上を . で呼ぶ (ディレクトリの数だけ)
#[derive(Clone, Copy, PartialEq)]
enum Tail {
    Name,
    Slash,
    Dot,
}

/// cwd と path をつないで畳む (先頭の / なし、vfs の normal_into と同じ形) と、パスの終わり。.. のあるもの、長すぎるものは
/// None (ふつうの道へ)
// [lockless]
fn normalize(cwd: &[u8], path: &[u8], out: &mut [u8; PATH]) -> Option<(usize, Tail)> {
    let mut end = path.len();
    while end > 1 && path[end - 1] == b'/' {
        end -= 1;
    }
    let tail = match path[..end].rsplit(|&b| b == b'/').next() {
        Some(b".") => Tail::Dot,
        _ if end < path.len() => Tail::Slash,
        _ => Tail::Name,
    };
    let base: &[u8] = if path.first() == Some(&b'/') { b"" } else { cwd };
    let mut n = 0;
    for part in [base, path] {
        for c in part.split(|&b| b == b'/') {
            match c {
                b"" | b"." => {}
                b".." => return None,
                c => {
                    let need = c.len() + (n != 0) as usize;
                    if n + need > PATH {
                        return None;
                    }
                    if n != 0 {
                        out[n] = b'/';
                        n += 1;
                    }
                    out[n..n + c.len()].copy_from_slice(c);
                    n += c.len();
                }
            }
        }
    }
    Some((n, tail))
}

// [lockless]
fn hash(tag: u64, p: &[u8], follow: bool) -> usize {
    let h = p.iter().fold(0xcbf2_9ce4_8422_2325u64 ^ follow as u64 ^ tag << 1, |h, &b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3));
    // 終わりでよく混ぜる (FNV-1a のままビットを取ると、最後の 1 文字だけちがうパス: w0 w1 w2、file1 file2 ... がみな同じ
    // 場所になり、たがいに追い出しあっていた)
    let h = (h ^ (h >> 31)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    (h ^ (h >> 29)) as usize % (table().len() / WAYS)
}

/// 場所 s に入っているのが、namespace tag の key (と follow) のものか (seq のあいだに読むこと。でなければ見るだけ)
// [lockless]
fn holds(s: &[AtomicU64; 64], tag: u64, key: &[u8], follow: bool) -> bool {
    let shape = s[SHAPE].load(Relaxed);
    s[INO_BOX].load(Relaxed) >> 16 == tag && (shape & 0xffff) as usize == key.len() && (shape >> 16 & 1 != 0) == follow && words(key).enumerate().all(|(i, w)| s[PATH0 + i].load(Relaxed) == w)
}

/// namespace tag の key (と follow) のものが入っている場所 (seq で守らずに見るだけ: 使う前に holds で確かめなおす)
// [lockless]
fn slot_of(tag: u64, key: &[u8], follow: bool) -> Option<&'static [AtomicU64; 64]> {
    let (t, set) = (table(), hash(tag, key, follow));
    (0..WAYS).map(|w| &t[set * WAYS + w].0).find(|s| s[SEQ].load(Relaxed) != 0 && holds(s, tag, key, follow))
}

/// 書く場所: 同じ key のものがあればそこ、なければ空きか古い (全体の版がちがう) もの、なければ組の中で順に追い出す。
/// ディレクトリの答えは、組がみなディレクトリのときだけ追い出す (Linux の dcache も、子のある dentry は捨てない): 親が
/// 残っていれば、あふれたファイルも名前を 1 つ引くだけで答えられる (learn_lookup)
fn slot_for(tag: u64, key: &[u8], follow: bool) -> &'static [AtomicU64; 64] {
    if let Some(s) = slot_of(tag, key, follow) {
        return s;
    }
    let epoch = EPOCH.load(Relaxed);
    let (t, set) = (table(), hash(tag, key, follow));
    if let Some(s) = (0..WAYS).map(|w| &t[set * WAYS + w].0).find(|s| s[SEQ].load(Relaxed) == 0 || s[EPOCH_W].load(Relaxed) != epoch) {
        return s;
    }
    let first = NEXT[set].load(Relaxed) as usize % WAYS;
    let is_dir = |s: &[AtomicU64; 64]| s[SHAPE].load(Relaxed) >> 41 & 1 == 0 && s[STAT0 + 1].load(Relaxed) & 0o170000 == 0o040000;
    let w = (0..WAYS).map(|i| (first + i) % WAYS).find(|&w| !is_dir(&t[set * WAYS + w].0)).unwrap_or(first);
    NEXT[set].store(((w + 1) % WAYS) as u8, Relaxed);
    &t[set * WAYS + w].0
}

// [lockless]
fn words(p: &[u8]) -> impl Iterator<Item = u64> + '_ {
    p.chunks(8).map(|c| {
        let mut w = [0u8; 8];
        w[..c.len()].copy_from_slice(c);
        u64::from_le_bytes(w)
    })
}

/// このプロセスで使えるか (chroot なし)。cwd を返す。fd の表 (cwd もそこにある) をほかの
/// スレッドと分けていれば、門を通って (Cwd を落とすまで、ほかのスレッドは chdir や close で表を変えられない:
/// proc::Files::set_cwd)
// [lockless]
fn usable(p: &Proc) -> Option<Cwd<'_>> {
    let files = p.files.as_ref()?;
    let f = files.get();
    let gate = if files.private() { None } else { Some(f.gate.read()?) };
    if !f.at_root() {
        return None;
    }
    Some(Cwd { cwd: f.cwd_spot(), tag: crate::vfs::mnt_tag(p), ver: crate::vfs::mounts_ver(), _gate: gate })
}

/// いまのディレクトリと、それを読んでいるあいだの門 (usable)
struct Cwd<'a> {
    cwd: &'a crate::home::Spot,
    tag: u64,
    ver: u64,
    _gate: Option<crate::proc::GateRead<'a>>,
}

impl Cwd<'_> {
    /// path をつなぐ元。消したディレクトリや、名前で見えないディレクトリ (ほかの namespace、はなれたマウント、かくれたもの:
    /// home.rs) からの相対は、その inode からたどる: ふつうの道で (None)
    // [lockless]
    fn base(&self, path: &[u8]) -> Option<&[u8]> {
        if path.first() == Some(&b'/') {
            return Some(b"");
        }
        let cwd = self.cwd.text();
        (self.cwd.clear(self.tag, self.ver) && !cwd.ends_with(crate::vfs::DELETED)).then_some(cwd.as_bytes())
    }
}

/// ふつうの道の newfstatat か statx が答えた (大きなロックの中): 表に書く。mg は sysfile の mgtime
pub fn learn(path: &str, follow: bool, ino: &crate::vfs::InodeRef, mg: bool) {
    if ino.fast_stat() {
        write(path, follow, Some((ino, mg)));
        learn_root(mg);
    }
}

/// / の答えが表になければ書く: ほかのディレクトリは、ここから 1 段ずつ引ける (learn_dirs)。だれも / を stat しなければ、
/// 先祖が 1 つもなかった
fn learn_root(mg: bool) {
    if dir_of(crate::proc::current(), b"").is_none()
        && let Ok(root) = crate::vfs::resolve("", "/", true)
        && root.fast_stat()
    {
        write("/", true, Some((&root, mg)));
    }
}

/// O_CREAT の openat と unlinkat のふつうの道 (大きなロックの中): 親のディレクトリ (dir、パス path) を覚える。次からは
/// 大きなロックなしの作る・消す (fastdir.rs) がこれで親を引く。statx もこの答えを使うので、mg は statx が覚えさせるときと同じ
pub fn learn_dir(path: &str, dir: &crate::vfs::InodeRef, mg: bool) {
    learn(path, true, dir, mg);
}

/// ふつうの道の newfstatat か statx が ENOENT と答えた (大きなロックの中)
pub fn learn_missing(path: &str, follow: bool) {
    write(path, follow, None);
}

fn write(path: &str, follow: bool, found: Option<(&crate::vfs::InodeRef, bool)>) {
    let p = crate::proc::current();
    let Some(cwd) = usable(p) else { return };
    let mut norm = [0u8; PATH];
    let Some((len, tail)) = cwd.base(path.as_bytes()).and_then(|b| normalize(b, path.as_bytes(), &mut norm)) else { return };
    let key = &norm[..len];
    // name/ と . の答えは、たどったディレクトリ (ふつうの道はほかを ENOTDIR に)
    let follow = follow || tail != Tail::Name;
    if tail != Tail::Name && found.is_some_and(|(ino, _)| Stat::of_inode(ino).mode & 0o170000 != 0o040000) {
        return;
    }
    // 通ったディレクトリは名前の数より少なくならない (/ も入る)。入りきらないものは、パスの覚えを引く前にやめる
    if key.iter().filter(|&&b| b == b'/').count() + 1 > DIRS_MAX {
        return;
    }
    // 通ったところと gates は、パスの覚え (vfs の PATHS) から。いま正しくて、同じ答え (同じ inode か、ない) のものだけ
    // 全体の版は先に (あとでマウントの表が変われば、これは古い)
    let epoch = EPOCH.load(Acquire);
    let Some((dirs, gates, plain, mnt)) = crate::vfs::fast_stat_trail(core::str::from_utf8(key).ok().unwrap_or(""), follow, found.map(|f| f.0)) else { return };
    if dirs.len() > DIRS_MAX || gates.len() > GATES_MAX {
        return;
    }
    let mg = found.is_some_and(|f| f.1);
    // inode の版を読んでから中身を (大きなロックなしの作る・消すが、そのあいだに inode を書けば、版が古いので答えない)
    let ino_ver = found.map(|(ino, _)| {
        let ib = box_of(ino.id());
        (ib, INOS[ib].load(Acquire), Stat::of_inode(ino), mnt)
    });
    // ディレクトリの版は、パスの覚えを確かめる前に読んだもの (vfs::fast_stat_trail)
    let mut dw = [0u64; DIRS_MAX];
    for (i, (b, sv)) in dirs.iter().enumerate() {
        dw[i] = (*b as u64) << 48 | (sv & 0xffff_ffff_ffff);
    }
    let mut gw = [0u64; GATES_MAX];
    let mut modes = 0u64;
    for (i, (mode, uid, gid)) in gates.iter().enumerate() {
        gw[i] = (*uid as u64) << 32 | *gid as u64;
        modes |= ((*mode & 0xffff) as u64) << (16 * i);
    }
    put(crate::vfs::mnt_tag(p), key, follow, &dw[..dirs.len()], &gw[..gates.len()], modes, epoch, mg, plain, ino_ver.as_ref());
}

/// 表に書く: dirs は (箱 << 48 | 版)、gates は (uid << 32 | gid) で、その mode は modes に 16 ビットずつ。
/// tag は vfs::mnt_tag、found は (inode の箱, その版, 答え, マウントの語 (vfs::mount_word))。None なら「ない」。plain はリンクをたどらずに着いたもの (SHAPE)
#[allow(clippy::too_many_arguments)]
fn put(tag: u64, key: &[u8], follow: bool, dirs: &[u64], gates: &[u64], modes: u64, epoch: u64, mg: bool, plain: bool, found: Option<&(usize, u64, Stat, u64)>) {
    let s = slot_for(tag, key, follow);
    // 書く人は 1 人ずつ (ほかの人が書いていれば書かない)
    let seq = s[SEQ].load(Relaxed);
    if seq & 1 != 0 || s[SEQ].compare_exchange(seq, seq | 1, Acquire, Relaxed).is_err() {
        return;
    }
    core::sync::atomic::fence(Release);
    s[SHAPE].store(key.len() as u64 | (follow as u64) << 16 | (dirs.len() as u64) << 24 | (gates.len() as u64) << 32 | (mg as u64) << 40 | (found.is_none() as u64) << 41 | (plain as u64) << 42, Relaxed);
    s[EPOCH_W].store(epoch, Relaxed);
    s[INO_BOX].store(found.map_or(0, |f| f.0 as u64) | tag << 16, Relaxed);
    s[INO_GEN].store(found.map_or(0, |f| f.1), Relaxed);
    for (i, w) in dirs.iter().enumerate() {
        s[DIR0 + i].store(*w, Relaxed);
    }
    for (i, w) in gates.iter().enumerate() {
        s[GATE0 + i].store(*w, Relaxed);
    }
    s[GATE_MODES].store(modes, Relaxed);
    for (i, w) in words(key).enumerate() {
        s[PATH0 + i].store(w, Relaxed);
    }
    if let Some((_, _, st, mnt)) = found {
        for (i, w) in stat_words(st).iter().enumerate() {
            s[STAT0 + i].store(*w, Relaxed);
        }
        s[MNT_W].store(*mnt, Relaxed);
    }
    s[SEQ].store((seq | 1) + 1, Release);
}

/// 大きなロックなしの O_CREAT (fastdir.rs) が、表にある親のディレクトリ parent (畳んだパス) に作ったファイル name (ino) を
/// 書く: 親の答えの印に、親で name を引いたこと ((dir, name) の箱と、作ったあとの版) を足したもの (Linux の d_instantiate:
/// 作ったばかりのファイルの stat も、たどらずに答える。前はふつうの道で作ったものだけがパスの覚えに入り、ロックなしで
/// 作ったものは、はじめの stat がふつうの道でたどりなおしていた)。before は作る前の (dir, name) の箱の版 (box_ver): いま
/// ちょうど 1 つ進んでいれば (進めたのが自分の name_changed だけなら) 書く。ほかの人が同じ箱を進めていれば (そのファイルを
/// 消したかもしれない) 書かない。id、st、ver は作ったファイルの inode と、その stat と inode の版 (ExtFs::fast_create が、
/// まだだれも引けないあいだに取ったもの)
#[allow(clippy::too_many_arguments)]
pub fn learn_new(p: &Proc, parent: &[u8], name: &str, dir: (usize, u64), before: u64, id: (usize, u64), st: Stat, ver: u64) {
    learn_under(crate::vfs::mnt_tag(p), parent, name, true, dir, before.wrapping_add(1), EPOCH.load(Acquire), Some((id, st, ver)));
}

/// 表にある親のディレクトリ parent (畳んだパス) の中の name の答えを書く: 親の答えの印に、親で name を引いたこと
/// ((dir, name) の箱と、その版 want) を足したもの。箱がいまも want で、全体の版がいまも epoch (引く前に読んだもの) の
/// ときだけ。found は (inode, stat, inode の版)、None なら「ない」。name はマウント先でないもの (親と同じマウントの、根で
/// ないもの)。親の答えがいまも正しければ、親がリンクをたどらずに着いたものかと、name のマウントの語 (書けなくても)。
/// でなければ None
// [lockless]
#[allow(clippy::too_many_arguments)]
fn learn_under(tag: u64, parent: &[u8], name: &str, follow: bool, dir: (usize, u64), want: u64, epoch: u64, found: Option<((usize, u64), Stat, u64)>) -> Option<(bool, u64)> {
    let len = parent.len() + (!parent.is_empty()) as usize + name.len();
    if len > PATH {
        return None;
    }
    let mut buf = [0u8; PATH];
    let mut n = 0;
    for part in [parent, if parent.is_empty() { b"" } else { b"/" }, name.as_bytes()] {
        buf[n..n + part.len()].copy_from_slice(part);
        n += part.len();
    }
    let key = &buf[..len];
    let dbox = name_box(dir, crate::vfs::name_hash(name));
    // 親の答え (check と同じに、seq のあいだに読む)。いまも正しいディレクトリのものだけ
    let s = slot_of(tag, parent, true)?;
    let seq = s[SEQ].load(Acquire);
    let shape = s[SHAPE].load(Relaxed);
    let (ndirs, ngates) = ((shape >> 24 & 0xff) as usize, (shape >> 32 & 0xff) as usize);
    if seq & 1 != 0 || shape >> 41 & 1 != 0 || ndirs + 1 > DIRS_MAX || ngates > GATES_MAX || s[EPOCH_W].load(Relaxed) != epoch || !holds(s, tag, parent, true) {
        return None;
    }
    let mut dw = [0u64; DIRS_MAX];
    for (i, w) in dw.iter_mut().enumerate().take(ndirs) {
        *w = s[DIR0 + i].load(Relaxed);
        if *w & 0xffff_ffff_ffff != NAMES[(*w >> 48) as usize].load(Acquire) & 0xffff_ffff_ffff {
            return None;
        }
    }
    let mut gw = [0u64; GATES_MAX];
    for (i, w) in gw.iter_mut().enumerate().take(ngates) {
        *w = s[GATE0 + i].load(Relaxed);
    }
    let mut modes = s[GATE_MODES].load(Relaxed);
    let (pmode, owner) = (s[STAT0 + 1].load(Relaxed) as u32, s[STAT0 + 2].load(Relaxed));
    let mnt = s[MNT_W].load(Relaxed) & !crate::vfs::WORD_ROOT;
    core::sync::atomic::fence(Acquire);
    if s[SEQ].load(Relaxed) != seq || pmode & 0o170000 != 0o040000 {
        return None;
    }
    // 親がリンクをたどらずに着いたものなら、中の名前も (リンクをたどる答えは、書く前にふつうの道へ)
    let plain = shape >> 42 & 1 != 0;
    if NAMES[dbox].load(Acquire) != want || EPOCH.load(Acquire) != epoch {
        return Some((plain, mnt));
    }
    // 親もだれでもは通れなければ gates に (vfs の walk と同じ)。owner は uid | gid << 32、gates は uid << 32 | gid
    let mut ngates = ngates;
    if pmode & 0o111 != 0o111 {
        if ngates == GATES_MAX {
            return Some((plain, mnt));
        }
        gw[ngates] = (owner & 0xffff_ffff) << 32 | owner >> 32;
        modes |= ((pmode & 0xffff) as u64) << (16 * ngates);
        ngates += 1;
    }
    dw[ndirs] = (dbox as u64) << 48 | (want & 0xffff_ffff_ffff);
    let ino_ver = found.map(|(id, st, ver)| (box_of(id), ver, st, mnt));
    put(tag, key, follow, &dw[..ndirs + 1], &gw[..ngates], modes, epoch, true, plain && ino_ver.is_some(), ino_ver.as_ref());
    Some((plain, mnt))
}

/// 表にない (か古い) key の答えを、親のディレクトリ (表になければ、近い先祖から 1 段ずつ: learn_dirs) で、ext4 の名前を
/// 1 つ引いて出し、表にも書く (Linux の
/// lookup_slow が、親の i_rwsem をいっしょに持って ->lookup を呼び、dentry を作るのと同じ: fastdir::lookup_name)。
/// ないなら「ない」、あればその stat。リンクをたどるもの、マウント先 (かぶせたものの根がほんとうの答え)、
/// 引けないもの (名前が長すぎる、読むブロックがキャッシュにない、許しがない ...) は None (ふつうの道へ)
// [lockless]
fn learn_lookup(p: &Proc, key: &[u8], follow: bool, base: Option<(usize, u64)>) -> Option<Answer> {
    if key.is_empty() {
        return None;
    }
    // 全体の版 (マウント) は、引く前に読む: 引いたあとに変わったものは、書くときに落とす
    let epoch = EPOCH.load(Acquire);
    let parent = &key[..up(key)];
    let dir = parent_dir(p, parent, base).or_else(|| learn_dirs(p, parent, epoch))?;
    learn_name(p, key, follow, dir, epoch)
}

/// 畳んだパス key の親の長さ (/ のすぐ下なら 0)
// [lockless]
fn up(key: &[u8]) -> usize {
    key.iter().rposition(|&b| b == b'/').unwrap_or(0)
}

/// 表にないディレクトリ key (畳んだパス) を、表にあるいちばん近い先祖から 1 段ずつ引いて、みな表に書く (Linux の
/// link_path_walk。途中の dentry も残る)。着いたところの inode の番号。前は、答えを覚えるのはたずねたパスだけで、途中の
/// ディレクトリは残らなかった: 表に入りきらない木 (UE の 25 万のファイル) では、stat も open もみな大きなロックの中で頭から
/// たどっていた。リンクやマウント先を通るもの、呼んだ人が通れないところは None (ふつうの道へ)
// [lockless]
fn learn_dirs(p: &Proc, key: &[u8], epoch: u64) -> Option<u64> {
    let mut at = key.len();
    while at != 0 {
        at = up(&key[..at]);
        if let Some(mut dir) = dir_of(p, &key[..at]) {
            while at < key.len() {
                // at は区切りの / (頭のときだけは、名前のはじめ)
                let from = at + (at != 0) as usize;
                at = key[from..].iter().position(|&b| b == b'/').map_or(key.len(), |n| from + n);
                match learn_name(p, &key[..at], true, dir, epoch)? {
                    Answer::Found(st, ..) if st.mode & 0o170000 == 0o040000 => dir = st.ino,
                    _ => return None,
                }
            }
            return Some(dir);
        }
    }
    None
}

/// learn_lookup の 1 段: key の親は、いま確かめたディレクトリ dir。epoch は、それを確かめる前の全体の版
// [lockless]
fn learn_name(p: &Proc, key: &[u8], follow: bool, dir: u64, epoch: u64) -> Option<Answer> {
    let c = up(key);
    let (parent, name) = (&key[..c], &key[c + (c != 0) as usize..]);
    let name = core::str::from_utf8(name).ok().filter(|n| !n.is_empty() && n.len() <= 255)?;
    // (dir, name) の箱の版も、引く前に読む
    let (fs, tag) = (crate::fastdir::root_fs_id()?, crate::vfs::mnt_tag(p));
    let did = (fs, dir);
    let before = NAMES[name_box(did, crate::vfs::name_hash(name))].load(Acquire);
    match crate::fastdir::lookup_name(p, dir, name)? {
        None => {
            learn_under(tag, parent, name, follow, did, before, epoch, None);
            Some(Answer::Missing(true))
        }
        Some((ino, st, ver)) => {
            if (follow && st.mode & 0o170000 == 0o120000) || crate::vfs::is_mount_at(p, (fs, ino)) {
                return None;
            }
            let (plain, mnt) = learn_under(tag, parent, name, follow, did, before, epoch, Some(((fs, ino), st, ver))).unwrap_or((false, 0));
            Some(Answer::Found(st, true, plain && st.mode & 0o170000 != 0o120000, true, mnt))
        }
    }
}

/// ユーザーの path (NUL で終わる文字) を buf に写す (写っているページだけ。なければ None)
// [lockless]
pub(crate) fn user_path(p: &Proc, va: usize, buf: &mut [u8; 256]) -> Option<usize> {
    let mut n = 0;
    while n < buf.len() {
        // ページの終わりまでずつ (先のページが写っていなくても、文字がこのページで終われば読める)
        let end = ((va + n) | 0xfff) + 1;
        let take = (end - (va + n)).min(buf.len() - n);
        if !p.pt().copy_in_nofault(va + n, &mut buf[n..n + take]) {
            return None;
        }
        if let Some(z) = buf[n..n + take].iter().position(|&b| b == 0) {
            return Some(n + z);
        }
        n += take;
    }
    None
}

const AT_FDCWD: i64 = -100;
const AT_SYMLINK_NOFOLLOW: u64 = 0x100;
const AT_NO_AUTOMOUNT: u64 = 0x800;

/// 表の答え: あるもの (と mg) か、ない
enum Answer {
    /// stat、mg、plain (SHAPE)、fresh (inode の中身の版がいまのもの: stat がいまの inode のもの)、マウントの語 (vfs::mount_word)
    Found(Stat, bool, bool, bool, u64),
    /// 「ない」(いまディレクトリで引いたものなら true: /proc/ai/why のわけ)
    Missing(bool),
}

const NEWFSTATAT: u64 = 79;
const STATX: u64 = 291;
const ENOENT: i64 = 2;

/// syscall::fast の newfstatat: 表にあって、いまも正しければ答える (0 か -ENOENT)。でなければ None (ふつうの道へ)
// [lockless]
pub fn lookup(p: &Proc, dirfd: i64, pathp: usize, st: usize, flags: u64) -> Option<i64> {
    let mut norm = [0u8; PATH];
    let r = if flags & !(AT_SYMLINK_NOFOLLOW | AT_NO_AUTOMOUNT) != 0 {
        None
    } else {
        let follow = flags & AT_SYMLINK_NOFOLLOW == 0;
        find(p, dirfd, pathp, follow, false, &mut norm).and_then(|(a, len, base, follow)| match a {
            Answer::Found(s, _, _, fresh, _) => now_stat(p, &norm[..len], follow, s, fresh, base).and_then(|s| p.pt().copy_out_nofault(st, &s.to_bytes()).then_some(0)),
            Answer::Missing(looked) => Some(missing(p, NEWFSTATAT, &norm[..len], looked)),
        })
    };
    count(r)
}

/// syscall::fast の readlinkat: 表で、パス (最後のリンクはたどらない) がシンボリックリンクでないものなら EINVAL、ないなら
/// ENOENT (ふつうの道と同じわけを /proc/ai/why に)。リンクなら、中身を読むのはふつうの道で。大きさが 0 か int をこえる
/// もの (パスを見る前に EINVAL)、空のパス (dirfd そのもの) もふつうの道へ。musl の realpath はパスの段ごとに readlink する
// [lockless]
pub fn lookup_readlink(p: &Proc, dirfd: i64, pathp: usize, len: usize) -> Option<i64> {
    const READLINKAT: u64 = 78;
    if len == 0 || len > i32::MAX as usize {
        return None;
    }
    let mut norm = [0u8; PATH];
    let r = find(p, dirfd, pathp, false, false, &mut norm).and_then(|(a, len, ..)| match a {
        Answer::Found(s, ..) if s.mode & 0o170000 == 0o120000 => None,
        Answer::Found(..) => {
            let mut raw = [0u8; 256];
            let n = user_path(p, pathp, &mut raw).unwrap_or(0);
            crate::why::fast_not_link(p, READLINKAT, core::str::from_utf8(&raw[..n]).unwrap_or("?"));
            Some(-22)
        }
        Answer::Missing(looked) => Some(missing(p, READLINKAT, &norm[..len], looked)),
    });
    count(r)
}

/// 「ない」と答える: ふつうの道と同じわけを /proc/ai/why に (looked なら、いまディレクトリで引いたもの: ふつうの道が
/// たどって見つけなかったときと同じ。でなければ覚えにあった「ない」)
// [lockless]
pub fn missing(p: &Proc, nr: u64, key: &[u8], looked: bool) -> i64 {
    let key = core::str::from_utf8(key).unwrap_or("?");
    match key.rfind('/') {
        _ if !looked => crate::why::fast_missing(p, nr, key),
        Some(c) => crate::why::fast_missing_at(p, nr, &key[..c], &key[c + 1..]),
        None => crate::why::fast_missing_at(p, nr, "", key),
    }
    -ENOENT
}

/// syscall::fast の statx。ふつうの道 (sysfile::statx) が EINVAL にするもの (mask の予約のビット、SYNC の 2 つとも、
/// 知らないフラグ) と AT_EMPTY_PATH、NULL のパス、STATX_DIOALIGN と STATX_WRITE_ATOMIC を聞くもの (ext4 の印と
/// ブロック装置: sysfile::statx_more) は、ふつうの道へ
// [lockless]
pub fn lookup_statx(p: &Proc, dirfd: i64, pathp: usize, flags: u64, mask: u32, buf: usize) -> Option<i64> {
    const AT_STATX_SYNC_TYPE: u64 = 0x6000;
    let r = if mask & (0x8000_0000 | 0x2000 | 0x10000) != 0 || flags & AT_STATX_SYNC_TYPE == AT_STATX_SYNC_TYPE || flags & !(AT_SYMLINK_NOFOLLOW | AT_NO_AUTOMOUNT | AT_STATX_SYNC_TYPE) != 0 || pathp == 0 {
        None
    } else {
        let mut norm = [0u8; PATH];
        let follow = flags & AT_SYMLINK_NOFOLLOW == 0;
        find(p, dirfd, pathp, follow, false, &mut norm).and_then(|(a, len, base, follow)| match a {
            // マウントがわからなければ、ふつうの道へ
            Answer::Found(_, _, _, _, 0) => None,
            Answer::Found(s, mg, _, fresh, mnt) => now_stat(p, &norm[..len], follow, s, fresh, base).and_then(|s| p.pt().copy_out_nofault(buf, &s.to_statx(mask, mg, (mnt & crate::vfs::WORD_ID, mnt & crate::vfs::WORD_ROOT != 0))).then_some(0)),
            Answer::Missing(looked) => Some(missing(p, STATX, &norm[..len], looked)),
        })
    };
    count(r)
}

/// 大きなロックなしの open (file::fast_open) の、表の stat が古いもの (open_lookup の答え: リンクはたどったもの) を、
/// いまの inode のものに書きなおして (now_stat)。だめなら None
pub fn open_now(p: &Proc, key: &[u8], st: Stat, base: Option<(usize, u64)>) -> Option<Stat> {
    now_stat(p, key, true, st, false, base)
}

/// 表の答えの stat が古ければ (fresh でない: inode を書いたあと)、いまの stat を inode の覚えから読む (Linux の stat が
/// dentry の先の inode から読むのと同じ)。まず ext4 の inode の覚え (metas) から、ディレクトリのロックなしで: 読んだあとで、
/// 表の答えが書きなおされておらず、通ったところの版もいまも同じなら、名前はいまもその inode をさしている (inode を返す
/// ものは、みな先に版を進める: ふつうの道の unlink と rename、ロックなしの unlink)。覚えになければ、名前がいまもその inode
/// をさすことを ext4 が親のディレクトリのロックの中で確かめて読む (fastdir::fresh_stat)。どちらも表の stat を書きなおす
/// (読む前に取った inode の版で: そのあとに書かれれば、次はまた古い)。base は開いているディレクトリから引いたときの
/// (そのパスの長さ, inode の番号: dir_base)。読めなければ None (ふつうの道へ)
// [lockless]
fn now_stat(p: &Proc, key: &[u8], follow: bool, st: Stat, fresh: bool, base: Option<(usize, u64)>) -> Option<Stat> {
    if fresh {
        return Some(st);
    }
    if !crate::fastdir::on_root(&st) {
        return None;
    }
    let tag = crate::vfs::mnt_tag(p);
    let s = slot_of(tag, key, follow)?;
    let seq = s[SEQ].load(Acquire);
    if seq & 1 != 0 || !holds(s, tag, key, follow) || s[STAT0].load(Relaxed) != st.ino {
        return None;
    }
    let ib = s[INO_BOX].load(Relaxed) as usize % BOXES;
    let ver = INOS[ib].load(Acquire);
    if let Some(now) = crate::fastdir::cached_stat(st.ino)
        && trail_ok(s, seq)
    {
        refresh(tag, key, follow, ib, ver, &now);
        return Some(now);
    }
    let (parent, name) = match key.iter().rposition(|&b| b == b'/') {
        Some(c) => (&key[..c], &key[c + 1..]),
        None => (&key[..0], key),
    };
    let dir = parent_dir(p, parent, base)?;
    let now = crate::fastdir::fresh_stat(dir, core::str::from_utf8(name).ok().filter(|n| !n.is_empty())?, st.ino)?;
    refresh(tag, key, follow, ib, ver, &now);
    Some(now)
}

/// 表の場所 s が seq のときから書きなおされておらず、全体の版と、通ったところ ((ディレクトリ, 名前) の箱) の版が
/// いまも同じか (now_stat が inode の覚えを読んだあとに)
// [lockless]
fn trail_ok(s: &[AtomicU64; 64], seq: u64) -> bool {
    core::sync::atomic::fence(Acquire);
    let ndirs = ((s[SHAPE].load(Relaxed) >> 24 & 0xff) as usize).min(DIRS_MAX);
    s[EPOCH_W].load(Relaxed) == EPOCH.load(Acquire)
        && (0..ndirs).all(|i| {
            let w = s[DIR0 + i].load(Relaxed);
            w & 0xffff_ffff_ffff == NAMES[(w >> 48) as usize].load(Acquire) & 0xffff_ffff_ffff
        })
        && s[SEQ].load(Acquire) == seq
}

/// key の答えの stat を、いまの inode のもの (st と、読む前に取った inode の箱 ib の版 ver) に書きなおす (ほかの印は
/// そのまま)。書いている人がいれば書かない。そのあいだに場所がほかの鍵に使われていれば何もしない
// [lockless]
fn refresh(tag: u64, key: &[u8], follow: bool, ib: usize, ver: u64, st: &Stat) {
    let Some(s) = slot_of(tag, key, follow) else { return };
    let seq = s[SEQ].load(Relaxed);
    if seq & 1 != 0 || s[SEQ].compare_exchange(seq, seq | 1, Acquire, Relaxed).is_err() {
        return;
    }
    core::sync::atomic::fence(Release);
    let same = holds(s, tag, key, follow) && s[SHAPE].load(Relaxed) >> 41 & 1 == 0 && s[INO_BOX].load(Relaxed) as usize % BOXES == ib && s[STAT0].load(Relaxed) == st.ino;
    if same {
        s[INO_GEN].store(ver, Relaxed);
        for (i, w) in stat_words(st).iter().enumerate() {
            s[STAT0 + i].store(*w, Relaxed);
        }
    }
    s[SEQ].store((seq | 1) + 1, Release);
}

/// 表で引いたものの親 (畳んだパス parent) のディレクトリの inode の番号: 開いているディレクトリから引いたもので、その
/// ディレクトリが親なら、もう確かめた番号 (base)。ほかは表で (dir_of)
// [lockless]
pub fn parent_dir(p: &Proc, parent: &[u8], base: Option<(usize, u64)>) -> Option<u64> {
    match base {
        Some((len, ino)) if len == parent.len() => Some(ino),
        _ => dir_of(p, parent),
    }
}

/// 大きなロックなしの open (file::fast_open) が引く答え: リンクをたどった stat と、リンクをたどらずに着いたか、stat が
/// いまの inode のものか (書いたあとは inode の版が進んで古い。名前と inode の番号は正しい)、開いているディレクトリから
/// 引いたならそのディレクトリ (dir_base)、マウントの語 (vfs::mount_word) か、ない
pub enum Open {
    Found(Stat, bool, bool, Option<(usize, u64)>, u64),
    /// 「ない」(いまディレクトリで引いたものなら true)
    Missing(bool),
}

/// file::fast_open: path (dirfd からの、follow なら最後のリンクをたどる: O_NOFOLLOW でなければ) が表にあって、通ったところが
/// いまも同じで、呼んだ人が途中を通れれば、その答えと norm に畳んだパスの長さ。でなければ None (ふつうの道へ)。stat の数
/// (HITS / MISSES) には入れない
pub fn open_lookup(p: &Proc, dirfd: i64, pathp: usize, follow: bool, norm: &mut [u8; PATH]) -> Option<(Open, usize)> {
    find(p, dirfd, pathp, follow, false, norm).map(|(a, len, base, _)| {
        let a = match a {
            Answer::Found(s, _, plain, fresh, mnt) => Open::Found(s, plain, fresh, base, mnt),
            Answer::Missing(looked) => Open::Missing(looked),
        };
        (a, len)
    })
}

/// 大きなロックなしの open (file::fast_open) が、表の答えがいまも正しいと確かめてから、ふつうの道へ渡したもの
/// (CPU ごとに、スレッドとパスのアドレス)。ふつうの道の openat は、これを同じ答えでもういちど覚えない: 棚にない
/// ファイルを次々に開くと、開くたびに表を書きなおしていた (TCG で 7 us)。ほかの CPU へ移ったり、ちがうものが残って
/// いたりしても、覚えるか覚えないかだけ (答えは変わらない)
static SEEN: [(core::sync::atomic::AtomicUsize, core::sync::atomic::AtomicUsize); crate::smp::MAXCPU] = [const { (core::sync::atomic::AtomicUsize::new(0), core::sync::atomic::AtomicUsize::new(0)) }; crate::smp::MAXCPU];

/// fast_open が、スレッド tid のパス pathp の答えを確かめてから、ふつうの道へ
pub fn seen_set(tid: u32, pathp: usize) {
    let s = &SEEN[crate::smp::id() % crate::smp::MAXCPU];
    s.0.store(tid as usize, Relaxed);
    s.1.store(pathp, Relaxed);
}

/// ふつうの道の openat: いまのシステムコールの前に、fast_open が同じものを確かめたか (印は消す)
pub fn seen_take(tid: u32, pathp: usize) -> bool {
    let s = &SEEN[crate::smp::id() % crate::smp::MAXCPU];
    let same = pathp != 0 && s.0.load(Relaxed) == tid as usize && s.1.load(Relaxed) == pathp;
    s.1.store(0, Relaxed);
    same
}

/// 全体の版 (マウントやルートが変わると増える: epoch_bump)。file の棚 (Shelf) が、しまったときの版とくらべる
// [lockless]
pub fn epoch() -> u64 {
    EPOCH.load(Acquire)
}

// [lockless]
fn count(r: Option<i64>) -> Option<i64> {
    if r.is_some() { &HITS } else { &MISSES }.fetch_add(1, Relaxed);
    r
}

/// 表から答えを探す: (答え, norm に畳んだパスの長さ, 開いているディレクトリから引いたならそのディレクトリ (dir_base),
/// 最後のリンクをたどったか (name/ と . はたどる))。表にないか、古いか、通れないかもしれなければ None。ino なら inode の
/// 中身の版も (でなければ、古いかは答えの fresh に)
// [lockless]
fn find(p: &Proc, dirfd: i64, pathp: usize, follow: bool, ino: bool, norm: &mut [u8; PATH]) -> Option<(Answer, usize, Option<(usize, u64)>, bool)> {
    // しくじらせる決まり (fail.rs) があれば、それを通すためにふつうの道へ
    if crate::debug::FAIL_ON.load(Relaxed) {
        return None;
    }
    let mut raw = [0u8; 256];
    let rlen = user_path(p, pathp, &mut raw)?;
    let path = &raw[..rlen];
    if path.is_empty() {
        return None;
    }
    // /dev/stdin や /proc/self/fd/N (sysfile の fd_link) は、ふつうの道
    if path.starts_with(b"/dev/") || path.starts_with(b"/proc/") {
        return None;
    }
    let cwd = usable(p)?;
    // 開いているディレクトリからのものは、そのディレクトリのパスから (dir_base)。絶対のパスは dirfd を見ない
    let ((len, tail), base) = if dirfd == AT_FDCWD || path[0] == b'/' {
        (normalize(cwd.base(path)?, path, norm)?, None)
    } else {
        let mut buf = [0u8; PATH];
        let (blen, dir) = dir_base(p, dirfd, &mut buf)?;
        (normalize(&buf[..blen], path, norm)?, Some((blen, dir)))
    };
    // cwd と fd の表はもう見ない (門を出る: ほかのスレッドの chdir や close を、ext4 で引くあいだ待たせない)
    let ver = cwd.ver;
    drop(cwd);
    let follow = follow || tail != Tail::Name;
    // 表になければ (古ければ)、親のディレクトリから名前を 1 つ引いて (learn_lookup)
    let a = check(p, &norm[..len], follow, ino).or_else(|| learn_lookup(p, &norm[..len], follow, base))?;
    // ディレクトリからの相対なら、引くあいだにマウントの表が変わっていないか (変わると、その名前は、かぶせたものを指すかもしれない)
    if path[0] != b'/' && crate::vfs::mounts_ver() != ver {
        return None;
    }
    // name/ と . は、ディレクトリでなければふつうの道 (ENOTDIR) へ。. は、呼んだ人がそこを通れるときだけ (でなければ
    // ふつうの道が EACCES)
    if tail != Tail::Name
        && let Answer::Found(st, ..) = &a
    {
        let m = crate::vfs::Meta { mode: st.mode, uid: st.uid, gid: st.gid, ..crate::vfs::Meta::default() };
        if st.mode & 0o170000 != 0o040000 || (tail == Tail::Dot && !p.cred.may(&m, crate::cred::X, false)) {
            return None;
        }
    }
    Some((a, len, base, follow))
}

/// 開いているディレクトリ dirfd (fstatat や openat の) の、畳んだパスを out に (その長さと inode の番号): ext4 の
/// ディレクトリで、そのパスがいまも表でその inode をさすときだけ (開いたあとで名前を変えたり、上にかぶせたりしていれば、ふつうの道が inode からたどる)。
/// fd の表は usable の門の中で読む (自分だけのものか、ほかのスレッドが変えられない): 見ているあいだにだれも変えない。
/// OpenFile の kind は作ったときのまま
// [lockless]
fn dir_base(p: &Proc, dirfd: i64, out: &mut [u8; PATH]) -> Option<(usize, u64)> {
    let t = p.files.as_ref()?.get();
    let fd = t.fds.get(usize::try_from(dirfd).ok()?)?.as_ref()?;
    // 借りずに (ほかのプロセスと分けている OpenFile かもしれない: 位置などを書きかえていても、kind は読める)
    let of = unsafe { &*fd.file.as_ptr() };
    let crate::file::Kind::Inode(ino, path) = &of.kind else { return None };
    let key = path.text().as_bytes();
    // 名前で見えないもの (ほかのマウントの namespace で開いたもの、かくれたもの) は、ふつうの道で
    if !ino.fast_stat() || key.len() > PATH || !path.clear(crate::vfs::mnt_tag(p), crate::vfs::mounts_ver()) {
        return None;
    }
    match check(p, key, true, false)? {
        Answer::Found(st, ..) if is_dir(&st) && st.ino == ino.id().1 => {}
        _ => return None,
    }
    out[..key.len()].copy_from_slice(key);
    Some((key.len(), ino.id().1))
}

/// 大きなロックなしの作る・消す (fastdir.rs): ディレクトリ dpath (dirfd からの、リンクをたどる。空なら cwd) が表にあって、
/// 通ったところがいまも同じで、呼んだ人が途中を通れれば、その inode の番号と、norm に畳んだパスの長さと、マウントの語。ディレクトリの
/// inode の中身の版は見ない (そのディレクトリに作るたびに進む): 許しや、いまもディレクトリかは、呼ぶ側が ext4 のロックの
/// 中で inode から読む
pub fn dir_lookup(p: &Proc, dirfd: i64, dpath: &[u8], norm: &mut [u8; PATH]) -> Option<(u64, usize, u64)> {
    if crate::debug::FAIL_ON.load(Relaxed) || (dirfd != AT_FDCWD && dpath.first() != Some(&b'/')) {
        return None;
    }
    if dpath.starts_with(b"/dev/") || dpath.starts_with(b"/proc/") || dpath == b"/dev" || dpath == b"/proc" {
        return None;
    }
    let cwd = usable(p)?;
    let (len, _) = normalize(cwd.base(dpath)?, dpath, norm)?;
    let ver = cwd.ver;
    drop(cwd);
    let a = check(p, &norm[..len], true, false)?;
    // find と同じ
    if dpath.first() != Some(&b'/') && crate::vfs::mounts_ver() != ver {
        return None;
    }
    match a {
        Answer::Found(st, _, _, _, mnt) if is_dir(&st) => Some((st.ino, len, mnt)),
        _ => None,
    }
}

/// 大きなロックなしの open (fastdir::fast_open): 表で引いたファイルの親 (畳んだパス key) のディレクトリが、表にあって
/// いまも正しく、呼んだ人が途中を通れれば、その inode の番号 (許しや、いまもディレクトリかは、呼ぶ側が ext4 のロックの
/// 中で inode から読む)
// [lockless]
pub fn dir_of(p: &Proc, key: &[u8]) -> Option<u64> {
    match check(p, key, true, false)? {
        Answer::Found(st, ..) if is_dir(&st) => Some(st.ino),
        _ => None,
    }
}

/// ルートの ext4 のディレクトリか: inode の番号だけで引く速い道 (fastdir.rs) の相手はルートだけなので、ほかの ext4 のものは渡さない
// [lockless]
fn is_dir(st: &Stat) -> bool {
    st.mode & 0o170000 == 0o040000 && crate::fastdir::on_root(st)
}

/// key (畳んだパス) の答えが表にあって、いまも正しく、呼んだ人が途中を通れれば、その答え。ino なら inode の中身の版も見る
/// (でなければ、同じかを答えの fresh に)
// [lockless]
fn check(p: &Proc, key: &[u8], follow: bool, ino: bool) -> Option<Answer> {
    let tag = crate::vfs::mnt_tag(p);
    let s = slot_of(tag, key, follow)?;
    let seq = s[SEQ].load(Acquire);
    if seq & 1 != 0 || seq == 0 {
        return None;
    }
    let shape = s[SHAPE].load(Relaxed);
    let (ndirs, ngates) = ((shape >> 24 & 0xff) as usize, (shape >> 32 & 0xff) as usize);
    if !holds(s, tag, key, follow) || ndirs > DIRS_MAX || ngates > GATES_MAX {
        return None;
    }
    if s[EPOCH_W].load(Relaxed) != EPOCH.load(Acquire) {
        return None;
    }
    let is_missing = shape >> 41 & 1 != 0;
    let ib = s[INO_BOX].load(Relaxed) as usize % BOXES;
    let fresh = is_missing || s[INO_GEN].load(Relaxed) == INOS[ib].load(Acquire);
    if ino && !fresh {
        return None;
    }
    for i in 0..ndirs {
        let w = s[DIR0 + i].load(Relaxed);
        if w & 0xffff_ffff_ffff != NAMES[(w >> 48) as usize].load(Acquire) & 0xffff_ffff_ffff {
            return None;
        }
    }
    // だれでもは通れないディレクトリを、呼んだ人が通れるか (覚えたのはほかの人かもしれない)
    let modes = s[GATE_MODES].load(Relaxed);
    for i in 0..ngates {
        let g = s[GATE0 + i].load(Relaxed);
        let m = crate::vfs::Meta { mode: (modes >> (16 * i) & 0xffff) as u32, uid: (g >> 32) as u32, gid: g as u32, ..crate::vfs::Meta::default() };
        if !p.cred.may(&m, crate::cred::X, false) {
            return None;
        }
    }
    let mut w = [0u64; WORDS - STAT0];
    for (i, w) in w.iter_mut().enumerate() {
        *w = s[STAT0 + i].load(Relaxed);
    }
    // 読んでいるあいだに書かれていなければ、正しい
    core::sync::atomic::fence(Acquire);
    if s[SEQ].load(Relaxed) != seq {
        return None;
    }
    if is_missing {
        return Some(Answer::Missing(false));
    }
    let st = words_stat(&w);
    Some(Answer::Found(st, shape >> 40 & 1 != 0, shape >> 42 & 1 != 0, fresh, w[MNT_W - STAT0]))
}
