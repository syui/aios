// NTFS を読むだけ (mount -t ntfs3。名前、印、見え方は Linux の fs/ntfs3 にそろえる)。Windows のディスクや USB のメモリの中を見る
//
// 書く道はどこにもない: 装置は Disk::read だけで、変える操作はみな EROFS。書けるようにとたのまれても、読むだけでマウントする
// (Linux の squashfs と同じ)。だから中身は変わらず、覚えたものが古くなることもない: パスの覚え (vfs.rs) と、大きなロックなしの
// stat の表 (statc.rs) にも入れる。
//
// パスの覚えは、ファイル (NtfsNode) を長く持つ。なので NtfsNode は属性だけで、大きくなるもの (装置のかたまり、レコードと名前の木、
// 場所の並び、ほどいた中身) は、大きさに上限のある覚え (Recent) に置く。
//
// ファイルは MFT (表) の 1 つのレコードで、属性がならぶ: 日時 (STD)、名前 (NAME)、中身 (DATA)、ディレクトリの名前の木
// (ROOT、ALLOC、BITMAP の $I30)、リンクなど (REPARSE)。レコードに入らないものは、続きのレコードを一覧 (LIST) で指す。
// 小さい中身はレコードの中に、大きいものは場所の並び (Run) に。すきま (場所のない Run) と、書いたところ (valid) より先は 0。
// 圧縮は LZNT1 (フォルダの「内容を圧縮する」)。
// 読めないもの (EOPNOTSUPP): 暗号 (EFS)、compact /exe のもの (WOF)、重複除去。名前つきの中身 (ADS) は見せない。
//
// ディスクの中身は信じない: 長さ、番号、場所は、みな範囲を見てから使う (test/badntfs.py)。
//
// 装置を待つあいだ眠る (sleeps)。RefCell は眠るところをまたいで借りない。同じところをほかの人が読んでいれば、待って
// それを使う (Disk::chunk)。
use crate::block::{self, Part, SECTOR};
use crate::cell::RefCell;
use crate::file::{FileOps, Kind};
use crate::heap;
use crate::vfs::*;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::rc::{Rc, Weak};
use alloc::string::String;
use alloc::vec::Vec;
use core::any::Any;
use core::cell::Cell;
use core::cmp::Ordering;

const EINTR: i64 = 4;
const EROFS: i64 = 30;
const ESTALE: i64 = 116;
/// Linux の ntfs3 の s_magic ("ntfs")
const NTFS_SB_MAGIC: u64 = 0x7366_746e;

/// 属性の種類
const STD: u32 = 0x10;
const LIST: u32 = 0x20;
const NAME: u32 = 0x30;
const VOLUME: u32 = 0x70;
const DATA: u32 = 0x80;
const ROOT: u32 = 0x90;
const ALLOC: u32 = 0xa0;
const BITMAP: u32 = 0xb0;
const REPARSE: u32 = 0xc0;
/// ディレクトリの名前の木の名前 ($I30)
const I30: &[u16] = &[0x24, 0x49, 0x33, 0x30];

/// 決まった場所のレコード
const REC_MFT: u64 = 0;
const REC_VOLUME: u64 = 3;
const REC_ROOT: u64 = 5;
const REC_BITMAP: u64 = 6;
const REC_UPCASE: u64 = 10;
/// ここより前は、ファイルシステムのもの (見せない)
const REC_FREE: u64 = 16;
/// レコードの番号 (上の 16 ビットは、使いまわした回数)
const REF: u64 = (1 << 48) - 1;

/// ファイルの印 (Windows の FILE_ATTRIBUTE_*)
const FA_READONLY: u32 = 1;
const FA_HIDDEN: u32 = 2;
/// 中身の印
const COMPRESSED: u16 = 0x00ff;
const ENCRYPTED: u16 = 0x4000;
const SPARSE: u16 = 0x8000;
/// 短い名前 (8.3) だけのもの
const NAME_DOS: u8 = 2;

/// REPARSE の札
const TAG_JUNCTION: u32 = 0xa000_0003;
const TAG_SYMLINK: u32 = 0xa000_000c;
const TAG_WSL_LINK: u32 = 0xa000_001d;
const TAG_WOF: u32 = 0x8000_0017;
const TAG_DEDUP: u32 = 0x8000_0013;
/// ほかの名前を指すもの (IsReparseTagNameSurrogate)
const TAG_SURROGATE: u32 = 0x2000_0000;

/// 装置を読むひとかたまり
const CHUNK: usize = 64 * 1024;
/// 1 度に読むかたまりの数の上限と、続けて読まれているときに先まで読む長さ
const RUN_MAX: u64 = 8;
const AHEAD: u64 = (RUN_MAX - 1) * CHUNK as u64;
/// 覚えの大きさ (バイト: 下と上。あいだは RAM の 64 分の 1): 装置のかたまり、レコードと名前の木、開いたものの場所の並び、ほどいた中身
const KEEP_CHUNKS: (usize, usize) = (16 * CHUNK, 128 << 20);
const KEEP_PARTS: (usize, usize) = (1 << 20, 512 << 20);
const KEEP_OPEN: (usize, usize) = (1 << 20, 64 << 20);
const KEEP_PLAIN: (usize, usize) = (1 << 20, 8 << 20);
/// 属性の一覧の大きさの上限 (Windows は 256 KiB まで)
const LIST_MAX: u64 = 1 << 20;
/// 1 つのファイルの場所の並びの数の上限
const RUNS_MAX: usize = 1 << 22;
/// 名前の木の深さの上限 (こわれた木の輪で回りつづけない)
const DEPTH_MAX: usize = 32;

/// b の o から N バイト。はみ出すなら 0 (範囲を見るのは、値を使うほう)
fn get<const N: usize>(b: &[u8], o: usize) -> [u8; N] {
    b.get(o..).and_then(|b| b.first_chunk::<N>()).copied().unwrap_or([0; N])
}

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes(get(b, o))
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(get(b, o))
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(get(b, o))
}

/// 長い仕事のとちゅうで: CPU をゆずる。もう終わらされる人なら、やめる
fn rest() -> Result<(), i64> {
    crate::proc::give_way();
    let me = crate::proc::current();
    if me.killed || crate::signal::fatal_pending(me) { Err(-EINTR) } else { Ok(()) }
}

/// UTF-16 (little endian) の並び
fn units(b: &[u8]) -> impl Iterator<Item = u16> + '_ {
    b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]]))
}

/// UTF-16 を UTF-8 に。組にならないサロゲートは捨てる (Linux の utf16s_to_utf8s)
fn text(b: &[u8]) -> String {
    char::decode_utf16(units(b)).filter_map(|c| c.ok()).collect()
}

/// NTFS の日時 (1601 年からの 100 ns) を、1970 年からの ns に
fn time_ns(t: u64) -> u64 {
    t.saturating_sub(116_444_736_000_000_000).saturating_mul(100)
}

// ---- 覚え ----

/// 近ごろ使ったもの。大きさの合計が上限をこえたら、使っていないものから捨てる
struct Recent<K, V> {
    /// 鍵 → 中身と、その大きさと、使った順の番号
    all: BTreeMap<K, (V, usize, u64)>,
    /// 使った順の番号 → 鍵
    order: BTreeMap<u64, K>,
    clock: u64,
    bytes: usize,
    /// メモリが足りないときと、ふだんの上限
    min: usize,
    max: usize,
}

impl<K: Copy + Ord, V: Clone> Recent<K, V> {
    fn new((min, max): (usize, usize)) -> Recent<K, V> {
        let max = (crate::kalloc::managed() * crate::memlayout::PGSIZE / 64).clamp(min, max);
        Recent { all: BTreeMap::new(), order: BTreeMap::new(), clock: 0, bytes: 0, min, max }
    }

    /// 覚えていれば、いちばん新しくして渡す
    fn touch(&mut self, k: &K) -> Option<V> {
        let (v, _, at) = self.all.get_mut(k)?;
        self.clock += 1;
        self.order.remove(at);
        *at = self.clock;
        self.order.insert(self.clock, *k);
        Some(v.clone())
    }

    /// size は中身の大きさ (いま入れたものは、上限より大きくても残す)
    fn put(&mut self, k: K, v: V, size: usize) {
        // 鍵と、2 つの木の分も
        let size = size + 128;
        // みなで使う覚えなので、読んだ人のものとは数えない
        let _c = heap::common();
        self.clock += 1;
        if let Some((_, old, at)) = self.all.insert(k, (v, size, self.clock)) {
            self.order.remove(&at);
            self.bytes -= old;
        }
        self.order.insert(self.clock, k);
        self.bytes += size;
        // メモリが足りなければ、入れるたびに 64 分の 1 ずつへらす (1 度にみな捨てると、そのあいだほかの人が待つ)
        let max = if heap::crowded() { (self.bytes - self.bytes / 64).clamp(self.min, self.max) } else { self.max };
        while self.bytes > max && self.all.len() > 1 && self.drop_old() {}
    }

    /// いちばん使っていないものを捨てる。何もなければ false
    fn drop_old(&mut self) -> bool {
        let Some((_, k)) = self.order.pop_first() else { return false };
        self.bytes -= self.all.remove(&k).map_or(0, |(_, size, _)| size);
        true
    }
}

/// みなで使う覚えに入れる写し
fn copy(b: &[u8]) -> Result<Rc<Vec<u8>>, i64> {
    let _c = heap::common();
    let mut v = heap::try_vec(b.len(), false)?;
    v.copy_from_slice(b);
    Ok(Rc::new(v))
}

// ---- 装置 ----

enum Src {
    /// 区画。マウントしているあいだディスクをつかむ (外した USB のディスクは、umount まで放さない)
    Part(Part, #[allow(dead_code)] block::DiskRef),
    /// ほかのブロック装置 (loop) を開いた口
    Node(Rc<dyn FileOps>),
}

/// もとの装置。CHUNK ずつ読んで、近ごろのものを覚える
struct Disk {
    src: Src,
    /// 大きさ (バイト)
    len: u64,
    /// かたまりの番号 → 中身
    chunks: RefCell<Recent<u64, Rc<Vec<u8>>>>,
    /// だれかが読んでいるもの
    busy: RefCell<BTreeSet<u64>>,
}

impl Disk {
    fn new(src: Src) -> Disk {
        let len = match &src {
            Src::Part(p, _) => p.len * SECTOR as u64,
            Src::Node(o) => o.size().unwrap_or(0).max(0) as u64 / SECTOR as u64 * SECTOR as u64,
        };
        Disk { src, len, chunks: RefCell::new(Recent::new(KEEP_CHUNKS)), busy: RefCell::new(BTreeSet::new()) }
    }

    fn chan(&self) -> usize {
        &raw const *self as usize
    }

    /// 装置の pos から (セクタの境から、セクタの大きさの倍数)。眠る
    fn raw(&self, pos: u64, buf: &mut [u8]) -> Result<(), i64> {
        match &self.src {
            Src::Part(p, _) => block::read_sleep(p, pos / SECTOR as u64, buf),
            // 短いのは、装置の終わりをまたいだ
            Src::Node(o) => o.read_at(pos as usize, buf).and_then(|n| if n == buf.len() { Ok(()) } else { Err(-EIO) }),
        }
    }

    /// c から n こ読んで覚える。答えは c のもの
    fn fetch(&self, c: u64, n: u64) -> Result<Rc<Vec<u8>>, i64> {
        let pos = c * CHUNK as u64;
        let len = (n * CHUNK as u64).min(self.len - pos) as usize;
        let mut b = {
            let _c = heap::common();
            heap::try_vec(len, false)?
        };
        self.raw(pos, &mut b)?;
        let keep = |c, v: &Rc<Vec<u8>>| self.chunks.borrow_mut().put(c, v.clone(), v.len());
        if n == 1 {
            let _c = heap::common();
            let v = Rc::new(b);
            keep(c, &v);
            return Ok(v);
        }
        let mut first = None;
        for (i, part) in b.chunks(CHUNK).enumerate() {
            let v = copy(part)?;
            keep(c + i as u64, &v);
            first.get_or_insert(v);
        }
        first.ok_or(-EIO)
    }

    /// かたまり c。覚えていなければ読む: 続きも want こまで (覚えているか、だれかが読んでいるものの前まで)
    fn chunk(&self, c: u64, want: u64) -> Result<Rc<Vec<u8>>, i64> {
        crate::cell::may_sleep("may read an NTFS disk");
        let n = loop {
            {
                let (mut k, mut busy) = (self.chunks.borrow_mut(), self.busy.borrow_mut());
                if let Some(v) = k.touch(&c) {
                    return Ok(v);
                }
                if !busy.contains(&c) {
                    let end = self.len.div_ceil(CHUNK as u64).min(c.saturating_add(want.clamp(1, RUN_MAX)));
                    let mut n = 1;
                    while c + n < end && !k.all.contains_key(&(c + n)) && !busy.contains(&(c + n)) {
                        n += 1;
                    }
                    let _c = heap::common();
                    busy.extend(c..c + n);
                    break n;
                }
            }
            crate::proc::sleep_io(self.chan());
        };
        // 続きが読めないだけなら、いるところだけ
        let r = self.fetch(c, n).or_else(|e| if n > 1 { self.fetch(c, 1) } else { Err(e) });
        self.busy.borrow_mut().retain(|b| !(c..c + n).contains(b));
        crate::proc::wakeup(self.chan());
        r
    }

    /// pos から読む。ahead は、つづきも読まれそうなバイト数。装置の外なら EIO
    fn read(&self, mut pos: u64, buf: &mut [u8], ahead: u64) -> Result<(), i64> {
        let end = pos.checked_add(buf.len() as u64).filter(|&e| e <= self.len).ok_or(-EIO)?;
        let last = end.saturating_add(ahead).div_ceil(CHUNK as u64);
        let mut at = 0;
        while at < buf.len() {
            let (c, o) = (pos / CHUNK as u64, (pos % CHUNK as u64) as usize);
            let v = self.chunk(c, last - c)?;
            let n = v.len().saturating_sub(o).min(buf.len() - at);
            if n == 0 {
                return Err(-EIO);
            }
            buf[at..at + n].copy_from_slice(&v[o..o + n]);
            at += n;
            pos += n as u64;
        }
        Ok(())
    }
}

// ---- レコードと属性 ----

/// レコード (FILE) と木のかたまり (INDX) の、512 バイトごとの終わりの 2 バイトをもどす。書いている途中で切れたものは EIO
fn fixup(b: &mut [u8], magic: &[u8; 4]) -> Result<(), i64> {
    let (at, n) = (u16_at(b, 4) as usize, u16_at(b, 6) as usize);
    if get::<4>(b, 0) != *magic || at % 2 != 0 || n < 2 || (n - 1) * SECTOR != b.len() || at + n * 2 > SECTOR - 2 {
        return Err(-EIO);
    }
    let mark: [u8; 2] = get(b, at);
    for i in 1..n {
        let end = i * SECTOR - 2;
        if get::<2>(b, end) != mark {
            return Err(-EIO);
        }
        let v: [u8; 2] = get(b, at + i * 2);
        b[end..end + 2].copy_from_slice(&v);
    }
    Ok(())
}

/// MFT のレコード 1 つ (使っているところまで)
struct Rec {
    no: u64,
    b: Rc<Vec<u8>>,
}

impl Rec {
    /// 続きのレコードなら、もとのレコードの番号 (もとのものなら 0)
    fn base(&self) -> u64 {
        u64_at(&self.b, 32) & REF
    }

    fn seq(&self) -> u16 {
        u16_at(&self.b, 16)
    }

    /// (使っているか、ディレクトリか)
    fn flags(&self) -> (bool, bool) {
        let f = u16_at(&self.b, 22);
        (f & 1 != 0, f & 2 != 0)
    }

    fn attrs(&self) -> impl Iterator<Item = Attr<'_>> {
        let end = (u32_at(&self.b, 24) as usize).min(self.b.len());
        let mut o = u16_at(&self.b, 20) as usize;
        core::iter::from_fn(move || {
            let a = self.b.get(o..end)?;
            let size = u32_at(a, 4) as usize;
            if u32_at(a, 0) == u32::MAX || size < 24 {
                return None;
            }
            o += size;
            a.get(..size).map(Attr)
        })
    }
}

/// 属性 1 つ (頭から終わりまで)
#[derive(Clone, Copy)]
struct Attr<'a>(&'a [u8]);

impl<'a> Attr<'a> {
    /// 種類が ty で、名前が name か
    fn is(&self, ty: u32, name: &[u16]) -> bool {
        let (n, o) = (self.0[9] as usize, u16_at(self.0, 10) as usize);
        u32_at(self.0, 0) == ty && n == name.len() && (n == 0 || self.0.get(o..o + n * 2).is_some_and(|b| units(b).eq(name.iter().copied())))
    }

    /// 中身が外 (場所の並び) にあるか
    fn outside(&self) -> bool {
        self.0[8] != 0
    }

    fn flags(&self) -> u16 {
        u16_at(self.0, 12)
    }

    fn id(&self) -> u16 {
        u16_at(self.0, 14)
    }

    /// レコードの中の中身
    fn value(&self) -> Result<&'a [u8], i64> {
        let (n, o) = (u32_at(self.0, 16) as usize, u16_at(self.0, 20) as usize);
        if self.outside() {
            return Err(-EIO);
        }
        self.0.get(o..).and_then(|b| b.get(..n)).ok_or(-EIO)
    }

    /// 大きさ (バイト): (中身、ディスクにとってある分)
    fn sizes(&self) -> (u64, u64) {
        if !self.outside() {
            let n = u32_at(self.0, 16) as u64;
            return (n, n);
        }
        (u64_at(self.0, 48), u64_at(self.0, if self.flags() & (COMPRESSED | SPARSE) != 0 { 64 } else { 40 }))
    }
}

/// 続いた場所: ファイルの中の vcn クラスタめから len クラスタが、ディスクの lcn から。None はすきま (0)
struct Run {
    vcn: u64,
    lcn: Option<u64>,
    len: u64,
}

/// 場所の並び b (vcn の from から to まで) を runs に足す。clusters はディスクのクラスタの数
fn unpack_runs(b: &[u8], from: u64, to: u64, clusters: u64, runs: &mut Vec<Run>) -> Result<(), i64> {
    let num = |b: &[u8]| b.iter().rev().fold(0u64, |v, &x| v << 8 | x as u64);
    let (mut i, mut vcn, mut lcn) = (0, from, 0i64);
    while let Some(&h) = b.get(i).filter(|&&h| h != 0) {
        let (n, m) = ((h & 15) as usize, (h >> 4) as usize);
        if n == 0 || n > 8 || m > 8 {
            return Err(-EIO);
        }
        let len = num(b.get(i + 1..i + 1 + n).ok_or(-EIO)?);
        let off = b.get(i + 1 + n..i + 1 + n + m).ok_or(-EIO)?;
        i += 1 + n + m;
        if len == 0 || len > to - vcn {
            return Err(-EIO);
        }
        let at = if m == 0 {
            None
        } else {
            // 前の場所からの差 (符号つき)
            let d = (num(off) << (64 - 8 * m)) as i64 >> (64 - 8 * m);
            lcn = lcn.checked_add(d).filter(|&l| l >= 0 && (l as u64) < clusters && len <= clusters - l as u64).ok_or(-EIO)?;
            Some(lcn as u64)
        };
        // 前のものに続くなら、のばす
        if let Some(r) = runs.last_mut()
            && r.lcn.map(|l| l + r.len) == at
        {
            r.len += len;
        } else if runs.len() < RUNS_MAX {
            heap::room_in(runs, 1)?;
            runs.push(Run { vcn, lcn: at, len });
        } else {
            return Err(-EIO);
        }
        vcn += len;
    }
    if vcn == to { Ok(()) } else { Err(-EIO) }
}

enum Body {
    /// レコードの中にあった
    Here(Vec<u8>),
    Runs(Vec<Run>),
}

/// 属性の中身を読む口
struct Stream {
    size: u64,
    /// 書いたところ。先は 0
    valid: u64,
    flags: u16,
    /// 圧縮のひとまとまりのクラスタの数 (0 は圧縮でない)
    unit: u64,
    body: Body,
    /// レコードの番号と属性の種類 (ほどいた中身の覚えの鍵: NtfsFs::plain)
    of: (u64, u32),
    /// 前に読んだ終わり (続けて読まれているか)
    next: Cell<u64>,
}

impl Stream {
    fn new(size: u64, valid: u64, flags: u16, unit: u64, body: Body) -> Stream {
        Stream { size, valid, flags, unit, body, of: (0, 0), next: Cell::new(u64::MAX) }
    }

    /// 覚えるときの大きさ
    fn cost(&self) -> usize {
        size_of::<Stream>()
            + match &self.body {
                Body::Here(v) => v.capacity(),
                Body::Runs(r) => r.capacity() * size_of::<Run>(),
            }
    }
}

/// 1 つのファイルのレコード (もとのものと、続き)
struct Recs<'a> {
    fs: &'a NtfsFs,
    base: Rec,
    /// 属性の一覧。空なら、みな base にある
    list: Vec<u8>,
    /// さいごに読んだ続き
    more: Option<Rec>,
}

impl<'a> Recs<'a> {
    fn new(fs: &'a NtfsFs, base: Rec) -> Result<Recs<'a>, i64> {
        let mut r = Recs { fs, base, list: Vec::new(), more: None };
        // 一覧そのものは、いつも base に
        let list = r.stream(LIST, &[])?;
        if let Some(s) = list {
            if s.size > LIST_MAX {
                return Err(-EIO);
            }
            let mut b = heap::try_vec(s.size as usize, true)?;
            fs.read(&s, 0, &mut b)?;
            r.list = b;
        }
        Ok(r)
    }

    /// 種類が ty で名前が name の属性を、みな f に (分かれているものは、vcn の順に)
    fn each(&mut self, ty: u32, name: &[u16], f: &mut dyn FnMut(Attr) -> Result<(), i64>) -> Result<(), i64> {
        if self.list.is_empty() {
            return self.base.attrs().filter(|a| a.is(ty, name)).try_for_each(f);
        }
        let (mut o, mut seen) = (0, 0);
        while let Some(e) = self.list.get(o..).filter(|e| e.len() >= 26) {
            let size = u16_at(e, 4) as usize;
            let e = e.get(..size).filter(|e| e.len() >= 26).ok_or(-EIO)?;
            o += size;
            let (n, at) = (e[6] as usize, e[7] as usize);
            if u32_at(e, 0) != ty || n != name.len() || n != 0 && !e.get(at..at + n * 2).is_some_and(|b| units(b).eq(name.iter().copied())) {
                continue;
            }
            seen += 1;
            if seen % 64 == 0 {
                rest()?;
            }
            let (no, id) = (u64_at(e, 16) & REF, u16_at(e, 24));
            if no != self.base.no && self.more.as_ref().is_none_or(|r| r.no != no) {
                let r = self.fs.record(no)?;
                if !r.flags().0 || r.base() != self.base.no {
                    return Err(-EIO);
                }
                self.more = Some(r);
            }
            let r = if no == self.base.no { &self.base } else { self.more.as_ref().ok_or(-EIO)? };
            f(r.attrs().find(|a| a.id() == id && a.is(ty, name)).ok_or(-EIO)?)?;
        }
        Ok(())
    }

    /// 属性の中身を読む口。なければ None
    fn stream(&mut self, ty: u32, name: &[u16]) -> Result<Option<Stream>, i64> {
        let (csize, clusters) = (self.fs.csize, self.fs.clusters);
        let mut s: Option<Stream> = None;
        let mut next = 0;
        self.each(ty, name, &mut |a| {
            if !a.outside() {
                // レコードの中のものは、分かれない
                if s.is_some() {
                    return Err(-EIO);
                }
                let v = a.value()?;
                let mut b = heap::try_vec(v.len(), false)?;
                b.copy_from_slice(v);
                s = Some(Stream::new(v.len() as u64, v.len() as u64, a.flags(), 0, Body::Here(b)));
                return Ok(());
            }
            // 終わりは、空なら -1
            let (from, to) = (u64_at(a.0, 16), u64_at(a.0, 24).wrapping_add(1));
            if from != next || to < from || to > i64::MAX as u64 / csize {
                return Err(-EIO);
            }
            let st = match &mut s {
                Some(st) => st,
                None => {
                    let (size, valid, unit) = (u64_at(a.0, 48), u64_at(a.0, 56), a.0.get(34).copied().unwrap_or(0));
                    if size > i64::MAX as u64 || a.0.len() < 64 {
                        return Err(-EIO);
                    }
                    let unit = if a.flags() & COMPRESSED != 0 && unit != 0 { 1u64.checked_shl(unit as u32).unwrap_or(u64::MAX) } else { 0 };
                    s.insert(Stream::new(size, valid.min(size), a.flags(), unit, Body::Runs(Vec::new())))
                }
            };
            let Body::Runs(runs) = &mut st.body else { return Err(-EIO) };
            unpack_runs(a.0.get(u16_at(a.0, 32) as usize..).ok_or(-EIO)?, from, to, clusters, runs)?;
            next = to;
            Ok(())
        })?;
        if let Some(s) = &mut s {
            s.of = (self.base.no, ty);
        }
        Ok(s)
    }

    /// 1 つだけの、レコードの中の属性の写し
    fn value(&mut self, ty: u32, name: &[u16]) -> Result<Option<Vec<u8>>, i64> {
        let mut v = None;
        self.each(ty, name, &mut |a| {
            v = Some(a.value()?.to_vec());
            Ok(())
        })?;
        Ok(v)
    }
}

// ---- 圧縮 (LZNT1) ----

/// ひとまとまり z を out に。4096 バイトずつに、長さと、圧縮かの 2 バイトの頭がつく。足りないところは 0 のまま
fn lznt1(z: &[u8], out: &mut [u8]) -> Result<(), i64> {
    let mut i = 0;
    for o in out.chunks_mut(4096) {
        let h = u16_at(z, i);
        if h == 0 {
            break;
        }
        let n = (h & 0xfff) as usize + 1;
        let b = z.get(i + 2..i + 2 + n).ok_or(-EIO)?;
        i += 2 + n;
        if h & 0x8000 != 0 {
            unpack(b, o)?;
        } else {
            let n = n.min(o.len());
            o[..n].copy_from_slice(&b[..n]);
        }
    }
    Ok(())
}

/// 8 つごとに印の 1 バイト: 0 ならそのままの 1 バイト、1 なら前にもどって写す (もどる数と長さの 2 バイト。分けめは、いまの位置で動く)
fn unpack(b: &[u8], o: &mut [u8]) -> Result<(), i64> {
    let (mut i, mut w) = (0, 0);
    while let Some(&marks) = b.get(i) {
        i += 1;
        for k in 0..8 {
            if i >= b.len() || w >= o.len() {
                break;
            }
            if marks >> k & 1 == 0 {
                o[w] = b[i];
                (i, w) = (i + 1, w + 1);
                continue;
            }
            if w == 0 || i + 2 > b.len() {
                return Err(-EIO);
            }
            let t = u16_at(b, i) as usize;
            i += 2;
            let mut bits = 12;
            let mut p = w - 1;
            while p >= 16 {
                (p, bits) = (p >> 1, bits - 1);
            }
            let (back, len) = ((t >> bits) + 1, (t & ((1 << bits) - 1)) + 3);
            if back > w {
                return Err(-EIO);
            }
            for _ in 0..len.min(o.len() - w) {
                o[w] = o[w - back];
                w += 1;
            }
        }
        if w >= o.len() {
            break;
        }
    }
    Ok(())
}

// ---- ディレクトリ ----

/// 名前の木: 根はレコードの中、のこりはかたまり (INDX) の並びと、使っているものの印
struct Dir {
    /// ディレクトリのレコードの番号
    no: u64,
    root: Vec<u8>,
    alloc: Option<Stream>,
    used: Option<Stream>,
    /// かたまりの大きさと、番号の 1 つ分 (バイト)
    block: usize,
    unit: u64,
}

/// 開いたもの: ファイルの中身を読む口か、ディレクトリの木
#[derive(Clone)]
enum Open {
    File(Rc<Stream>),
    Dir(Rc<Dir>),
}

/// 木の 1 つの名前
struct Entry<'a>(&'a [u8]);

impl<'a> Entry<'a> {
    fn last(&self) -> bool {
        u16_at(self.0, 12) & 2 != 0
    }

    /// 下のかたまりの番号
    fn down(&self) -> Option<u64> {
        (u16_at(self.0, 12) & 1 != 0 && self.0.len() >= 24).then(|| u64_at(self.0, self.0.len() - 8))
    }

    /// 名前の属性と、その中の名前 (UTF-16)
    fn key(&self) -> Result<(&'a [u8], &'a [u8]), i64> {
        let k = self.0.get(16..).and_then(|k| k.get(..u16_at(self.0, 10) as usize)).filter(|k| k.len() >= 66).ok_or(-EIO)?;
        Ok((k, k.get(66..66 + k[64] as usize * 2).ok_or(-EIO)?))
    }
}

/// 頭 (INDEX_HDR) から、終わりの印まで
fn entries(h: &[u8]) -> impl Iterator<Item = Result<Entry<'_>, i64>> {
    let (mut o, end) = (u32_at(h, 0) as usize, u32_at(h, 4) as usize);
    let mut done = false;
    core::iter::from_fn(move || {
        if done {
            return None;
        }
        let e = h.get(o..end).and_then(|b| b.get(..u16_at(b, 8) as usize)).filter(|e| e.len() >= 16).map(Entry);
        done = e.as_ref().is_none_or(|e| e.last());
        o += e.as_ref().map_or(0, |e| e.0.len());
        Some(e.ok_or(-EIO))
    })
}

// ---- ファイルシステム ----

/// マウントの印 (Linux の ntfs_mount_options のうち、読むのにかかわるもの)
struct Opts {
    uid: u32,
    gid: u32,
    fmask: u32,
    dmask: u32,
    /// fmask と dmask を言われたか (/proc/mounts に出す)
    said: (bool, bool),
    nohidden: bool,
    showmeta: bool,
    nocase: bool,
}

impl Opts {
    /// 知らないものは EINVAL。書くときのもの (discard、prealloc など) は、Linux で通るので、見ずに通す
    fn parse(data: &str) -> Result<Opts, i64> {
        let inval = crate::why::inval;
        let c = crate::cred::current();
        let umask = crate::sysfile::umask() & 0o777;
        let mut o = Opts { uid: c.uid, gid: c.gid, fmask: umask, dmask: umask, said: (false, false), nohidden: false, showmeta: false, nocase: false };
        for opt in data.split(',').filter(|o| !o.is_empty()) {
            let (k, v) = opt.split_once('=').map_or((opt, None), |(k, v)| (k, Some(v)));
            let num = |radix| v.and_then(|v| u32::from_str_radix(v, radix).ok()).ok_or_else(inval);
            match k {
                "uid" => o.uid = crate::ns::take_uid(num(10)?)?,
                "gid" => o.gid = crate::ns::take_gid(num(10)?)?,
                "umask" => {
                    o.fmask = num(8)? & 0o777;
                    (o.dmask, o.said) = (o.fmask, (true, true));
                }
                "fmask" => (o.fmask, o.said.0) = (num(8)? & 0o777, true),
                "dmask" => (o.dmask, o.said.1) = (num(8)? & 0o777, true),
                "iocharset" if v == Some("utf8") => {}
                "nohidden" if v.is_none() => o.nohidden = true,
                "showmeta" if v.is_none() => o.showmeta = true,
                "nocase" if v.is_none() => o.nocase = true,
                "discard" | "force" | "sparse" | "prealloc" | "noprealloc" | "windows_names" | "hide_dot_files" | "sys_immutable" | "noacl" if v.is_none() => {}
                _ => return Err(inval()),
            }
        }
        Ok(o)
    }

    /// /proc/mounts の印 (Linux の ntfs_show_options)
    fn show(&self) -> String {
        let mut s = alloc::format!(",uid={},gid={}", self.uid, self.gid);
        if self.said.1 {
            s += &alloc::format!(",dmask={:04o}", self.dmask);
        }
        if self.said.0 {
            s += &alloc::format!(",fmask={:04o}", self.fmask);
        }
        for (on, name) in [(self.nohidden, ",nohidden"), (self.showmeta, ",showmeta"), (true, ",iocharset=utf8"), (self.nocase, ",nocase")] {
            if on {
                s += name;
            }
        }
        s
    }
}

pub struct NtfsFs {
    id: usize,
    disk: Disk,
    opt: Opts,
    /// クラスタの大きさ (バイト) と数
    csize: u64,
    clusters: u64,
    /// レコードの大きさ
    rec: usize,
    serial: u64,
    mft: RefCell<Rc<Stream>>,
    /// 大文字にする表 (名前の順は、大文字にしてくらべる)
    upcase: RefCell<Rc<Vec<u8>>>,
    /// 使っているファイル (レコードの番号から)
    nodes: RefCell<BTreeMap<u64, Weak<NtfsNode>>>,
    /// 読んでもどした (fixup) レコード (番号, None) と、名前の木のかたまり (ディレクトリの番号, Some(vcn))。装置のかたまりの中に
    /// ばらばらにあるので、使うところだけ: 大きな木をたどりなおすと、かたまりの覚えには入りきらず、いつも装置から読みなおしていた
    parts: RefCell<Recent<(u64, Option<u64>), Rc<Vec<u8>>>>,
    /// 開いたもの (レコードの番号から)
    open: RefCell<Recent<u64, Open>>,
    /// ほどいた中身 (レコードの番号と属性の種類、何番めのまとまりか)
    plain: RefCell<Recent<((u64, u32), u64), Rc<Vec<u8>>>>,
    /// 空いているクラスタの数 (statfs ではじめて数える)
    free: Cell<Option<u64>>,
}

impl Drop for NtfsFs {
    fn drop(&mut self) {
        crate::vfs::fs_gone(self.id);
    }
}

/// マウントしているもの (同じ装置は同じものを使う。印は、はじめのもののまま: Linux の get_tree_bdev の sget)
static MOUNTED: crate::cell::Bkl<Vec<((u32, u32), Weak<NtfsFs>)>> = crate::cell::Bkl::new(Vec::new());

/// mount -t ntfs3 DEV DIR: 装置は lookup_bdev で、NTFS でなければ EINVAL、読めなければ EIO。いつも読むだけ
pub fn mount_dev(source: Option<&str>, data: &str, _ro: bool) -> Result<InodeRef, i64> {
    let opt = Opts::parse(data)?;
    let bd = crate::sysfile::lookup_bdev(source.ok_or_else(crate::why::inval)?)?;
    let find = || MOUNTED.get().iter().find(|(d, _)| *d == bd).and_then(|(_, w)| w.upgrade());
    if crate::vfs::still_mounted(&|| find().map(|fs| fs.id))? {
        return Ok(find().ok_or(-16)?.node(REC_ROOT, None)?);
    }
    MOUNTED.get().retain(|(_, w)| w.strong_count() > 0);
    let src = match block::part_of_dev(bd.0, bd.1) {
        Some(p) => Src::Part(p, block::DiskRef::new(&p, true)?),
        None => {
            let Kind::Ops(o) = crate::file::open_blkdev(bd.0, bd.1, crate::file::O_EXCL)? else { return Err(-6) };
            // 512 バイトずつ読めないもの
            if o.bdev().is_some_and(|(_, lbs)| lbs as usize > SECTOR) {
                return Err(-EIO);
            }
            Src::Node(o)
        }
    };
    let fs = NtfsFs::open(Disk::new(src), opt)?;
    crate::vfs::set_fs_dev(fs.id, bd.0, bd.1);
    crate::vfs::set_fs_opts(fs.id, fs.opt.show());
    crate::vfs::set_sb_ro(fs.id, true);
    let root = fs.node(REC_ROOT, None)?;
    if !root.meta.is_dir() {
        return Err(crate::why::inval());
    }
    MOUNTED.get().push((bd, Rc::downgrade(&fs)));
    Ok(root)
}

impl NtfsFs {
    fn open(disk: Disk, opt: Opts) -> Result<Rc<NtfsFs>, i64> {
        let mut b = [0u8; SECTOR];
        disk.read(0, &mut b, 0)?;
        // Linux の ntfs_init_from_boot と同じ見かた (0x55aa はなくてもよい)
        let bad = |why: &str| {
            crate::println!("ntfs3: {}", why);
            crate::why::inval()
        };
        if b[3..11] != *b"NTFS    " {
            return Err(crate::why::inval());
        }
        let sector = u16_at(&b, 11) as u64;
        // 128 をこえるのは、2 の何乗か (符号つきで)
        let spc = if b[13] <= 0x80 { b[13] as u64 } else { 1u64.checked_shl(0u8.wrapping_sub(b[13]) as u32).unwrap_or(0) };
        if !(512..=4096).contains(&sector) || !sector.is_power_of_two() || !spc.is_power_of_two() || sector * spc > 2 << 20 {
            return Err(bad("bad cluster size"));
        }
        let csize = sector * spc;
        // 大きさは、クラスタの数か、負なら 2 の何乗か
        let size = |v: i8| if v >= 0 { v as u64 * csize } else { 1u64.checked_shl(v.unsigned_abs() as u32).unwrap_or(0) };
        let rec = size(b[64] as i8);
        if !(SECTOR as u64..=4096).contains(&rec) || !rec.is_power_of_two() {
            return Err(bad("bad record size"));
        }
        let clusters = u64_at(&b, 40).min(i64::MAX as u64 / sector) * sector / csize;
        let mft = u64_at(&b, 48);
        if clusters == 0 || mft >= clusters {
            return Err(bad("the MFT is out of the volume"));
        }
        if clusters * csize > disk.len {
            crate::println!("ntfs3: the volume ({} bytes) is larger than the device ({} bytes)", clusters * csize, disk.len);
        }
        let fs = Rc::new(NtfsFs {
            id: new_fs_id(),
            disk,
            opt,
            csize,
            clusters,
            rec: rec as usize,
            serial: u64_at(&b, 72),
            mft: RefCell::new(Rc::new(Stream::new(rec, rec, 0, 0, Body::Runs(alloc::vec![Run { vcn: 0, lcn: Some(mft), len: rec.div_ceil(csize) }])))),
            upcase: RefCell::new(Rc::new(Vec::new())),
            nodes: RefCell::new(BTreeMap::new()),
            parts: RefCell::new(Recent::new(KEEP_PARTS)),
            open: RefCell::new(Recent::new(KEEP_OPEN)),
            plain: RefCell::new(Recent::new(KEEP_PLAIN)),
            free: Cell::new(None),
        });
        // MFT の場所は、MFT の 0 番に。分かれていれば、はじめの分で続きのレコードを読む
        let base = fs.record(REC_MFT)?;
        let mut first = None;
        for a in base.attrs().filter(|a| a.is(DATA, &[]) && a.outside() && u64_at(a.0, 16) == 0) {
            let mut runs = Vec::new();
            unpack_runs(a.0.get(u16_at(a.0, 32) as usize..).ok_or(-EIO)?, 0, u64_at(a.0, 24).wrapping_add(1), clusters, &mut runs)?;
            let size = runs.last().map_or(0, |r| (r.vcn + r.len).saturating_mul(csize)).min(a.sizes().0);
            first = Some(Stream::new(size, size, 0, 0, Body::Runs(runs)));
        }
        *fs.mft.borrow_mut() = Rc::new(first.ok_or(-EIO)?);
        let all = Recs::new(&fs, base)?.stream(DATA, &[])?.ok_or(-EIO)?;
        *fs.mft.borrow_mut() = Rc::new(all);
        let up = Recs::new(&fs, fs.record(REC_UPCASE)?)?.stream(DATA, &[])?.filter(|s| s.size == 128 * 1024).ok_or(-EIO)?;
        let mut t = heap::try_vec(up.size as usize, true)?;
        fs.read(&up, 0, &mut t)?;
        *fs.upcase.borrow_mut() = Rc::new(t);
        // きれいに外していない: 記録 ($LogFile) をやりなおさずに、そのまま読む
        let vol = fs.record(REC_VOLUME)?;
        if vol.attrs().find(|a| a.is(VOLUME, &[])).and_then(|a| a.value().ok()).is_some_and(|v| u16_at(v, 10) & 1 != 0) {
            crate::println!("ntfs3: the volume was not cleanly unmounted; the last changes may be missing");
        }
        Ok(fs)
    }

    /// MFT の no 番のレコード
    fn record(&self, no: u64) -> Result<Rec, i64> {
        if let Some(b) = self.parts.borrow_mut().touch(&(no, None)) {
            return Ok(Rec { no, b });
        }
        let mft = self.mft.borrow().clone();
        let mut b = heap::try_vec(self.rec, true)?;
        let at = no.checked_mul(self.rec as u64).filter(|&a| a < mft.valid).ok_or(-EIO)?;
        if self.read(&mft, at, &mut b)? != b.len() {
            return Err(-EIO);
        }
        fixup(&mut b, b"FILE")?;
        // 頭は 48 バイト
        let used = (u32_at(&b, 24) as usize).clamp(48, b.len());
        Ok(Rec { no, b: self.part((no, None), &b[..used])? })
    }

    /// 読んだレコードか木のかたまりを、覚えて渡す
    fn part(&self, k: (u64, Option<u64>), b: &[u8]) -> Result<Rc<Vec<u8>>, i64> {
        let v = copy(b)?;
        self.parts.borrow_mut().put(k, v.clone(), v.len());
        Ok(v)
    }

    /// s の off から読む。答えは読めた数 (終わりまで)
    fn read(&self, s: &Stream, off: u64, buf: &mut [u8]) -> Result<usize, i64> {
        let n = s.size.saturating_sub(off).min(buf.len() as u64) as usize;
        let have = s.valid.saturating_sub(off).min(n as u64) as usize;
        let buf = &mut buf[..n];
        buf[have..].fill(0);
        let buf = &mut buf[..have];
        if have == 0 {
            return Ok(n);
        }
        let ahead = if s.next.replace(off + n as u64) == off { AHEAD } else { 0 };
        match &s.body {
            Body::Here(v) => buf.copy_from_slice(v.get(off as usize..off as usize + have).ok_or(-EIO)?),
            Body::Runs(r) if s.unit == 0 => self.read_runs(r, off, buf, ahead)?,
            Body::Runs(r) => {
                let unit = s.unit.checked_mul(self.csize).filter(|&u| u <= 1 << 20).ok_or(-EOPNOTSUPP)?;
                let mut at = 0;
                while at < buf.len() {
                    let pos = off + at as u64;
                    let o = (pos % unit) as usize;
                    let k = (unit as usize - o).min(buf.len() - at);
                    let v = self.unpacked(s, r, pos / unit)?;
                    buf[at..at + k].copy_from_slice(v.get(o..o + k).ok_or(-EIO)?);
                    at += k;
                }
            }
        }
        Ok(n)
    }

    fn read_runs(&self, runs: &[Run], mut off: u64, buf: &mut [u8], ahead: u64) -> Result<(), i64> {
        let mut at = 0;
        while at < buf.len() {
            let vcn = off / self.csize;
            let r = runs.get(runs.partition_point(|r| r.vcn + r.len <= vcn)).ok_or(-EIO)?;
            let o = off - r.vcn * self.csize;
            let left = r.len * self.csize - o;
            let k = left.min((buf.len() - at) as u64) as usize;
            match r.lcn {
                Some(l) => self.disk.read(l * self.csize + o, &mut buf[at..at + k], ahead.min(left - k as u64))?,
                None => buf[at..at + k].fill(0),
            }
            at += k;
            off += k as u64;
        }
        Ok(())
    }

    /// 圧縮した中身の u 番めのまとまりを、ほどいたもの: 場所がみなあればそのまま、なければ 0、途中までなら圧縮
    fn unpacked(&self, s: &Stream, runs: &[Run], u: u64) -> Result<Rc<Vec<u8>>, i64> {
        if let Some(v) = self.plain.borrow_mut().touch(&(s.of, u)) {
            return Ok(v);
        }
        let (from, unit) = (u * s.unit, (s.unit * self.csize) as usize);
        // はじめのすきままでの、クラスタの数
        let mut have = 0;
        for r in &runs[runs.partition_point(|r| r.vcn + r.len <= from)..] {
            if r.lcn.is_none() || have == s.unit {
                break;
            }
            have = (r.vcn + r.len - from).min(s.unit);
        }
        let mut out = {
            let _c = heap::common();
            heap::try_vec(unit, true)?
        };
        let at = from * self.csize;
        if have == s.unit {
            self.read_runs(runs, at, &mut out, 0)?;
        } else if have != 0 {
            let mut z = heap::try_vec((have * self.csize) as usize, true)?;
            self.read_runs(runs, at, &mut z, 0)?;
            lznt1(&z, &mut out)?;
        }
        let _c = heap::common();
        let out = Rc::new(out);
        self.plain.borrow_mut().put((s.of, u), out.clone(), unit);
        Ok(out)
    }

    /// no 番のファイル。もう使っているものなら、それを。seq は、指したときの使いまわした回数 (ちがえば、もうほかのもの)
    fn node(self: &Rc<Self>, no: u64, seq: Option<u16>) -> Result<Rc<NtfsNode>, i64> {
        let old = |fs: &Self| fs.nodes.borrow().get(&no).and_then(|w| w.upgrade());
        if let Some(n) = old(self) {
            return Ok(n);
        }
        let n = Rc::new(NtfsNode::load(self, no, seq)?);
        // 読んでいるあいだに、ほかの人が作ったかもしれない
        if let Some(o) = old(self) {
            return Ok(o);
        }
        let _c = heap::common();
        self.nodes.borrow_mut().insert(no, Rc::downgrade(&n));
        Ok(n)
    }

    /// 木の順で a と b (UTF-16 の並び) をくらべる: 大文字にして、長さ、もとの文字の順
    fn compare(&self, up: &[u8], a: &[u16], b: &[u8]) -> Ordering {
        let upper = |c: u16| u16_at(up, c as usize * 2);
        let folded = a.iter().map(|&c| upper(c)).cmp(units(b).map(upper));
        if self.opt.nocase { folded } else { folded.then_with(|| a.iter().copied().cmp(units(b))) }
    }

    /// 木の vcn 番のかたまり
    fn index(&self, d: &Dir, vcn: u64) -> Result<Rc<Vec<u8>>, i64> {
        if let Some(b) = self.parts.borrow_mut().touch(&(d.no, Some(vcn))) {
            return Ok(b);
        }
        let s = d.alloc.as_ref().ok_or(-EIO)?;
        let at = vcn.checked_mul(d.unit).ok_or(-EIO)?;
        let mut b = heap::try_vec(d.block, true)?;
        if self.read(s, at, &mut b)? != b.len() {
            return Err(-EIO);
        }
        fixup(&mut b, b"INDX")?;
        if u64_at(&b, 16) != vcn {
            return Err(-EIO);
        }
        // 名前の終わりまで (はみ出すと言うものは、ぜんぶ: entries が EIO に)
        let used = (24 + u32_at(&b, 28) as usize).min(b.len());
        self.part((d.no, Some(vcn)), &b[..used])
    }

    /// 木から名前をさがす。答えは、指すレコード
    fn find(&self, d: &Dir, name: &[u16]) -> Result<u64, i64> {
        let up = self.upcase.borrow().clone();
        let mut b: Option<Rc<Vec<u8>>> = None;
        for _ in 0..DEPTH_MAX {
            let h = b.as_ref().map_or(d.root.get(16..), |b| b.get(24..)).ok_or(-EIO)?;
            let mut down = None;
            for e in entries(h) {
                let e = e?;
                if !e.last() {
                    match self.compare(&up, name, e.key()?.1) {
                        Ordering::Equal => return Ok(u64_at(e.0, 0)),
                        Ordering::Greater => continue,
                        Ordering::Less => {}
                    }
                }
                down = e.down();
                break;
            }
            b = Some(self.index(d, down.ok_or(-ENOENT)?)?);
        }
        Err(-EIO)
    }

    /// 空いているクラスタの数 ($Bitmap の 0 の数。大きいディスクは時間がかかるので、1 度だけ)
    fn free(&self) -> Result<u64, i64> {
        crate::cell::may_sleep("may read the NTFS bitmap");
        if let Some(n) = self.free.get() {
            return Ok(n);
        }
        let s = Recs::new(self, self.record(REC_BITMAP)?)?.stream(DATA, &[])?.ok_or(-EIO)?;
        let mut b = heap::try_vec(CHUNK, true)?;
        let (mut used, mut at) = (0, 0);
        // 装置より大きいと言うもの (こわれているか、短く写したもの) は、あるところまで
        let all = self.clusters.min(self.disk.len / self.csize + 1);
        while at < all {
            let bits = (all - at).min(CHUNK as u64 * 8);
            let n = bits.div_ceil(8) as usize;
            if self.read(&s, at / 8, &mut b[..n])? != n {
                return Err(-EIO);
            }
            if bits % 8 != 0 {
                b[n - 1] &= (1 << (bits % 8)) - 1;
            }
            used += b[..n].iter().map(|x| x.count_ones() as u64).sum::<u64>();
            at += bits;
            rest()?;
        }
        self.free.set(Some(all - used));
        Ok(all - used)
    }
}

// ---- ファイル ----

/// ファイル 1 つ。パスの覚えが長く持つので、大きなものは持たない (NtfsFs の覚えに)
pub struct NtfsNode {
    fs: Rc<NtfsFs>,
    meta: Meta,
    /// 親のレコード (名前の属性から)
    parent: u64,
    /// REPARSE の札 (なければ 0)
    tag: u32,
}

impl Drop for NtfsNode {
    fn drop(&mut self) {
        let mut m = self.fs.nodes.borrow_mut();
        if m.get(&self.meta.ino).is_some_and(|w| w.strong_count() == 0) {
            m.remove(&self.meta.ino);
        }
    }
}

impl NtfsNode {
    /// レコードから属性を読む (中身はまだ)
    fn load(fs: &Rc<NtfsFs>, no: u64, seq: Option<u16>) -> Result<NtfsNode, i64> {
        let base = fs.record(no)?;
        let (used, dir) = base.flags();
        if seq.is_some_and(|s| s != base.seq()) || !used {
            return Err(-ESTALE);
        }
        if base.base() != 0 {
            return Err(-EIO);
        }
        let mut r = Recs::new(fs, base)?;
        let std = r.value(STD, &[])?.filter(|v| v.len() >= 36).ok_or(-EIO)?;
        let fa = u32_at(&std, 32);
        // 短い名前だけのものは、リンクに数えない
        let (mut links, mut parent) = (0, REC_ROOT);
        r.each(NAME, &[], &mut |a| {
            let v = a.value()?;
            if v.get(65).is_some_and(|&t| t != NAME_DOS) {
                links += 1;
                parent = u64_at(v, 0) & REF;
            }
            Ok(())
        })?;
        let mut sizes = None;
        r.each(if dir { ALLOC } else { DATA }, if dir { I30 } else { &[] }, &mut |a| {
            sizes.get_or_insert(a.sizes());
            Ok(())
        })?;
        let (mut size, disk) = sizes.unwrap_or((0, 0));
        let o = &fs.opt;
        let mut mode = if dir { S_IFDIR | 0o777 & !o.dmask } else { S_IFREG | 0o777 & !o.fmask };
        let mut tag = 0;
        if let Some(s) = r.stream(REPARSE, &[])? {
            let mut b = [0u8; 16];
            let n = fs.read(&s, 0, &mut b)?;
            tag = u32_at(&b, 0);
            if n >= 8 && tag & TAG_SURROGATE != 0 {
                // 大きさは、見せる名前の文字の数 (Linux も)
                mode = S_IFLNK | 0o777;
                size = if tag == TAG_WSL_LINK { s.size.saturating_sub(12) } else { u16_at(&b, 14) as u64 / 2 };
            }
        }
        if fa & FA_READONLY != 0 {
            mode &= !0o222;
        }
        let time = |at| time_ns(u64_at(&std, at));
        let meta = Meta {
            ino: no,
            mode,
            nlink: links.max(1),
            uid: o.uid,
            gid: o.gid,
            size: size.min(i64::MAX as u64),
            rdev: 0,
            blocks: disk / 512,
            mtime: time(8),
            ctime: time(16),
            atime: time(24),
            btime: Some(time(0)),
        };
        Ok(NtfsNode { fs: fs.clone(), meta, parent, tag })
    }

    fn recs(&self) -> Result<Recs<'_>, i64> {
        Recs::new(&self.fs, self.fs.record(self.meta.ino)?)
    }

    /// 中身を読む口 (はじめて読むときに開く)
    fn stream(&self) -> Result<Rc<Stream>, i64> {
        let old = self.fs.open.borrow_mut().touch(&self.meta.ino);
        if let Some(Open::File(s)) = old {
            return Ok(s);
        }
        // 中身の属性のないもの ($Secure など) は空
        let s = self.recs()?.stream(DATA, &[])?.unwrap_or_else(|| Stream::new(0, 0, 0, 0, Body::Here(Vec::new())));
        if s.flags & ENCRYPTED != 0 || matches!(self.tag, TAG_WOF | TAG_DEDUP) {
            return Err(-EOPNOTSUPP);
        }
        let _c = heap::common();
        let size = s.cost();
        let s = Rc::new(s);
        self.fs.open.borrow_mut().put(self.meta.ino, Open::File(s.clone()), size);
        Ok(s)
    }

    fn tree(&self) -> Result<Rc<Dir>, i64> {
        if !self.meta.is_dir() {
            return Err(-ENOTDIR);
        }
        let old = self.fs.open.borrow_mut().touch(&self.meta.ino);
        if let Some(Open::Dir(d)) = old {
            return Ok(d);
        }
        let mut r = self.recs()?;
        let root = r.value(ROOT, I30)?.ok_or(-EIO)?;
        // 名前を、名前の順にならべたもの
        let block = u32_at(&root, 8) as usize;
        if u32_at(&root, 0) != NAME || u32_at(&root, 4) != 1 || !(SECTOR..=64 * 1024).contains(&block) || !block.is_power_of_two() {
            return Err(-EIO);
        }
        let unit = if self.fs.csize <= block as u64 { self.fs.csize } else { SECTOR as u64 };
        let d = Dir { no: self.meta.ino, root, alloc: r.stream(ALLOC, I30)?, used: r.stream(BITMAP, I30)?, block, unit };
        let size = size_of::<Dir>() + d.root.capacity() + d.alloc.iter().chain(&d.used).map(Stream::cost).sum::<usize>();
        let _c = heap::common();
        let d = Rc::new(d);
        self.fs.open.borrow_mut().put(self.meta.ino, Open::Dir(d.clone()), size);
        Ok(d)
    }

    /// 木のかたまりの頭 h の名前を v に
    fn list(&self, h: &[u8], v: &mut Vec<DirEntry>) -> Result<(), i64> {
        let (fs, o) = (&self.fs, &self.fs.opt);
        for e in entries(h) {
            let e = e?;
            if e.last() {
                break;
            }
            let (k, name) = e.key()?;
            let (no, seq) = (u64_at(e.0, 0) & REF, u16_at(e.0, 6));
            let fa = u32_at(k, 56);
            if k[65] == NAME_DOS || u64_at(k, 0) & REF != self.meta.ino || no == REC_ROOT || no < REC_FREE && !o.showmeta || o.nohidden && fa & FA_HIDDEN != 0 {
                continue;
            }
            let name = text(name);
            if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0']) {
                continue;
            }
            let mut mode = if fa & 0x1000_0000 != 0 { S_IFDIR } else { S_IFREG };
            // 札のあるものは、リンクかもしれない
            if u32_at(k, 60) != 0
                && let Ok(n) = fs.node(no, Some(seq))
            {
                mode = n.meta.mode & S_IFMT;
            }
            heap::room_in(v, 1)?;
            v.push(DirEntry { name, ino: no, mode });
        }
        Ok(())
    }

    /// 根からの深さ (リンクの行き先の ../ の数: Linux の ntfs_translate_junction は、マウントしたところからのパスで数える)
    fn depth(&self) -> Result<usize, i64> {
        let (mut no, mut n) = (self.parent, 0);
        while no != REC_ROOT {
            n += 1;
            if n > 1024 {
                return Err(-EIO);
            }
            no = self.fs.node(no, None)?.parent;
        }
        Ok(n)
    }
}

impl Inode for NtfsNode {
    fn holds_data(&self) -> bool {
        true
    }

    fn id(&self) -> (usize, u64) {
        (self.fs.id, self.meta.ino)
    }

    fn meta(&self) -> Meta {
        self.meta
    }

    fn blksize(&self) -> u32 {
        self.fs.csize as u32
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn sleeps(&self) -> bool {
        true
    }

    fn always_ro(&self) -> bool {
        true
    }

    // 名前も属性も変わらない (書く道がない) ので、覚えは、外すまで古くならない
    fn path_cacheable(&self) -> bool {
        true
    }

    // [lockless]
    fn fast_stat(&self) -> bool {
        true
    }

    // [lockless]
    fn fast_meta(&self) -> Option<Meta> {
        Some(self.meta)
    }

    /// パスの覚えが、外した装置をつかんだままにしない。ほかの覚えも、すこしずつ返す (大きな木では何十万こもあって、いちどに返すと、
    /// そのあいだほかの人が待つ)
    fn unmounted(&self) {
        let fs = &self.fs;
        crate::vfs::forget_fs(fs.id);
        while (0..256).all(|_| fs.parts.borrow_mut().drop_old()) || (0..32).all(|_| fs.disk.chunks.borrow_mut().drop_old()) {
            crate::proc::give_way();
        }
    }

    fn read_at(&self, off: usize, buf: &mut [u8]) -> Result<usize, i64> {
        if self.meta.is_dir() {
            return Err(-EISDIR);
        }
        let s = self.stream()?;
        self.fs.read(&s, off as u64, buf)
    }

    fn write_at(&self, _off: usize, _buf: &[u8]) -> Result<usize, i64> {
        Err(-EROFS)
    }

    fn truncate(&self, _len: usize) -> Result<(), i64> {
        Err(-EROFS)
    }

    /// Windows の \ は / に。ジャンクション (いつもドライブからのパス) は、マウントしたところからのパスに直す
    fn readlink(&self) -> Result<String, i64> {
        let inval = crate::why::inval;
        if self.meta.mode & S_IFMT != S_IFLNK {
            return Err(inval());
        }
        let s = self.recs()?.stream(REPARSE, &[])?.filter(|s| s.size <= 16 * 1024).ok_or_else(inval)?;
        let mut b = heap::try_vec(s.size as usize, true)?;
        self.fs.read(&s, 0, &mut b)?;
        if self.tag == TAG_WSL_LINK {
            return b.get(12..).and_then(|b| core::str::from_utf8(b).ok()).filter(|t| !t.is_empty()).map(String::from).ok_or_else(inval);
        }
        // 見せる名前 (PrintName) の場所。リンクには、印の 4 バイトが前にある
        let head = match self.tag {
            TAG_JUNCTION => 16,
            TAG_SYMLINK => 20,
            _ => return Err(inval()),
        };
        let at = head + u16_at(&b, 12) as usize;
        let name = b.get(at..at + (u16_at(&b, 14) as usize & !1)).filter(|n| !n.is_empty()).ok_or_else(inval)?;
        let to = text(name).trim_end_matches('\0').replace('\\', "/");
        if self.tag == TAG_SYMLINK {
            return Ok(to);
        }
        let (_, to) = to.split_once(':').ok_or_else(inval)?;
        Ok(alloc::format!("./{}{}", "../".repeat(self.depth()?), to.strip_prefix('/').unwrap_or(to)))
    }

    fn lookup(&self, name: &str) -> Result<InodeRef, i64> {
        let d = self.tree()?;
        if name == "." {
            return Ok(self.fs.node(self.meta.ino, None)?);
        }
        let name: Vec<u16> = name.encode_utf16().collect();
        if name.len() > 255 {
            return Err(-ENAMETOOLONG);
        }
        let r = self.fs.find(&d, &name)?;
        Ok(self.fs.node(r & REF, Some((r >> 48) as u16))?)
    }

    fn readdir(&self) -> Result<Vec<DirEntry>, i64> {
        let d = self.tree()?;
        let mut v = Vec::new();
        self.list(d.root.get(16..).ok_or(-EIO)?, &mut v)?;
        let (Some(a), Some(used)) = (&d.alloc, &d.used) else { return Ok(v) };
        // のこりは、木をたどらずに、使っているかたまりを前から (Linux の ntfs_readdir)。かたまりには自分の番号があるので、
        // ディスクに入る数より多くはない
        let n = (a.size / d.block as u64).min(self.fs.disk.len / d.block as u64);
        let mut bits = [0u8; 256];
        for from in (0..n).step_by(bits.len() * 8) {
            let got = self.fs.read(used, from / 8, &mut bits)?;
            for i in (from..n.min(from + got as u64 * 8)).filter(|i| bits[(i - from) as usize / 8] >> (i % 8) & 1 != 0) {
                let b = self.fs.index(&d, i * (d.block as u64 / d.unit))?;
                self.list(b.get(24..).ok_or(-EIO)?, &mut v)?;
                rest()?;
            }
            if got < bits.len() {
                break;
            }
            rest()?;
        }
        Ok(v)
    }

    fn create(&self, _name: &str, _mode: u32, _node: NewNode) -> Result<InodeRef, i64> {
        Err(-EROFS)
    }

    fn link(&self, _name: &str, _target: &InodeRef) -> Result<(), i64> {
        Err(-EROFS)
    }

    fn unlink(&self, _name: &str, _rmdir: bool) -> Result<(), i64> {
        Err(-EROFS)
    }

    fn rename(&self, _old: &str, _newdir: &InodeRef, _new: &str) -> Result<(), i64> {
        Err(-EROFS)
    }

    fn set_mode(&self, _mode: u32) -> Result<(), i64> {
        Err(-EROFS)
    }

    fn set_owner(&self, _uid: Option<u32>, _gid: Option<u32>) -> Result<(), i64> {
        Err(-EROFS)
    }

    fn set_mtime(&self, _ns: u64) -> Result<(), i64> {
        Err(-EROFS)
    }

    fn statfs(&self) -> [u8; 120] {
        let fs = &self.fs;
        let mut b = crate::tmpfs::statfs_bytes(NTFS_SB_MAGIC, fs.csize, fs.clusters, fs.free().unwrap_or(0), 0, 0);
        b[56..64].copy_from_slice(&fs.serial.to_le_bytes());
        b
    }
}
