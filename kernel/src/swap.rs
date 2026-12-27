// スワップ: 使っていないユーザーのページを、ディスクのスワップ区画へ追い出す
//
// 区画は mkswap の形 (Linux と同じ): ページ 0 が見出しで、1024 バイト目から
// version (1)、last_page、nr_badpages、そのあと悪いページの番号。4086 バイト目に "SWAPSPACE2"。
// ページ 1..=last_page に 1 枚ずつ書く (スロット)。
// スワップファイル (ext4/ext2 の上のファイル) は、swapon のときにファイルのページがディスクの
// どこにあるかを表 (extfs::swap_map) にしておき、あとはファイルシステムを通らずに直接読み書きする
// (Linux と同じ。穴のない、mkswap したファイル。使っている間は書きかえさせない)。
// 追い出したページの PTE はスロットの番号を持つ (vm.rs)。fork で共有されるので、スロットごとに参照の数を持つ。
//
// 回収 (reclaim: ページキャッシュ、写しているファイルのページ、そしてここへ追い出す) は vm.rs (Linux の vmscan.c と同じく
// core)。ここはスワップの区画とスロットだけ (Linux の swapfile.c、page_io.c)。vm.rs の入り口 (vm::Swap) から呼ばれる
// (main.rs の vm::register_swap)。どのページを追い出すかは各ページ表の clock (vm.rs)。
//
// ディスクを待つあいだ、大きなロックは持たない。PTE から外したページは、書き終わるまで、スロットごとの置き場 (CACHE: Linux の
// swap cache) が持つ:
//   書く      vm.rs の swap_out が置き (put)、カーネルのスレッド kswapd0 が、つづいたスロットをまとめて (RUN ページまで)、
//             眠って待って書き、終わったら放す。並べて受けとれるディスク (NVMe、SATA、virtio) なら、何人かで (block::lanes)。そのあいだに触れた人は、置き場のページをそのまま写す (find)
//   読む      フォルトの前に (vm.rs の read_first)、まわりのスロット (window。Linux の swapin_nr_pages) といっしょに、眠って
//             待って読み、置き場に置く (load)。写されないまま READY_MAX をこえたものと、足りないとき (shrink) は、捨てる
//   待つ      空くのを待つ人は wait_out (眠る)。フォルトは、ページ表から手をはなして外で (vm.rs の fault_page_awake)。眠れない
//             ところ (ほかの人のメモリに触れるとき、fork のとちゅう) で取れなければ、書いていないものを、その場で書く (push_now)。
//             読むのも (read)
// 置き場は、スロットの参照を 1 つ持つ: 書いているスロットを、ほかの人が使わない。PTE の参照がなくなったら (free) 置き場からも消す。
// 前は、大きなロックを持ったまま 1 ページずつ待った: 足りないあいだ、どの CPU もカーネルに入れず、何秒も止まった。root が足した
// ディスク (USB、SATA) なら、とちゅうで大きなロックを放した: まだ書いていないスロットを、ほかの CPU が読み、中身が 0 になった
use crate::cell::Bkl;
use crate::block::{self, Part, SECTOR};
use crate::memlayout::PGSIZE;
use crate::kalloc;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

pub const MAX_AREAS: usize = 4;

/// いちどに書くページの数
const RUN: usize = 256;
/// 書き終わるのを待つページの上限 (4 MiB)
const ROOM: usize = 1024;
/// いちどに読むページの数の上限 (Linux の page_cluster: 2 の何乗か。既定は 3)
pub static PAGE_CLUSTER: AtomicUsize = AtomicUsize::new(3);
/// 読んだまま、まだ写していないページの上限
const READY_MAX: usize = 512;

const EPERM: i64 = 1;
const EINTR: i64 = 4;
const ENOMEM: i64 = 12;
const EBUSY: i64 = 16;

/// スロットの番号 (区画の番号 << 32 | 区画の中のページ。vm.rs の Slot: PTE に入れる)
pub use crate::vm::Slot;

const BAD: u16 = u16::MAX;

/// スワップに使うもの
pub enum Source {
    Part(Part),
    /// ext4 の上のファイル (と、使っているあいだ持つ口: 書いている人として数える)
    File(crate::vfs::InodeRef, crate::file::FileRef),
}

struct Area {
    part: Part,
    /// ファイルなら、そのページの場所 (ファイルのページ, 区画の中のセクタ, ページ数)。区画なら空
    map: Vec<(u64, u64, u64)>,
    file: Option<crate::vfs::InodeRef>,
    kept: Option<crate::file::FileRef>,
    /// 区画なら、そのひとりじめ: 抜かれても、番号がべつのディスクのものにならない
    _hold: Option<block::DiskRef>,
    name: String,
    key: (usize, u64),
    /// スロットごとの参照の数 (0 は空き、BAD は見出しと悪いページ)
    refs: Vec<u16>,
    /// スロットを charge した memory の入れもの (memcg.rs の番号。0 はしていない: Linux の swap_cgroup)
    owner: Vec<u16>,
    /// 使えるスロットの数と、使っている数
    size: usize,
    used: usize,
    /// 次に空きを探しはじめるところ
    next: usize,
    /// swapoff の途中: もう新しく追い出さない
    draining: bool,
    /// 足りないので、その swapoff はやめる
    give_up: bool,
    /// 書けなかった: もう新しく追い出さない (読めるものは読む)
    broken: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    /// kswapd0 が書くのを待っている、書いているところ、書けなかった (このページだけが中身)
    Queued,
    Writing,
    Failed,
    /// 読んでいるところ、読んだ (ディスクにもある)
    Reading,
    Ready,
}

/// 置き場の 1 つ。ページの参照を 1 つ持つ
struct Held {
    page: *mut u8,
    state: State,
    /// 先読みしたもので、まだだれも使っていない
    ahead: bool,
}

static CACHE: Bkl<BTreeMap<Slot, Held>> = Bkl::new(BTreeMap::new());
/// Ready になった順 (もう置き場にないものも)
static READY: Bkl<VecDeque<Slot>> = Bkl::new(VecDeque::new());
/// kswapd0 が次に見るところ
static HAND: Bkl<Slot> = Bkl::new(0);
/// Queued と Writing の数
static OUT: AtomicUsize = AtomicUsize::new(0);
/// kswapd のスレッドの数
static KSWAPD: AtomicUsize = AtomicUsize::new(0);

/// kswapd0 の眠るところと、書き終わりや読み終わりを待つところ
fn work_chan() -> usize {
    &raw const HAND as usize
}

fn done_chan() -> usize {
    &raw const CACHE as usize
}

static AREAS: Bkl<[Option<Area>; MAX_AREAS]> = Bkl::new([const { None }; MAX_AREAS]);

#[track_caller]
fn areas() -> &'static mut [Option<Area>; MAX_AREAS] {
    AREAS.get()
}

fn area(slot: Slot) -> Option<&'static mut Area> {
    areas().get_mut((slot >> 32) as usize)?.as_mut()
}

fn u32_at(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

/// スワップの区画やファイルを見分ける鍵 (区画は番号、ファイルは inode)
fn key(src: &Source) -> (usize, u64) {
    match src {
        Source::Part(p) => (usize::MAX, (p.disk as u64) << 32 | p.num as u64),
        Source::File(i, _) => i.id(),
    }
}

fn swap_file(a: &Area) -> Option<&crate::extfs::ExtInode> {
    a.file.as_ref()?.as_any().downcast_ref::<crate::extfs::ExtInode>()
}

/// スワップファイルをみな f に (file::each_kept: そのマウントは umount も読むだけにもできない)
pub fn each_kept(f: &mut dyn FnMut(&crate::file::FileRef)) {
    areas().iter().flatten().filter_map(|a| a.kept.clone()).for_each(|x| f(&x));
}

/// swapon: 区画かファイル (名前は name) をスワップに使う
pub fn on(src: Source, name: String) -> Result<(), i64> {
    if areas().iter().flatten().any(|a| a.key == key(&src)) {
        return Err(-EBUSY);
    }
    let i = areas().iter().position(|a| a.is_none()).ok_or(-EPERM)?;
    // マウントしているものなどは、だめ (Linux の claim_swapfile)
    let hold = if let Source::Part(p) = &src { Some(block::DiskRef::new(p, true)?) } else { None };
    let (k, mut kept) = (key(&src), None);
    let (part, map, file, max) = match src {
        Source::Part(p) => (p, Vec::new(), None, p.len as usize * SECTOR / PGSIZE),
        Source::File(ino, f) => {
            kept = Some(f);
            let ext = ino.as_any().downcast_ref::<crate::extfs::ExtInode>().ok_or_else(|| crate::why::inval())?;
            // ファイルの書きかけを出してから (Linux の iomap_swapfile_activate の vfs_fsync)。ほかの人の書き出しの途中なら、また
            crate::vfs::sync_all_wait();
            let mut tries = 0;
            let map = loop {
                match ext.swap_map() {
                    Err(e) if e == -EBUSY && tries < 500 => {
                        tries += 1;
                        crate::proc::sleep_killable_until(0, crate::timer::ticks_after(10_000_000))?;
                    }
                    r => break r?,
                }
            };
            let max = map.last().map_or(0, |&(p, _, n)| (p + n) as usize);
            // ファイルのページは、はじめから穴なくつづいている
            if block::on_file(&ext.part()) || map.first().is_none_or(|&(p, _, _)| p != 0) {
                return Err(crate::why::inval());
            }
            (ext.part(), map, Some(ino), max)
        }
    };
    let mut a = Area { part, map, file, kept, _hold: hold, name, key: k, refs: Vec::new(), owner: Vec::new(), size: 0, used: 0, next: 1, draining: false, give_up: false, broken: false };
    let mut h = vec![0u8; PGSIZE];
    block::read_sleep(&a.part, sector_of_page(&a, 0), &mut h)?;
    if &h[PGSIZE - 10..] != b"SWAPSPACE2" || u32_at(&h, 1024) != 1 {
        return Err(crate::why::inval());
    }
    let pages = (u32_at(&h, 1028) as usize + 1).min(max);
    if pages < 2 {
        return Err(crate::why::inval());
    }
    let mut refs = vec![0u16; pages];
    refs[0] = BAD;
    let nbad = (u32_at(&h, 1032) as usize).min((PGSIZE - 10 - 1536) / 4);
    for k in 0..nbad {
        let b = u32_at(&h, 1536 + k * 4) as usize;
        if b < pages {
            refs[b] = BAD;
        }
    }
    a.size = refs.iter().filter(|&&r| r == 0).count();
    a.owner = vec![0u16; refs.len()];
    a.refs = refs;
    if areas()[i].is_some() || areas().iter().flatten().any(|b| b.key == a.key) {
        // 見出しを読んでいるあいだに、ほかの人が
        return Err(-EBUSY);
    }
    // ディスクが並べて受けとれるだけ (少なくとも 1 人)
    while KSWAPD.load(Relaxed) < block::lanes(&a.part) {
        match crate::proc::kthread(if KSWAPD.load(Relaxed) == 0 { b"kswapd0" } else { b"kswapd0-io" }, kswapd) {
            Some(_) => KSWAPD.fetch_add(1, Relaxed),
            None if KSWAPD.load(Relaxed) == 0 => return Err(-ENOMEM),
            None => break,
        };
    }
    if let Some(f) = swap_file(&a) {
        f.set_swapfile(true);
    }
    println!("swap: {} ({} KiB)", a.name, a.size * PGSIZE / 1024);
    areas()[i] = Some(a);
    Ok(())
}

/// 区画 i に追い出したページを、ぜんぶ読み戻す (Linux の try_to_unuse)。1 つのアドレス空間の、すこしずつ: 眠って読んでから写す
fn unuse(i: usize) -> Result<(), i64> {
    const BATCH: usize = 256;
    let used = || areas()[i].as_ref().map_or(0, |a| a.used);
    let (mut last, mut same) = (usize::MAX, 0);
    // 足りなくなって、だれかを殺すところまで来た (give_up) か、読み戻すところがない
    let room = || {
        let short = || (kalloc::wmark_high() + 2 * BATCH).saturating_sub(kalloc::nfree());
        if short() > 0 {
            crate::vm::reclaim(short(), 0);
        }
        short() == 0 && areas()[i].as_ref().is_some_and(|a| !a.give_up)
    };
    while used() != 0 {
        // 追い出している途中のものは、終わってから
        while CACHE.get().range((i as u64) << 32..(i as u64 + 1) << 32).any(|(_, h)| matches!(h.state, State::Queued | State::Writing)) {
            wait_out();
            if crate::proc::current().killed {
                return Err(-EINTR);
            }
        }
        let mut ids = Vec::new();
        crate::proc::each_pagetable(|pt| ids.push(pt.id()));
        for id in ids {
            let mut va = 0;
            loop {
                let (mut slots, mut next) = (Vec::new(), None);
                crate::proc::each_pagetable(|pt| {
                    if pt.id() == id {
                        next = pt.swapped_in_area(i, va, BATCH, &mut slots);
                    }
                });
                if slots.is_empty() {
                    break;
                }
                if !room() {
                    return Err(-ENOMEM);
                }
                slots.sort_unstable();
                while let Some(&lo) = slots.first() {
                    let n = (1..slots.len().min(RUN / 4)).find(|&k| slots[k] != lo + k as u64 || !follows(slots[k])).unwrap_or(slots.len().min(RUN / 4));
                    if slots[..n].iter().all(|&s| on_disk(s)) {
                        fetch(lo, lo + n as u64, None);
                    } else {
                        slots[..n].iter().for_each(|&s| load(s));
                    }
                    slots.drain(..n);
                }
                let mut ok = true;
                crate::proc::each_pagetable(|pt| {
                    if pt.id() == id {
                        ok = pt.swap_in_area(i, va, next.unwrap_or(usize::MAX)).is_ok();
                    }
                });
                if !ok {
                    return Err(-ENOMEM);
                }
                if crate::signal::deliverable(crate::proc::current()) {
                    return Err(-EINTR);
                }
                let Some(n) = next else { break };
                va = n;
            }
        }
        // 1 周するあいだに fork したものは、もう 1 周。減らなくなったら (終わりかけのプロセスのもの)、すこし待って
        same = if used() == last { same + 1 } else { 0 };
        last = used();
        if same > 100 {
            return Err(-ENOMEM);
        }
        if same > 0 {
            crate::proc::sleep_killable_until(0, crate::timer::ticks_after(10_000_000))?;
        }
    }
    Ok(())
}

/// swapoff: 追い出したページをぜんぶ読み戻してから外す
pub fn off(src: &Source) -> Result<(), i64> {
    let i = areas().iter().position(|a| a.as_ref().is_some_and(|a| a.key == key(src) && !a.draining)).ok_or_else(|| crate::why::inval())?;
    let a = areas()[i].as_mut().unwrap();
    (a.draining, a.give_up) = (true, false);
    let r = unuse(i);
    let a = areas()[i].as_mut().unwrap();
    if r.is_err() {
        a.draining = false;
        return r;
    }
    if let Some(f) = swap_file(a) {
        f.set_swapfile(false);
    }
    areas()[i] = None;
    Ok(())
}

/// 空いているスロットを 1 つ (参照 1)。どこにもなければ None
pub fn alloc() -> Option<Slot> {
    for (i, a) in areas().iter_mut().enumerate() {
        let Some(a) = a else { continue };
        if a.draining || a.broken || a.used >= a.size {
            continue;
        }
        let n = a.refs.len();
        for k in 0..n {
            let s = (a.next + k) % n;
            if a.refs[s] == 0 {
                a.refs[s] = 1;
                a.used += 1;
                a.next = s + 1;
                return Some((i as u64) << 32 | s as u64);
            }
        }
    }
    None
}

/// スロットを共有する人が増える (fork)
pub fn dup(slot: Slot) {
    if let Some(r) = area(slot).and_then(|a| a.refs.get_mut(slot as u32 as usize)) {
        if *r != BAD && *r < BAD - 1 {
            *r += 1;
        }
    }
}

/// スロットの共有をやめる。だれも使わなくなったら空きに
pub fn free(slot: Slot) {
    let Some(a) = area(slot) else { return };
    let Some(r) = a.refs.get_mut(slot as u32 as usize) else { return };
    if *r == 0 || *r == BAD {
        return;
    }
    *r -= 1;
    // のこりが置き場だけなら、もうだれも読まない (ディスクが触っているあいだは、それが終わってから: done)
    if *r == 1
        && !CACHE.get().is_empty()
        && let Some(h) = CACHE.get().get(&slot)
        && !matches!(h.state, State::Writing | State::Reading)
    {
        return forget(slot);
    }
    if *r == 0 {
        a.used -= 1;
        // だれも使わなくなった: 入れものの memory.swap.current から外す (Linux の mem_cgroup_uncharge_swap)
        if let Some(o) = a.owner.get_mut(slot as u32 as usize) {
            crate::memcg::uncharge_swap(core::mem::take(o));
        }
    }
}

/// 追い出すページの持ち主の入れもの s に、スロットを charge する (Linux の mem_cgroup_try_charge_swap)。memory.swap.max を
/// こえるなら false (追い出さない)
pub fn charge(slot: Slot, s: u16) -> bool {
    if s == 0 {
        return true;
    }
    let Some(o) = area(slot).and_then(|a| a.owner.get_mut(slot as u32 as usize)) else { return true };
    if !crate::memcg::try_charge_swap(s) {
        return false;
    }
    *o = s;
    true
}

const SECTORS: u64 = (PGSIZE / SECTOR) as u64;

/// 区画の中で、page 番目のページのはじめのセクタ
fn sector_of_page(a: &Area, page: u64) -> u64 {
    if a.map.is_empty() {
        return page * SECTORS;
    }
    let i = a.map.partition_point(|&(p, _, _)| p <= page);
    let (p, s, _) = a.map[i.saturating_sub(1)];
    s + (page - p) * SECTORS
}

fn sector_of(a: &Area, slot: Slot) -> u64 {
    sector_of_page(a, slot as u32 as u64)
}

/// スワップから読んだページと書いたページの数 (/proc/vmstat の pswpin、pswpout)
pub static PSWPIN: AtomicU64 = AtomicU64::new(0);
pub static PSWPOUT: AtomicU64 = AtomicU64::new(0);
/// 先読みしたページの数と、そのうち使われたもの (swap_ra、swap_ra_hit)
pub static RA: AtomicU64 = AtomicU64::new(0);
pub static RA_HIT: AtomicU64 = AtomicU64::new(0);

/// スロットからページ (カーネルの仮想アドレス) へ、眠らずに読む (置き場にないもの: find)
pub fn read(slot: Slot, page: *mut u8) -> Result<(), i64> {
    PSWPIN.fetch_add(1, Relaxed);
    let a = area(slot).ok_or_else(|| crate::why::inval())?;
    let buf = unsafe { core::slice::from_raw_parts_mut(page, PGSIZE) };
    block::read_now(&a.part, sector_of(a, slot), buf)
}

/// 追い出す余地があるか (swapoff の途中でない区画に空きがある)
pub fn has_room() -> bool {
    areas().iter().flatten().any(|a| !a.draining && !a.broken && a.used < a.size)
}

// ---- 置き場 (Linux の swap cache) ----

/// 置き場に 1 つ。スロットの参照を 1 つふやし、ページの参照は渡してもらう
fn hold(slot: Slot, page: *mut u8, state: State) {
    dup(slot);
    if let Some(h) = CACHE.get().insert(slot, Held { page, state, ahead: false }) {
        println!("swap: slot {:#x} was held already", slot);
        kalloc::put(h.page);
        free(slot);
    }
}

/// 置き場から消す (ディスクが触っていないもの)
fn forget(slot: Slot) {
    let Some(h) = CACHE.get().remove(&slot) else { return };
    if matches!(h.state, State::Queued | State::Writing) && OUT.fetch_sub(1, Relaxed) == 1 {
        crate::proc::wakeup(done_chan());
    }
    kalloc::put(h.page);
    free(slot);
}

/// ディスクが slot を触りおわった
fn done(slot: Slot, next: Option<State>) {
    let alone = area(slot).and_then(|a| a.refs.get(slot as u32 as usize)).is_none_or(|&r| r <= 1);
    let Some(h) = CACHE.get().get_mut(&slot) else { return };
    let Some(next) = next.filter(|_| !alone) else { return forget(slot) };
    if h.state == State::Writing {
        OUT.fetch_sub(1, Relaxed);
    }
    h.state = next;
    if next == State::Ready {
        READY.get().push_back(slot);
        if READY.get().len() > READY_MAX {
            shrink(1);
        }
    }
}

/// いま追い出してよい数
pub fn room() -> usize {
    ROOM.saturating_sub(OUT.load(Relaxed))
}

/// もうすぐ空く (書き終わるのを待っている) ページの数
pub fn leaving() -> usize {
    OUT.load(Relaxed)
}

/// 追い出すページ (もうだれも写していない) を渡す。あとで kick を
pub fn put(slot: Slot, page: *mut u8) {
    // 入れものからは、もう外す (スロットのほうに charge してある)
    crate::memcg::freed(kalloc::page_index(page));
    OUT.fetch_add(1, Relaxed);
    hold(slot, page, State::Queued);
}

/// kswapd を 1 人起こす。その人が、書くものを 1 つ取ったら、もう 1 人を (書くものがなければ、そこで止まる)
pub fn kick() {
    crate::proc::wakeup_one(work_chan());
}

/// 追い出しているものが書き終わるのを、すこし待つ (何も借りていないところから。眠る)。待つものがないか、殺されたなら false
pub fn wait_out() -> bool {
    if OUT.load(Relaxed) == 0 {
        return false;
    }
    kick();
    let _s = crate::proc::memstall();
    crate::proc::sleep_killable_until(done_chan(), crate::timer::ticks() + crate::timer::HZ / 10).is_ok()
}

/// だれかを殺す前に: swapoff の途中なら、やめてもらう (Linux の oom_origin は、swapoff をしている人を先に殺す)。やめる途中なら true
pub fn give_up() -> bool {
    let mut any = false;
    for a in areas().iter_mut().flatten().filter(|a| a.draining) {
        (a.give_up, any) = (true, true);
    }
    any
}

/// 眠れないところで足りないとき: 書くのを待っているものを want 枚くらいまで、その場で書いて空ける。空けた数
pub fn push_now(want: usize) -> usize {
    let mut n = 0;
    while n < want {
        let Some((&slot, h)) = CACHE.get().iter().find(|(_, h)| h.state == State::Queued) else { break };
        let Some(a) = area(slot) else { break };
        // SAFETY: ページは置き場のもの。大きなロックを放さないので、とちゅうで消えない
        let r = block::write_now(&a.part, sector_of(a, slot), unsafe { core::slice::from_raw_parts(h.page, PGSIZE) });
        PSWPOUT.fetch_add(1, Relaxed);
        wrote(slot, r);
        n += r.is_ok() as usize;
    }
    n
}

/// 書き終わった slot の始末
fn wrote(slot: Slot, r: Result<(), i64>) {
    let Err(e) = r else { return done(slot, None) };
    if let Some(a) = area(slot).filter(|a| !a.broken) {
        println!("swap: {}: write error {} at page {}: no more pages go there", a.name, e, slot as u32);
        a.broken = true;
    }
    if let Some(h) = CACHE.get().get_mut(&slot).filter(|h| h.state == State::Queued) {
        h.state = State::Writing;
    }
    done(slot, Some(State::Failed));
}

/// 次に書く、つづいたスロット (場所もつづいているもの) を Writing にして
fn next_run() -> Option<(Part, u64, Vec<(Slot, *mut u8)>)> {
    let (c, hand) = (CACHE.get(), *HAND.get());
    let first = c.range(hand..).chain(c.range(..hand)).find(|(_, h)| h.state == State::Queued).map(|(&s, _)| s)?;
    let a = area(first)?;
    let sector = sector_of(a, first);
    let mut run = Vec::new();
    for (k, (&s, h)) in (0..RUN as u64).zip(c.range_mut(first..)) {
        if s != first + k || h.state != State::Queued || sector_of(a, s) != sector + k * SECTORS {
            break;
        }
        h.state = State::Writing;
        run.push((s, h.page));
    }
    *HAND.get() = first + run.len() as u64;
    Some((a.part, sector, run))
}

extern "C" fn kswapd() -> ! {
    loop {
        let Some((part, sector, run)) = next_run() else {
            crate::proc::sleep_nointr(work_chan());
            continue;
        };
        kick();
        let pages: Vec<*mut u8> = run.iter().map(|r| r.1).collect();
        let r = block::write_pages_wait(&part, sector, &pages, PGSIZE);
        PSWPOUT.fetch_add(run.len() as u64, Relaxed);
        for &(slot, _) in &run {
            wrote(slot, r);
        }
        crate::proc::wakeup(done_chan());
    }
}

/// 置き場にある slot のページと、それをそのまま自分のものにしてよいか (ほかに slot を使う人がいない)
pub fn find(slot: Slot) -> Option<(*mut u8, bool)> {
    let h = CACHE.get().get_mut(&slot).filter(|h| h.state != State::Reading)?;
    if core::mem::take(&mut h.ahead) {
        RA_HIT.fetch_add(1, Relaxed);
        if let Some(p) = crate::proc::try_current() {
            p.swapin.hits += 1;
        }
    }
    Some((h.page, area(slot)?.refs.get(slot as u32 as usize)? == &2))
}

/// 読んだまま写していないページを、古いものから n 枚まで捨てる。捨てた数
pub fn shrink(n: usize) -> usize {
    let mut gone = 0;
    while gone < n {
        let Some(slot) = READY.get().pop_front() else { break };
        if CACHE.get().get(&slot).is_some_and(|h| h.state == State::Ready) {
            forget(slot);
            gone += 1;
        }
    }
    gone
}

/// 置き場のページの数 (/proc/meminfo の SwapCached)
pub fn cached() -> usize {
    CACHE.get().len()
}

/// 使っているスロットで、置き場にない (中身はディスクだけ) か
fn on_disk(s: Slot) -> bool {
    area(s).and_then(|a| a.refs.get(s as u32 as usize)).is_some_and(|&r| r != 0 && r != BAD) && !CACHE.get().contains_key(&s)
}

/// ディスクの上で、1 つ前のスロットのすぐうしろか
fn follows(s: Slot) -> bool {
    s as u32 > 0 && area(s).is_some_and(|a| sector_of(a, s) == sector_of(a, s - 1) + SECTORS)
}

/// slot といっしょに読むかたまりのページの数 (Linux の swapin_nr_pages)。先読みしたものが使われていれば広げ、使われていなければ、前に読んだ
/// ものの隣りなら 2 つ、飛び飛びなら 1 つだけ。急には縮めない。Linux は機械に 1 つ (回らないディスクなら、VMA ごと) の覚えで、
/// ここではスレッドごと: 前は、いつも 8 つ読んだので、飛び飛びにさわる人は、使わないページを 7 つずつ読んでは捨てた
fn window(slot: Slot) -> u64 {
    let most = 1u32 << PAGE_CLUSTER.load(Relaxed).min(5);
    let w = &mut crate::proc::current().swapin;
    let hits = core::mem::take(&mut w.hits);
    let n = match hits {
        0 if w.prev.iter().any(|&p| p.abs_diff(slot) == 1) => 2,
        0 => 1,
        h => (h + 2).next_power_of_two().max(4),
    };
    w.prev.rotate_right(1);
    w.prev[0] = slot;
    w.win = n.min(most).max((w.win / 2).min(most));
    w.win as u64
}

/// slot を、眠って待って置き場に読む (何も借りていないところから。フォルトの前に)。足りていれば、まわりのスロットも
/// (Linux の swap_cluster_readahead)。読めなければ何もしない: フォルトがまた読んで、しくじりを知る
pub fn load(slot: Slot) {
    let _s = crate::proc::memstall();
    while let Some(h) = CACHE.get().get(&slot) {
        let end = crate::timer::ticks() + crate::timer::HZ;
        if h.state != State::Reading || crate::proc::as_io(|| crate::proc::sleep_killable_until(done_chan(), end)).is_err() {
            return;
        }
    }
    if !on_disk(slot) {
        return;
    }
    let (mut lo, mut hi) = (slot, slot + 1);
    let n = window(slot);
    if n > 1 && kalloc::nfree() > kalloc::wmark_high() + n as usize {
        while lo % n != 0 && on_disk(lo - 1) && follows(lo) {
            lo -= 1;
        }
        while hi % n != 0 && on_disk(hi) && follows(hi) {
            hi += 1;
        }
    }
    fetch(lo, hi, Some(slot));
}

/// load の、置くページを渡してもらうもの (メモリが足りなくて、load がページをとれなかったとき)。読めなければ Err
pub fn load_to(slot: Slot, page: *mut u8) -> Result<(), i64> {
    let Some(a) = area(slot).filter(|_| on_disk(slot)) else {
        // ほかの人が読んだか、もう使っていない
        kalloc::put(page);
        return Ok(());
    };
    let (part, sector) = (a.part, sector_of(a, slot));
    // (読んでいるあいだに置き場から消えても、ページはなくならないように)
    kalloc::get(page);
    hold(slot, page, State::Reading);
    // SAFETY: 参照を持っていて、読みおわるまでだれも見ない (State::Reading)
    let r = block::read_sleep(&part, sector, unsafe { core::slice::from_raw_parts_mut(page, PGSIZE) });
    PSWPIN.fetch_add(1, Relaxed);
    done(slot, r.is_ok().then_some(State::Ready));
    kalloc::put(page);
    crate::proc::wakeup(done_chan());
    r
}

/// [lo, hi) のスロット (どれも on_disk で、ディスクの上でつづいている) を、眠って待って置き場に読む。want があれば、ほかは先読み
fn fetch(lo: Slot, hi: Slot, want: Option<Slot>) {
    let Some(a) = area(lo) else { return };
    let mut buf: Vec<u8> = Vec::new();
    if buf.try_reserve_exact((hi - lo) as usize * PGSIZE).is_err() {
        return;
    }
    buf.resize((hi - lo) as usize * PGSIZE, 0);
    for s in lo..hi {
        let Some(page) = kalloc::alloc() else {
            // 足りなければ、読む前に、置いたものを消す
            (lo..s).for_each(forget);
            return;
        };
        hold(s, page, State::Reading);
        if want.is_some_and(|w| w != s)
            && let Some(h) = CACHE.get().get_mut(&s)
        {
            h.ahead = true;
        }
    }
    if want.is_some() {
        RA.fetch_add(hi - lo - 1, Relaxed);
    }
    let (part, sector) = (a.part, sector_of(a, lo));
    let r = block::read_sleep(&part, sector, &mut buf);
    PSWPIN.fetch_add(hi - lo, Relaxed);
    for (s, b) in (lo..hi).zip(buf.chunks(PGSIZE)) {
        if let Some(h) = CACHE.get().get(&s) {
            // SAFETY: ページは置き場のもので、b は 1 ページ
            unsafe { core::ptr::copy_nonoverlapping(b.as_ptr(), h.page, PGSIZE) };
        }
        done(s, r.is_ok().then_some(State::Ready));
    }
    crate::proc::wakeup(done_chan());
}

/// core の入り口 (vm::Swap) につなぐもの (main.rs)
pub struct Ops;

pub static OPS: Ops = Ops;

/// swapon と swapoff (main.rs が syscall::register で置く。Linux の COND_SYSCALL(swapon))
pub const SYSCALLS: &[u64] = {
    use crate::syscall::nr::*;
    &[SWAPON, SWAPOFF]
};

pub fn sys(n: u64, a: &[u64; 6]) -> Result<i64, i64> {
    let (src, name) = source(a[0] as usize)?;
    if n == crate::syscall::nr::SWAPON { on(src, name) } else { off(&src) }.map(|_| 0)
}

/// swapon / swapoff の path: ブロックデバイスのノード (区画を引く。ない装置は ENXIO。名前は区画の名前) か、ふつうの
/// ファイル (名前はパス)
fn source(pathp: usize) -> Result<(Source, String), i64> {
    use crate::cred;
    use crate::vfs;
    if !cred::current().capable(cred::CAP_SYS_ADMIN) {
        return Err(-cred::EPERM);
    }
    let path = crate::sysfile::user_str(pathp)?;
    let (at, ino) = crate::sysfile::at_full(crate::sysfile::AT_FDCWD, &path, 0)?;
    match ino.meta().mode & vfs::S_IFMT {
        vfs::S_IFBLK => {
            let (ma, mi) = crate::fs::dev_of(&ino).ok_or_else(|| crate::why::inval())?;
            let p = block::part_of_dev(ma, mi).ok_or(-6)?;
            let n = block::part_name(&p);
            Ok((Source::Part(p), n))
        }
        vfs::S_IFREG => {
            let name = if path.starts_with('/') { path } else { alloc::format!("/{}/{}", crate::home::plain(&crate::proc::current().files().cwd()), path).replace("//", "/") };
            let f = crate::file::new(crate::file::Kind::Inode(ino.clone(), crate::home::Spot::new(at)), crate::file::O_RDWR);
            Ok((Source::File(ino, f), name))
        }
        _ => Err(crate::why::inval()),
    }
}

impl crate::vm::Swap for Ops {
    fn alloc(&self) -> Option<Slot> {
        alloc()
    }
    fn dup(&self, slot: Slot) {
        dup(slot);
    }
    fn free(&self, slot: Slot) {
        free(slot);
    }
    fn charge(&self, slot: Slot, s: u16) -> bool {
        charge(slot, s)
    }
    fn read(&self, slot: Slot, page: *mut u8) -> Result<(), i64> {
        read(slot, page)
    }
    fn put(&self, slot: Slot, page: *mut u8) {
        put(slot, page);
    }
    fn kick(&self) {
        kick();
    }
    fn room(&self) -> usize {
        room()
    }
    fn leaving(&self) -> usize {
        leaving()
    }
    fn wait_out(&self) -> bool {
        wait_out()
    }
    fn give_up(&self) -> bool {
        give_up()
    }
    fn push_now(&self, want: usize) -> usize {
        push_now(want)
    }
    fn find(&self, slot: Slot) -> Option<(*mut u8, bool)> {
        find(slot)
    }
    fn shrink(&self, n: usize) -> usize {
        shrink(n)
    }
    fn load(&self, slot: Slot) {
        load(slot);
    }
    fn load_to(&self, slot: Slot, page: *mut u8) -> Result<(), i64> {
        load_to(slot, page)
    }
    fn has_room(&self) -> bool {
        has_room()
    }
    fn totals(&self) -> (usize, usize) {
        totals()
    }
}

/// (全体のページ数, 空いているページ数)
pub fn totals() -> (usize, usize) {
    areas().iter().flatten().fold((0, 0), |(t, f), a| (t + a.size, f + a.size - a.used))
}

/// 区画 p をスワップに使っているか (block.rs: 使っている区画は捨てない)
pub fn uses_part(p: &crate::block::Part) -> bool {
    areas().iter().flatten().any(|a| a.file.is_none() && (a.part.disk, a.part.num) == (p.disk, p.num))
}

/// /proc/swaps
pub fn proc_swaps() -> String {
    let mut s = String::from("Filename\t\t\t\tType\t\tSize\t\tUsed\t\tPriority\n");
    for (i, a) in areas().iter().enumerate() {
        let Some(a) = a else { continue };
        s.push_str(&alloc::format!(
            "{:<40}{}\t{}\t\t{}\t\t-{}\n",
            a.name,
            if a.file.is_some() { "file\t" } else { "partition" },
            a.size * PGSIZE / 1024,
            a.used * PGSIZE / 1024,
            i + 2
        ));
    }
    s
}
