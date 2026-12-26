// 開いたもの (fd、cwd、根) がどのマウントの namespace のものか (Linux の struct path の mnt にあたる)
//
// aios は開いたもののパスを文字で覚え、マウントの印 (読むだけ、nosuid、nodev、noexec) は、その文字でマウントの表を引いて見る。
// 表は namespace ごとなので、開いた namespace もいっしょに覚える (Spot)。ほかの namespace の人が使うときだけ、頭に印をつけた文字
// ("\0ns:番号/…"。はなれたマウントの "\0mnt:番号/…" と同じ考え) にして渡し、パスから引く関数 (vfs) は、印の namespace の表で引く。
// 印をつけないと、読むだけのマウントで開いたディレクトリの fd が、そこを書けるように見ている namespace では書けてしまう
use alloc::borrow::Cow;
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;

/// なくなった namespace にあったマウント 1 つ (印だけ。ファイルシステムは持たない)
pub struct Stone {
    /// マウント先 (先頭 / なし。根は "")
    pub target: String,
    pub id: u32,
    pub ro: bool,
    pub attrs: u32,
    pub fs: usize,
    pub root_path: String,
}

/// マウントの namespace の名札。その namespace で開いたものが持つ: namespace がなくなっても、持つものがあるあいだは、マウントの印が
/// のこる (Linux は開いたものがマウントを持つ)
pub struct Home {
    pub id: u64,
    tomb: crate::spinlock::SpinLock<Option<Arc<[Stone]>>>,
}

/// 名札をみな (番号から引くため)
static HOMES: crate::spinlock::SpinLock<Vec<Weak<Home>>> = crate::spinlock::SpinLock::new(Vec::new());

impl Home {
    pub fn new(id: u64) -> Arc<Home> {
        let h = Arc::new(Home { id, tomb: crate::spinlock::SpinLock::new(None) });
        let mut all = HOMES.lock();
        all.retain(|w| w.strong_count() > 0);
        all.push(Arc::downgrade(&h));
        h
    }

    /// 番号 id の名札。だれも持っていなければ None
    pub fn find(id: u64) -> Option<Arc<Home>> {
        HOMES.lock().iter().find_map(|w| w.upgrade().filter(|h| h.id == id))
    }

    /// namespace がなくなる: ほかに持つものがあれば、マウントの印をのこす
    pub fn bury(self: &Arc<Home>, stones: impl FnOnce() -> Vec<Stone>) {
        if Arc::strong_count(self) > 1 {
            *self.tomb.lock() = Some(stones().into());
        }
    }

    /// なくなった namespace のマウント (まだあれば None)
    pub fn stones(&self) -> Option<Arc<[Stone]>> {
        self.tomb.lock().clone()
    }
}

const FAR: &str = "\0ns:";

/// namespace id の中のパス path (先頭 / なし) に印をつける
pub fn mark(id: u64, path: &str) -> String {
    let sep = if path.is_empty() || path.starts_with('/') { "" } else { "/" };
    alloc::format!("{}{}{}{}", FAR, id, sep, path)
}

/// 印のついたパスなら、(namespace の番号, その中のパス (先頭 / なし))
pub fn split(path: &str) -> Option<(u64, &str)> {
    let r = path.strip_prefix(FAR)?;
    let (id, rest) = r.split_once('/').unwrap_or((r, ""));
    Some((id.parse().ok()?, rest))
}

/// namespace holder の人が持っている文字 path の、(ほんとうの namespace, その中のパス)
pub fn whose(holder: u64, path: &str) -> (u64, &str) {
    split(path).unwrap_or((holder, path))
}

/// 印のところ ("\0ns:5" か "\0mnt:5") と、そのあとのパス (先頭 / なし)。印がなければ ("", path)
pub fn head(path: &str) -> (&str, &str) {
    if !path.starts_with('\0') {
        return ("", path);
    }
    path.split_once('/').unwrap_or((path, ""))
}

/// 人に見せるときの文字 (Linux の d_path: その namespace の根、はなれたマウントなら、そのマウントの根からのパス。先頭 / なし)
pub fn plain(path: &str) -> &str {
    head(path).1
}

/// namespace holder の人が持っている文字 path を、いまのプロセスの文字に: 同じ namespace なら印なし、ちがえば印つき
pub fn here(holder: u64, path: &str) -> Cow<'_, str> {
    let me = crate::proc::mnt_id();
    match split(path) {
        Some((id, p)) if id == me => Cow::Borrowed(p),
        None if holder != me && !path.starts_with('\0') => Cow::Owned(mark(holder, path.trim_start_matches('/'))),
        _ => Cow::Borrowed(path),
    }
}

/// どの namespace のものか
#[derive(Clone)]
enum At {
    /// はじめの namespace
    Init,
    Ns(Arc<Home>),
    /// マウントの表にいないもの (nsfs の口、memfd: パスは名前だけ)
    Nowhere,
}

/// 開いたもののパスと、その namespace。パスを使う人は、いまのプロセスから見た文字 (here) か、その namespace の中での文字 (text) を選ぶ
#[derive(Clone)]
pub struct Spot {
    path: String,
    at: At,
}

impl Spot {
    /// いまのプロセスの文字 path (たどったあと。印つきでも) のもの
    pub fn new(path: String) -> Spot {
        if let Some((id, p)) = split(&path) {
            // 名札がもうなければ (だれも持っていないのに namespace がなくなった)、いちばんきびしい印で見る (vfs::Seat)
            let at = if id == crate::ns::INIT_MNT { At::Init } else { At::Ns(Home::find(id).unwrap_or_else(|| gone(id))) };
            return Spot { path: p.into(), at };
        }
        Spot { path, at: crate::proc::mnt_home().map_or(At::Init, At::Ns) }
    }

    /// マウントの表にいないもの
    pub fn nowhere(name: String) -> Spot {
        Spot { path: name, at: At::Nowhere }
    }

    /// マウントの表にいないものとして
    pub fn detach(&mut self) {
        self.at = At::Nowhere;
    }

    // [lockless]
    pub fn ns(&self) -> Option<u64> {
        match &self.at {
            At::Init => Some(crate::ns::INIT_MNT),
            At::Ns(h) => Some(h.id),
            At::Nowhere => None,
        }
    }

    /// その namespace の中での文字
    // [lockless]
    pub fn text(&self) -> &str {
        &self.path
    }

    /// いまのプロセスから見た文字 (ほかの namespace のものなら印つき)
    pub fn here(&self) -> Cow<'_, str> {
        match self.ns() {
            Some(id) => here(id, &self.path),
            None => Cow::Borrowed(&self.path),
        }
    }

    /// 名前が変わった (その namespace の中での文字で)
    pub fn rename(&mut self, path: String) {
        self.path = path;
    }
}

impl From<String> for Spot {
    fn from(path: String) -> Spot {
        Spot::new(path)
    }
}

/// だれも持っていない namespace の名札 (マウントの印はわからない)
fn gone(id: u64) -> Arc<Home> {
    let h = Home::new(id);
    *h.tomb.lock() = Some(Arc::new([]));
    h
}

/// 印つきの文字 (cwd、根) の namespace の名札: 文字といっしょに持って、印をのこす
pub fn keep(path: &str) -> Option<Arc<Home>> {
    split(path).and_then(|(id, _)| Home::find(id))
}
