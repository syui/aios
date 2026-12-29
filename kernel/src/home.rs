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

/// 開いたもののところ (Linux の struct path)。ほんとうは mnt と、path の base から先で、名前 (path) は覚え。
///
/// あとから、マウントが動いたり、上のディレクトリの名前が変わったりする。そのたびに、みなの持つものを直して回ると、持つ人の数だけかかるし、
/// 見つからないもの (ソケットで送っている途中のもの) は、前の名前のままになる。だから直して回らずに、変えたことを控えておき
/// (vfs::Renames)、名前が要るときに、たしかめた版 (word) よりあとの控えで直して読む (now、here、name)
pub struct Spot {
    /// マウントの namespace の根からのパス (先頭 / なし)。はなれたマウントと外したマウントなら、その木の根から
    path: Text,
    /// マウントの番号。0 はマウントの表にいないもの (nsfs の口、memfd) と、いまの根 (Spot::root)
    mnt: u32,
    /// path のうち、マウント先の長さ
    base: u32,
    /// マウントがどの namespace にあったか (0 はどこにもない)
    ns: u64,
    /// 名前が正しいのをたしかめたときの版 (vfs::mounts_ver) * 2 + そのとき ns の人に path で見えたか
    word: crate::proc::Seen,
    /// 開いたものの inode (vfs::ino_key。0 はわからない): 消したあとに同じ名前で作ったほかのものと、とりちがえない
    key: u64,
}

impl Spot {
    /// いまのプロセスの文字 path (たどったあと。印つきでも) のもの
    pub fn new(path: String) -> Spot {
        crate::vfs::spot(path)
    }

    /// 同じく、inode ino の
    pub fn of(path: String, ino: &crate::vfs::InodeRef) -> Spot {
        let mut s = Spot::new(path);
        s.mine(ino.id());
        s
    }

    /// 部品から (vfs::spot)
    pub fn from_parts(path: String, mnt: u32, base: usize, ns: u64) -> Spot {
        Spot::held(path.into(), mnt, base as u32, ns, crate::vfs::mounts_ver() << 1, 0)
    }

    /// どの Spot も、ここで作る: マウントを使っている数に入れて (mntuse.rs)
    // [lockless]
    fn held(path: Text, mnt: u32, base: u32, ns: u64, word: u64, key: u64) -> Spot {
        crate::mntuse::hold(mnt);
        let s = Spot { path, mnt, base, ns, word: Default::default(), key };
        s.word.set(word);
        s
    }

    /// 版 ver のとき、namespace ns の人に path で見えたもの
    pub fn seen_at(path: String, mnt: u32, base: usize, ns: u64, ver: u64) -> Spot {
        Spot::held(path.into(), mnt, base as u32, ns, ver << 1 | 1, 0)
    }

    /// これは inode id のもの
    // [lockless]
    pub fn mine(&mut self, id: (usize, u64)) {
        self.key = crate::vfs::ino_key(id);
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
    // [lockless]
    pub fn mnt(&self) -> u32 {
        self.mnt
    }

    /// マウントの根からのパス (now のものの)
    pub fn rel(&self) -> &str {
        self.path[self.base as usize..].trim_start_matches('/')
    }

    /// 覚えている名前。古いかもしれない: 長さを見るときと、大きなロックなしの道の鍵 (clear のとき) だけ
    // [lockless]
    pub fn text(&self) -> &str {
        &self.path
    }

    /// inode (vfs::ino_key。0 はわからない)
    pub fn key(&self) -> u64 {
        self.key
    }

    /// どの namespace のマウントか、名前をたしかめた版 (vfs::moved)
    pub fn told(&self) -> (u64, u64) {
        (self.ns, self.word.get() >> 1)
    }

    /// いまの名前のもの。変わっていれば、直した写し
    pub fn now(&self) -> Cow<'_, Spot> {
        let ver = crate::vfs::mounts_ver();
        if self.mnt == 0 || self.word.get() >> 1 == ver {
            return Cow::Borrowed(self);
        }
        match crate::vfs::moved(self) {
            Some((path, base, ns)) => Cow::Owned(Spot::held(path.into(), self.mnt, base as u32, ns, ver << 1, self.key)),
            // ディレクトリの名前もマウントも変わっていなければ、見えるのもそのまま
            None => {
                let seen = self.word.get() & 1 != 0 && self.word.get() >> 1 >= crate::vfs::dirs_ver();
                self.word.set(ver << 1 | seen as u64);
                Cow::Borrowed(self)
            }
        }
    }

    /// 覚えている名前が、もう古いか
    pub fn stale(&self) -> bool {
        matches!(self.now(), Cow::Owned(_))
    }

    /// 覚えている名前を、いまのものに。大きなロックなしの道が読んでいないところで
    pub fn settle(&mut self) {
        if let Cow::Owned(s) = self.now() {
            *self = s;
        }
    }

    /// 人に見せる名前 (マウントのある namespace の根から。先頭 / なし)
    pub fn name(&self) -> Cow<'_, str> {
        match self.now() {
            Cow::Borrowed(s) => Cow::Borrowed(plain(&s.path)),
            Cow::Owned(s) => Cow::Owned(plain(&s.path).into()),
        }
    }

    /// マウントの namespace ns の人に text で見えるのを、版 ver (vfs::mounts_ver。ディレクトリのものなら vfs::dirs_ver) からあとに、もう
    /// たしかめたか
    // [lockless]
    pub fn clear(&self, ns: u64, ver: u64) -> bool {
        self.mnt == 0 || (self.ns == ns && self.word.get() & 1 != 0 && self.word.get() >> 1 >= ver)
    }

    /// いまのプロセスから見た文字 (その名前で見えないものは、印つき)
    pub fn here(&self) -> Cow<'_, str> {
        if self.mnt == 0 {
            let plain = self.path.is_empty() || self.path.starts_with('\0');
            return if plain { Cow::Borrowed(&self.path) } else { Cow::Owned(mark(0, &self.path)) };
        }
        let (ns, ver) = (crate::proc::mnt_id(), crate::vfs::mounts_ver());
        let shows = |s: &Spot| s.ns == ns && crate::vfs::shows(s.mnt, &s.path, s.base as usize);
        match self.now() {
            Cow::Borrowed(s) if s.clear(ns, ver) => Cow::Borrowed(&s.path),
            Cow::Borrowed(s) if shows(s) => {
                s.word.set(ver << 1 | 1);
                Cow::Borrowed(&s.path)
            }
            Cow::Owned(s) if shows(&s) => Cow::Owned(String::from(&*s.path)),
            s => Cow::Owned(crate::vfs::name_of(s.mnt, s.rel())),
        }
    }

    /// 同じところか
    pub fn same(&self, o: &Spot) -> bool {
        self.mnt == o.mnt && *self.now().path == *o.now().path
    }

    /// もう、namespace ns のマウント先 target の、rel の名前か
    pub fn is(&self, target: &str, rel: &str, ns: u64) -> bool {
        self.ns == ns && self.base as usize == target.len() && self.path.starts_with(target) && self.rel() == rel
    }

    /// ほかのマウントのところへ (namespace の写し: vfs::follow)
    pub fn onto(&mut self, mnt: u32, path: String, base: usize, ns: u64) {
        *self = Spot::held(path.into(), mnt, base as u32, ns, crate::vfs::mounts_ver() << 1, self.key);
    }

    /// このディレクトリの中の name
    pub fn child(&self, name: &str) -> Spot {
        let s = self.now();
        let sep = if s.path.is_empty() { "" } else { "/" };
        Spot::from_parts(alloc::format!("{}{}{}", &*s.path, sep, name), s.mnt, s.base as usize, s.ns)
    }

    /// 消したもの: 名前に印を (vfs::DELETED)
    pub fn deleted(&self) -> Spot {
        let s = self.now();
        Spot::held(alloc::format!("{}{}", &*s.path, crate::vfs::DELETED).into(), s.mnt, s.base, s.ns, crate::vfs::mounts_ver() << 1, s.key)
    }
}

impl Clone for Spot {
    // [lockless]
    fn clone(&self) -> Spot {
        // lockless-ok: 文字の写し (Rc はない)
        let path = self.path.clone();
        Spot::held(path, self.mnt, self.base, self.ns, self.word.get(), self.key)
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
