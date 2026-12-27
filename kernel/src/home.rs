// 開いたもの (fd、cwd、根) がどのマウントのものか (Linux の struct path: マウントと、その中のもの)
//
// 名前 (文字) だけで覚えると、あとからマウントしたものと区別がつかない: 読むだけのマウントのディレクトリを開いてから、その上に
// ほかのものをかぶせると、同じ名前が、書けるマウントを指す。なので、開いたときのマウントの番号と、マウントの根からのパスを持つ (Spot)。
//
// パスから引く関数 (vfs) に渡すのは文字: いまのプロセスに、その名前で見えるなら、ふつうの名前。ほかのマウントの namespace のもの、
// 上にかぶせたものの下にかくれたもの、はなれたマウント (fsmount、open_tree) と、外したマウントのものは、印をつけた文字
// ("\0mnt:番号/マウントの根からのパス")。0 番は、マウントの表にいないもの (memfd など: 書けて、印はない)
use alloc::borrow::Cow;
use alloc::string::String;
use core::sync::atomic::{AtomicUsize, Ordering::Relaxed};

const MARK: &str = "\0mnt:";

/// これより長い文字は、持っているあいだ数える (Text)
pub const LONG: usize = 256;
/// 根からのパスの長さの上限。aios がえらんだちがい (deep-path): Linux の dentry とちがって、パスを文字で持つので
const DEEPEST: usize = 64 << 10;
/// いま持っている長い文字の合計 (バイト)
static HELD: AtomicUsize = AtomicUsize::new(0);

/// 持ちつづける文字 (開いたもの、cwd、マウント)。Linux の dentry は深さによらず 1 つなのに、文字は深いところほど長い: 数えないと、
/// 深いところで開くだけで、カーネルのメモリを使いきれる
#[derive(Default)]
pub struct Text(String);

impl From<String> for Text {
    // [lockless]
    fn from(s: String) -> Text {
        if s.capacity() > LONG {
            HELD.fetch_add(s.capacity(), Relaxed);
        }
        Text(s)
    }
}

impl Clone for Text {
    // [lockless]
    fn clone(&self) -> Text {
        Text::from(String::from(&*self.0))
    }
}

impl Drop for Text {
    // [lockless]
    fn drop(&mut self) {
        if self.0.capacity() > LONG {
            HELD.fetch_sub(self.0.capacity(), Relaxed);
        }
    }
}

impl core::ops::Deref for Text {
    type Target = str;
    fn deref(&self) -> &str {
        &self.0
    }
}

/// パス path をあと n こ持ってよいか: 長すぎれば ENAMETOOLONG、長い文字の合計がカーネルのヒープの 1/8 (CAP_SYS_ADMIN なら 1/4) を
/// こえるなら ENOMEM
pub fn may_hold(path: &str, n: usize) -> Result<(), i64> {
    if path.len() > DEEPEST {
        return Err(-crate::vfs::ENAMETOOLONG);
    }
    if path.len() <= LONG {
        return Ok(());
    }
    may_grow(path.len().saturating_mul(n))
}

/// 持っている長い文字が、あと n バイトふえてよいか
pub fn may_grow(n: usize) -> Result<(), i64> {
    let (all, most) = (HELD.load(Relaxed).saturating_add(n), crate::heap::max_total());
    if all <= most / 8 || all <= most / 4 && crate::cred::current().capable_noaudit(crate::cred::CAP_SYS_ADMIN) {
        return Ok(());
    }
    Err(-12)
}

/// マウント mnt の、その根からのパス rel (先頭 / なし) に印をつける
pub fn mark(mnt: u32, rel: &str) -> String {
    let sep = if rel.is_empty() { "" } else { "/" };
    alloc::format!("{}{}{}{}", MARK, mnt, sep, rel)
}

/// 印のついたパスなら、(マウントの番号, その根からのパス (先頭 / なし))
pub fn split(path: &str) -> Option<(u32, &str)> {
    let r = path.strip_prefix(MARK)?;
    let (id, rest) = r.split_once('/').unwrap_or((r, ""));
    Some((id.parse().ok()?, rest))
}

/// 印のところ ("\0mnt:5") と、そのあとのパス (先頭 / なし)。印がなければ ("", path)
pub fn head(path: &str) -> (&str, &str) {
    if !path.starts_with('\0') {
        return ("", path);
    }
    path.split_once('/').unwrap_or((path, ""))
}

/// 印をとった文字 (先頭 / なし): 印つきならマウントの根からのパス
pub fn plain(path: &str) -> &str {
    head(path).1
}

/// 開いたもののところ。名前 (path) は、マウントが動いたり、上のディレクトリの名前が変わったりすると新しくする覚え (proc::turn) で、
/// ほんとうは mnt と、path の base から先
pub struct Spot {
    /// マウントの namespace の根からのパス (先頭 / なし)。はなれたマウントと外したマウントなら、その木の根から
    path: Text,
    /// マウントの番号。0 はマウントの表にいないもの (nsfs の口、memfd) と、いまの根 (Spot::root)
    mnt: u32,
    /// path のうち、マウント先の長さ
    base: u32,
    /// マウントがどの namespace にあったか (0 はどこにもない)
    ns: u64,
    /// ns の人に、path で見えるのをたしかめたときのマウントの表の版 (vfs::mounts_ver)
    seen: crate::proc::Seen,
}

impl Spot {
    /// いまのプロセスの文字 path (たどったあと。印つきでも) のもの
    pub fn new(path: String) -> Spot {
        crate::vfs::spot(path)
    }

    /// 部品から (vfs::spot)
    pub fn from_parts(path: String, mnt: u32, base: usize, ns: u64) -> Spot {
        Spot::held(path.into(), mnt, base as u32, ns, Default::default())
    }

    /// どの Spot も、ここで作る: マウントを使っている数に入れて (mntuse.rs)
    // [lockless]
    fn held(path: Text, mnt: u32, base: u32, ns: u64, seen: crate::proc::Seen) -> Spot {
        crate::mntuse::hold(mnt);
        Spot { path, mnt, base, ns, seen }
    }

    /// マウントの表の版 ver のとき、namespace ns の人に path で見えたもの
    pub fn seen_at(path: String, mnt: u32, base: usize, ns: u64, ver: u64) -> Spot {
        let seen = crate::proc::Seen::default();
        seen.set(ver);
        Spot::held(path.into(), mnt, base as u32, ns, seen)
    }

    /// seen_at を大きなロックなしの道から。word は vfs::mount_word、ver は引く前に読んだ vfs::mounts_ver
    pub fn fast(path: String, word: u64, ns: u64, ver: u64) -> Spot {
        use crate::vfs::{WORD_BASE, WORD_ID, WORD_LEN};
        Spot::seen_at(path, (word & WORD_ID) as u32, (word >> WORD_BASE & ((1 << WORD_LEN) - 1)) as usize, ns, ver)
    }

    /// マウントの表にいないもの (Linux のカーネルの中だけのマウント: memfd、nsfs) と、failfs の根
    pub fn nowhere(name: String) -> Spot {
        Spot::from_parts(name, 0, 0, 0)
    }

    /// 見る人のマウントの namespace の根 (いちばん上のもの)。chroot していない根と、はじめの cwd
    pub fn root() -> Spot {
        Spot::nowhere(String::new())
    }

    // [lockless]
    pub fn is_root(&self) -> bool {
        self.mnt == 0 && self.path.is_empty()
    }

    /// マウントの番号 (0 は、表にいないもの)
    pub fn mnt(&self) -> u32 {
        self.mnt
    }

    /// マウントの根からのパス
    pub fn rel(&self) -> &str {
        self.path[self.base as usize..].trim_start_matches('/')
    }

    /// 名前 (マウントのある namespace の根から)。人に見せるものと、大きなロックなしの道の鍵 (clear のとき)
    // [lockless]
    pub fn text(&self) -> &str {
        &self.path
    }

    /// マウントの namespace ns の人に、いま (版 ver) text で見えるのをもうたしかめたか
    // [lockless]
    pub fn clear(&self, ns: u64, ver: u64) -> bool {
        self.mnt == 0 || (self.ns == ns && self.seen.get() == ver)
    }

    /// いまのプロセスから見た文字 (その名前で見えないものは、印つき)
    pub fn here(&self) -> Cow<'_, str> {
        if self.mnt == 0 {
            let plain = self.path.is_empty() || self.path.starts_with('\0');
            return if plain { Cow::Borrowed(&self.path) } else { Cow::Owned(mark(0, &self.path)) };
        }
        let (ns, ver) = (crate::proc::mnt_id(), crate::vfs::mounts_ver());
        if self.clear(ns, ver) {
            return Cow::Borrowed(&self.path);
        }
        if self.ns == ns && crate::vfs::shows(self.mnt, &self.path, self.base as usize) {
            self.seen.set(ver);
            return Cow::Borrowed(&self.path);
        }
        Cow::Owned(crate::vfs::name_of(self.mnt, self.rel()))
    }

    /// 同じところか
    pub fn same(&self, o: &Spot) -> bool {
        self.mnt == o.mnt && *self.path == *o.path
    }

    /// もう、この名前と、そのうちマウント先の長さと、マウントの namespace か
    pub fn is(&self, path: &str, base: usize, ns: u64) -> bool {
        *self.path == *path && self.base as usize == base && self.ns == ns
    }

    /// ほかのマウントのところへ (namespace の写し: vfs::follow)
    pub fn onto(&mut self, mnt: u32, path: String, base: usize, ns: u64) {
        *self = Spot::from_parts(path, mnt, base, ns);
    }

    /// このディレクトリの中の name
    pub fn child(&self, name: &str) -> Spot {
        let sep = if self.path.is_empty() { "" } else { "/" };
        Spot::from_parts(alloc::format!("{}{}{}", &*self.path, sep, name), self.mnt, self.base as usize, self.ns)
    }

    /// 消したもの: 名前に印を (vfs::DELETED)
    pub fn deleted(&self) -> Spot {
        Spot::from_parts(alloc::format!("{}{}", &*self.path, crate::vfs::DELETED), self.mnt, self.base as usize, self.ns)
    }
}

impl Clone for Spot {
    // [lockless]
    fn clone(&self) -> Spot {
        // lockless-ok: 文字と版の写し (Rc はない)
        let (path, seen) = (self.path.clone(), self.seen.clone());
        Spot::held(path, self.mnt, self.base, self.ns, seen)
    }
}

/// 外したマウントと、はなれたマウントは、さいごの 1 つを手放すと片づける
impl Drop for Spot {
    // [lockless]
    fn drop(&mut self) {
        if self.mnt != 0 {
            crate::mntuse::free(self.mnt);
            crate::vfs::let_go(self.mnt);
        }
    }
}
