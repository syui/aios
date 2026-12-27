// vDSO のうち、CPU の種類によらないところ: コードのまわりに ELF の共有ライブラリの形を組み立て、プロセスに写す
//
// 起動のときに 1 ページの小さな ELF を作り、すべてのプロセスに読み取り専用で写す (場所は auxv の AT_SYSINFO_EHDR で
// 渡す)。形は Linux の vDSO と同じ: soname、DT_HASH と DT_GNU_HASH、版の表、Linux の版の注釈。すぐ前のページ ([vvar]:
// Linux の [vvar]) は、コードが読む値。コードと名前と版は、arch の vdso.rs
use crate::kalloc;
use crate::memlayout::PGSIZE;

/// 見せる名前: コードの中の場所 (頭から) と大きさ、info (上の 4 ビットは GLOBAL 1 か WEAK 2、下は FUNC 2 か NOTYPE 0)
pub struct Sym {
    pub name: &'static [u8],
    pub off: usize,
    pub size: usize,
    pub info: u8,
}

const PHOFF: usize = 64;
const DYNSYM: usize = 0x100;
/// PT_NOTE の大きさ: Elf64_Nhdr (12) と名前 "Linux\0" (4 にそろえて 8) と版 (4)
const NOTE_SIZE: usize = 24;
const NDYN: usize = 11;

/// Linux の vDSO の注釈 (名前 "Linux"、種類 0) に書く版 (LINUX_VERSION_CODE: major << 16 | minor << 8 | patch)。aios が
/// 手本にしている Linux の版 (ns::LINUX_VERSION)。動的にリンクした glibc は起きるときにここからカーネルの版を読み
/// (なければ uname -r)、glibc の下限 (3.7.0 など) より古ければ「FATAL: kernel too old」で止まる。静的にリンクした glibc
/// は注釈を見ずに uname -r だけを見る (uname の形を linux にする: ns::Uname)
const LINUX_VERSION_CODE: u32 = {
    let (a, b, c) = crate::ns::LINUX_VERSION;
    a << 16 | b << 8 | if c > 255 { 255 } else { c }
};

const SONAME: &[u8] = b"linux-vdso.so.1";

static PAGE: crate::cell::Early<*mut u8> = crate::cell::Early::new(core::ptr::null_mut());
static VVAR: crate::cell::Early<*mut u8> = crate::cell::Early::new(core::ptr::null_mut());

fn put16(p: &mut [u8], o: usize, v: u16) {
    p[o..o + 2].copy_from_slice(&v.to_le_bytes());
}
fn put32(p: &mut [u8], o: usize, v: u32) {
    p[o..o + 4].copy_from_slice(&v.to_le_bytes());
}
fn put64(p: &mut [u8], o: usize, v: u64) {
    p[o..o + 8].copy_from_slice(&v.to_le_bytes());
}

/// ELF の hash (DT_HASH と版の表の vd_hash)
fn elf_hash(s: &[u8]) -> u32 {
    let mut h: u32 = 0;
    for &c in s {
        h = (h << 4).wrapping_add(c as u32);
        let g = h & 0xf000_0000;
        if g != 0 {
            h ^= g >> 24;
        }
        h &= !g;
    }
    h
}

/// GNU の hash (DT_GNU_HASH)
fn gnu_hash(s: &[u8]) -> u32 {
    s.iter().fold(5381u32, |h, &c| h.wrapping_mul(33).wrapping_add(c as u32))
}

/// 起動のときに 1 回: コード code をページの text (arch の決めた場所) に置き、そのまわりを組み立てる。machine は e_machine、
/// version は名前の版 (Go は名前をこの版で探し、版の表 (DT_VERDEF) がないと番地 0x2 を読んで落ちる)。返すのは vDSO のページ
pub fn build(machine: u16, version: &[u8], text: usize, code: &[u8], syms: &[Sym]) -> *mut u8 {
    let page = kalloc::alloc().expect("vdso: no page");
    let p = unsafe { core::slice::from_raw_parts_mut(page, PGSIZE) };
    p.fill(0);
    p[text..text + code.len()].copy_from_slice(code);

    // 場所 (Linux の vDSO と同じ並び)
    let n = syms.len() + 1;
    let names: usize = syms.iter().map(|s| s.name.len() + 1).sum();
    let dynstr = DYNSYM + n * 24;
    let hash = (dynstr + 1 + SONAME.len() + 1 + version.len() + 1 + names).next_multiple_of(8);
    let ghash = (hash + (3 + n) * 4).next_multiple_of(8);
    let versym = ghash + 28 + (n - 1) * 4;
    let verdef = (versym + n * 2).next_multiple_of(8);
    let dynamic = (verdef + 56).next_multiple_of(16);
    let note = dynamic + NDYN * 16;
    assert!(note + NOTE_SIZE <= text && text + code.len() <= PGSIZE, "vdso: too big");

    // ELF ヘッダ
    p[0..4].copy_from_slice(b"\x7fELF");
    p[4] = 2; // 64 bit
    p[5] = 1; // little endian
    p[6] = 1; // version
    put16(p, 16, 3); // ET_DYN
    put16(p, 18, machine);
    put32(p, 20, 1);
    put64(p, 32, PHOFF as u64);
    put16(p, 52, 64); // ehsize
    put16(p, 54, 56); // phentsize
    put16(p, 56, 3); // phnum
    put16(p, 58, 64); // shentsize (セクションは無し)
    // PT_LOAD (ページまるごと、R+X) と PT_DYNAMIC と PT_NOTE (Linux と同じ並び): 種類、印、場所、大きさ、そろえ
    for (i, (ty, flags, off, size, align)) in [(1, 5, 0, PGSIZE, PGSIZE), (2, 4, dynamic, NDYN * 16, 8), (4, 4, note, NOTE_SIZE, 4)].into_iter().enumerate() {
        let o = PHOFF + i * 56;
        put32(p, o, ty);
        put32(p, o + 4, flags);
        for (k, v) in [off, off, off, size, size, align].into_iter().enumerate() {
            put64(p, o + 8 + k * 8, v as u64);
        }
    }
    // 注釈: Linux の版 (note.S の ELFNOTE_START(Linux, 0, "a") と LINUX_VERSION_CODE)
    put32(p, note, 6); // n_namesz ("Linux\0")
    put32(p, note + 4, 4); // n_descsz
    put32(p, note + 8, 0); // n_type
    p[note + 12..note + 18].copy_from_slice(b"Linux\0");
    put32(p, note + 20, LINUX_VERSION_CODE);

    // 文字列 (0 は空)
    let mut strsz = 1;
    let mut add_str = |p: &mut [u8], s: &[u8]| {
        let o = strsz;
        p[dynstr + o..dynstr + o + s.len()].copy_from_slice(s);
        strsz += s.len() + 1;
        o as u32
    };
    let soname = add_str(p, SONAME);
    let ver = add_str(p, version);
    // シンボル: 0 番は空、1 番から
    let mut bloom = 0u64;
    for (i, s) in syms.iter().enumerate() {
        let o = DYNSYM + (i + 1) * 24;
        let name_at = add_str(p, s.name);
        put32(p, o, name_at);
        p[o + 4] = s.info;
        put16(p, o + 6, 1); // st_shndx (0 でなければよい)
        put64(p, o + 8, (text + s.off) as u64);
        put64(p, o + 16, s.size as u64);
        // DT_HASH: バケツ 1 つ、鎖は 1 → 2 → ... → 0
        put32(p, hash + 12 + (i + 1) * 4, if i + 2 < n { (i + 2) as u32 } else { 0 });
        // DT_GNU_HASH: 鎖は hash の下の 1 ビットを終わりの印に
        let h = gnu_hash(s.name);
        bloom |= 1 << (h % 64) | 1 << ((h >> 6) % 64);
        put32(p, ghash + 28 + i * 4, (h & !1) | (i + 2 == n) as u32);
        // 版: みな version (2 番)。0 番は LOCAL (0)
        put16(p, versym + (i + 1) * 2, 2);
    }
    // DT_HASH: nbucket 1, nchain n, bucket[0] = 1
    put32(p, hash, 1);
    put32(p, hash + 4, n as u32);
    put32(p, hash + 8, 1);
    // DT_GNU_HASH: nbuckets 1, symoffset 1, bloom 1 語 (shift 6)、bucket[0] = 1
    put32(p, ghash, 1);
    put32(p, ghash + 4, 1);
    put32(p, ghash + 8, 1);
    put32(p, ghash + 12, 6);
    put64(p, ghash + 16, bloom);
    put32(p, ghash + 24, 1);
    // 版の表: 1 番は soname (BASE)、2 番は version。Elf64_Verdef (20 バイト) のすぐあとに Elf64_Verdaux
    let mut def = |o: usize, flags: u16, ndx: u16, name: &[u8], name_at: u32, next: u32| {
        put16(p, o, 1); // vd_version
        put16(p, o + 2, flags);
        put16(p, o + 4, ndx);
        put16(p, o + 6, 1); // vd_cnt
        put32(p, o + 8, elf_hash(name));
        put32(p, o + 12, 20); // vd_aux
        put32(p, o + 16, next);
        put32(p, o + 20, name_at); // vda_name
        put32(p, o + 24, 0); // vda_next
    };
    def(verdef, 1, 1, SONAME, soname, 28);
    def(verdef + 28, 0, 2, version, ver, 0);
    // dynamic (Linux と同じ並び)
    let dynv: [(u64, usize); NDYN] = [
        (14, soname as usize),   // DT_SONAME
        (4, hash),               // DT_HASH
        (0x6fff_fef5, ghash),    // DT_GNU_HASH
        (5, dynstr),             // DT_STRTAB
        (6, DYNSYM),             // DT_SYMTAB
        (10, strsz),             // DT_STRSZ
        (11, 24),                // DT_SYMENT
        (0x6fff_fffc, verdef),   // DT_VERDEF
        (0x6fff_fffd, 2),        // DT_VERDEFNUM
        (0x6fff_fff0, versym),   // DT_VERSYM
        (0, 0),                  // DT_NULL
    ];
    for (i, (k, v)) in dynv.iter().enumerate() {
        put64(p, dynamic + i * 16, *k);
        put64(p, dynamic + i * 16 + 8, *v as u64);
    }
    page
}

/// vvar のページを作り、はじめの値を入れて、vDSO のページといっしょに使いはじめる (これより前の map は何もしない)
pub fn start(page: *mut u8, words: &[u64]) {
    let vvar = kalloc::alloc().expect("vdso: no vvar page");
    let v = unsafe { core::slice::from_raw_parts_mut(vvar, PGSIZE) };
    v.fill(0);
    for (i, w) in words.iter().enumerate() {
        put64(v, i * 8, *w);
    }
    VVAR.set(vvar);
    PAGE.set(page);
}

/// vDSO があるか
pub fn ready() -> bool {
    !PAGE.val().is_null()
}

/// vvar の i 番めの語を書きかえる (どのプロセスも同じページを写している。1 語なので、読む途中で変わってもちぐはぐにならない)
pub fn set_word(i: usize, v: u64) {
    let p = VVAR.val();
    if !p.is_null() {
        unsafe { core::ptr::write_volatile(p.add(i * 8) as *mut u64, v) };
    }
}

/// さいごの tick の時刻 (起動からの ns)。vvar の 3 番めの語
// [lockless]
fn tick_word() -> Option<&'static core::sync::atomic::AtomicU64> {
    let p = VVAR.val();
    // SAFETY: start が置いた、返さないページ
    (!p.is_null()).then(|| unsafe { &*(p.add(3 * 8) as *const core::sync::atomic::AtomicU64) })
}

/// それを進める (いくつもの CPU から: 戻らないように)
pub fn tick(ns: u64) {
    tick_word().inspect(|w| _ = w.fetch_max(ns, core::sync::atomic::Ordering::Release));
}

/// ユーザーが vDSO で読むのと同じ値
// [lockless]
pub fn ticked() -> Option<u64> {
    Some(tick_word()?.load(core::sync::atomic::Ordering::Acquire))
}

/// プロセスのアドレス空間の va に写す (vvar はその前のページ。vDSO のコードは vvar を、自分の場所から引く)
pub fn map(pt: &mut crate::vm::PageTable, va: usize) -> Option<()> {
    use crate::vm::{Backing, PROT_EXEC, PROT_READ, Special};
    let vvar = va - PGSIZE;
    pt.map(vvar, va, PROT_READ, false, Backing::Anon)?;
    pt.install(vvar, VVAR.val(), PROT_READ, Special::Vvar)?;
    pt.map(va, va + PGSIZE, PROT_READ | PROT_EXEC, false, Backing::Anon)?;
    pt.install(va, PAGE.val(), PROT_READ | PROT_EXEC, Special::Vdso)
}
