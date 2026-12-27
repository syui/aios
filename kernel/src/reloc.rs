// static-PIE のプログラムの再配置を、ふれたページだけに (arXiv:2612.23814 の page-in linking)。
// static-PIE は、始まりのコード (musl の rcrt1.o の _dlstart_c) が、起きるたびにポインタをみな書きかえる: coreutils は 115 ページ
// の 21680 個で、true がそのあとさわるのは 13 ページだけ。それをカーネルがページフォルトでする。
// 論文はリンカとローダーも変え、mfixup というシステムコールを足す。静的なプログラムは ELF を置くのがカーネルで、再配置は番地を
// 足すもの (R_*_RELATIVE) だけなので、カーネルだけでできる (同じバイナリが Linux でも動く):
//   - はじめの exec で、DT_RELA の表を読んで、ページごとの書くところの表 (Seg) を作り、ファイルの版ごとに覚える
//   - 領域 (Vma::fix) につける。再配置のあるページは、読むだけのフォルトでも自分のものに写して (vm.rs)、ここで書きかえる
//   - 始まりのコードには何もさせない: 見える DT_RELASZ を、同じしかけで 0 に。見ないで自分で書きかえるものも、RELA は足すの
//     でなく置くので、答えは同じ
// 番地 (bias) は exec ごとに領域が持つので、置くところが毎回ちがっても (ASLR) よい。
// しないもの (いままでどおり自分で書きかえる): ld.so を使うもの、RELATIVE でない再配置 (glibc の IRELATIVE、ld.so をじかに
// 動かすとき) や RELR や REL のあるもの、書けないところや .bss の再配置、8 バイトにそろっていないもの
use crate::cell::Bkl;
use crate::memlayout::PGSIZE;
use crate::vfs::InodeRef;
use crate::vm::{PageTable, pg_down};
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::vec::Vec;

/// 1 つのファイルの再配置とページの数、使っていないものも覚えておく大きさ (Table::len)
const MAX: usize = 1 << 20;
/// みなの大きさ (32 MiB) とファイルの数。動いているものだけでこれをこえれば、覚えない (始まりのコードが自分で書きかえる)
const TOTAL: usize = 1 << 22;
const MAX_FILES: usize = 1024;
/// 項目の下の 9 ビットはページの中の何番めの 8 バイトか、この印は 0 を書くもの (DT_RELASZ)、16 ビットめから上は足す数
const ZERO: u64 = 1 << 9;
const ADDEND_SHIFT: u32 = 16;
const RELA_SIZE: usize = 24;

/// ELF の PT_LOAD のうち、ここで見るところ
pub struct Load {
    pub vaddr: usize,
    pub off: usize,
    pub filesz: usize,
    pub write: bool,
}

/// PT_LOAD 1 つの、書きかえるところ。ページはファイルの中の場所で引く (領域が分かれても、Backing::File の off で引ける)
struct Seg {
    /// はじめのページの、ファイルの中の場所
    off: usize,
    /// ページ i の項目は ents[first[i]..first[i + 1]]
    first: Vec<u32>,
    ents: Vec<u64>,
}

/// 領域につけるもの (Vma::fix)
#[derive(Clone)]
pub struct Fix {
    seg: Rc<Seg>,
    bias: usize,
}

impl Fix {
    // [lockless]
    fn at(&self, foff: usize) -> &[u64] {
        let Some(i) = foff.checked_sub(self.seg.off).map(|d| d / PGSIZE) else { return &[] };
        match (self.seg.first.get(i), self.seg.first.get(i + 1)) {
            (Some(&a), Some(&b)) => &self.seg.ents[a as usize..b as usize],
            _ => &[],
        }
    }

    /// ファイルの foff のページに、書きかえるところがあるか (あれば、ページキャッシュの 1 枚をそのまま見せてはいけない)
    // [lockless]
    pub fn has(&self, foff: usize) -> bool {
        !self.at(foff).is_empty()
    }

    /// foff のページの中身を写した、まだだれにも見えていない page を書きかえる
    // [lockless]
    pub fn apply(&self, foff: usize, page: *mut u8) {
        for &e in self.at(foff) {
            let v = if e & ZERO != 0 { 0 } else { (self.bias as u64).wrapping_add(e >> ADDEND_SHIFT) };
            // 9 ビットなので、いつもページの中
            unsafe { page.cast::<u64>().add((e & 511) as usize).write(v) };
        }
    }
}

/// ファイル 1 つの表。segs は (PT_LOAD の番号, 書きかえるところ)。None なら、しないもの (読みなおさないように覚える)
struct Table {
    /// 更新時刻と、inode の変わった時刻と、大きさ。更新時刻だけだと、書きかえてから、もとの時刻にもどせる (touch -r)
    ver: (u64, u64, u64),
    segs: Option<Vec<(usize, Rc<Seg>)>>,
}

impl Table {
    /// 大きさ (8 バイトがいくつ分か)。穴のあいたファイルでは、再配置が少なくても first が大きい
    fn len(&self) -> usize {
        self.segs.iter().flatten().map(|(_, s)| s.ents.len() + s.first.len() / 2).sum()
    }
}

static TABLES: Bkl<BTreeMap<(usize, u64), Table>> = Bkl::new(BTreeMap::new());

/// exec が static-PIE (ET_DYN で PT_INTERP のないもの) を置いたあとに: 書きかえるところを領域につける。dynamic は PT_DYNAMIC の
/// (p_vaddr, p_offset, p_filesz)
pub fn attach(pt: &mut PageTable, ino: &InodeRef, loads: &[Load], dynamic: (usize, usize, usize), bias: usize) {
    if crate::parts::off(crate::parts::Part::Reloc) {
        return;
    }
    let m = ino.meta();
    let (id, ver) = (ino.id(), (m.mtime, m.ctime, m.size));
    let mut set = |segs: &Option<Vec<(usize, Rc<Seg>)>>| {
        for (i, seg) in segs.iter().flatten() {
            pt.set_fix(pg_down(loads[*i].vaddr + bias), Fix { seg: seg.clone(), bias });
        }
    };
    if let Some(t) = TABLES.get().get(&id).filter(|t| t.ver == ver) {
        return set(&t.segs);
    }
    // 読むあいだは眠って、ほかのプロセスが走る (そのあいだに同じ表ができていれば、入れかえるだけ)
    let Some(segs) = build(ino, loads, dynamic) else { return };
    set(&segs);
    // 書いたばかりのものは、覚えない: このあとすぐまた書くと、時刻が同じになって、変わったのが分からない (時刻の目は、tick ごと。
    // FAT は 2 秒)
    if m.mtime.max(m.ctime).abs_diff(crate::timer::coarse_epoch_ns()) > FRESH_NS {
        keep(id, Table { ver, segs });
    }
}

/// これより前に書いたファイルだけ、表を覚える
const FRESH_NS: u64 = 3_000_000_000;

/// 覚える。多すぎれば、いま動いているプログラムが使っていないものを捨てる
fn keep(id: (usize, u64), t: Table) {
    let all = TABLES.get();
    all.remove(&id);
    let len = |all: &BTreeMap<_, Table>| all.values().map(Table::len).sum::<usize>() + t.len();
    if all.len() >= MAX_FILES || len(all) > MAX {
        all.retain(|_, t| t.segs.iter().flatten().any(|(_, s)| Rc::strong_count(s) > 1));
    }
    if all.len() < MAX_FILES && len(all) <= TOTAL {
        all.insert(id, t);
    }
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

/// ファイルから表を作る。Some(None) はしないもの、None は読めないかメモリがない (覚えずに、次の exec でまた)
#[allow(clippy::type_complexity, clippy::option_option)]
fn build(ino: &InodeRef, loads: &[Load], (dyn_va, dyn_off, dyn_len): (usize, usize, usize)) -> Option<Option<Vec<(usize, Rc<Seg>)>>> {
    const DT_NEEDED: u64 = 1;
    const DT_PLTRELSZ: u64 = 2;
    const DT_RELA: u64 = 7;
    const DT_RELASZ: u64 = 8;
    const DT_RELAENT: u64 = 9;
    const DT_REL: u64 = 17;
    const DT_TEXTREL: u64 = 22;
    const DT_RELRSZ: u64 = 35;
    const DT_RELR: u64 = 36;
    let read = |off: usize, buf: &mut [u8]| (crate::file::read_sleepable(ino, off, buf) == Ok(buf.len())).then_some(());
    if dyn_len == 0 || dyn_len > PGSIZE || dyn_len % 16 != 0 {
        return Some(None);
    }
    let mut d = crate::heap::try_vec(dyn_len, true).ok()?;
    read(dyn_off, &mut d)?;
    let (mut rela, mut size, mut ent, mut size_at) = (0, 0, 0, 0);
    for k in (0..dyn_len).step_by(16) {
        let v = u64_at(&d, k + 8) as usize;
        match u64_at(&d, k) {
            0 => break,
            DT_RELA => rela = v,
            DT_RELASZ => (size, size_at) = (v, dyn_va + k + 8),
            DT_RELAENT => ent = v,
            DT_NEEDED | DT_REL | DT_TEXTREL | DT_RELR => return Some(None),
            DT_PLTRELSZ | DT_RELRSZ if v != 0 => return Some(None),
            _ => {}
        }
    }
    if size == 0 || ent != RELA_SIZE || size % RELA_SIZE != 0 || size / RELA_SIZE > MAX {
        return Some(None);
    }
    let Some(at) = loads.iter().find(|l| rela >= l.vaddr && rela - l.vaddr <= l.filesz && size <= l.filesz - (rela - l.vaddr)).map(|l| l.off + (rela - l.vaddr)) else {
        return Some(None);
    };
    // 書けるところの、ファイルにある (.bss でない)、そろった 8 バイトだけ: (PT_LOAD の番号, 領域のはじめからのバイト)
    let place = |va: usize| {
        let i = loads.iter().position(|l| l.write && va >= l.vaddr && va - l.vaddr < l.filesz && l.filesz - (va - l.vaddr) >= 8)?;
        (va % 8 == 0).then(|| (i, va - pg_down(loads[i].vaddr)))
    };
    let n = size / RELA_SIZE;
    // (PT_LOAD の番号と領域のはじめからのバイト, 項目)。リンカはふつう番地の順に並べるが、ちがえば並べなおす
    let mut all: Vec<((usize, usize), u64)> = Vec::new();
    {
        let _f = crate::heap::fallible();
        all.try_reserve_exact(n + 1).ok()?;
    }
    let mut buf = crate::heap::try_vec((RELA_SIZE * 2048).min(size), true).ok()?;
    for done in (0..size).step_by(RELA_SIZE * 2048) {
        let k = buf.len().min(size - done);
        read(at + done, &mut buf[..k])?;
        for r in buf[..k].chunks_exact(RELA_SIZE) {
            let (va, info, addend) = (u64_at(r, 0) as usize, u64_at(r, 8), u64_at(r, 16));
            let Some(p) = place(va) else { return Some(None) };
            if info != crate::arch::abi::R_RELATIVE || addend >> (64 - ADDEND_SHIFT) != 0 {
                return Some(None);
            }
            all.push((p, addend << ADDEND_SHIFT | (p.1 % PGSIZE / 8) as u64));
        }
    }
    let Some(p) = place(size_at) else { return Some(None) };
    all.push((p, ZERO | (p.1 % PGSIZE / 8) as u64));
    // 同じところに 2 度なら、あとのものが残るように (並びを変えない)
    all.sort_by_key(|&(p, _)| p);
    let mut segs = Vec::new();
    for part in all.chunk_by(|a, b| a.0.0 == b.0.0) {
        let i = part[0].0.0;
        let pages = part[part.len() - 1].0.1 / PGSIZE + 1;
        if pages > MAX {
            return Some(None);
        }
        let (mut first, mut ents) = (Vec::new(), Vec::new());
        {
            let _f = crate::heap::fallible();
            first.try_reserve_exact(pages + 1).ok()?;
            ents.try_reserve_exact(part.len()).ok()?;
        }
        first.push(0);
        for &((_, b), e) in part {
            // b のページの前のページまでを閉じる
            first.resize(b / PGSIZE + 1, ents.len() as u32);
            ents.push(e);
        }
        first.push(ents.len() as u32);
        segs.push((i, Rc::new(Seg { off: pg_down(loads[i].off), first, ents })));
    }
    Some(Some(segs))
}
