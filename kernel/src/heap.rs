// カーネルヒープ: bss 上の固定領域 (と、メモリに合わせて足したもの) を切り分ける。空きの管理は TLSF (tlsf.rs:
// 取るのも返すのも O(1))。ここはロック、使っている量の数え、どこで取ったか (heap trace)、それから足りないとき
// (足す、捨てる、耐えるところには null、予備と oom.rs: 下の「足りないとき」)
use crate::cell::{PerCpu, Raw};
use crate::spinlock::SpinLock;
use crate::tlsf::{self, Tlsf};
use core::alloc::{GlobalAlloc, Layout};
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};

/// 使っているバイト (ヘッダこみ)、いちばん多かったとき、取れなかった回数 (/proc/ai/heap)。USED と PEAK を変えるのは HEAP の
/// ロックを持っているときだけなので、読んで書くだけ (fetch_add のような読み書きの命令は TCG で重い)
static USED: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static FAILS: AtomicUsize = AtomicUsize::new(0);

// ---- どこで取ったか (調べもの用。/proc/ai/ctl に heap trace on) ----
// 取ったところの呼び出し (フレームポインタで 6 段) ごとに、いま持っているバイトと数を数える。
// どの場所のものかは、ブロックのヘッダの 2 語目 (ふだんは空き) に番号 + 1 を書いておき、返すときに引く

const SITES: usize = 512;
const DEPTH: usize = 6;

#[derive(Clone, Copy)]
struct Site {
    at: [usize; DEPTH],
    bytes: usize,
    count: usize,
}

/// HEAP のロックの中で取る (HEAP → SITE の順)
static SITE: SpinLock<[Site; SITES]> = SpinLock::new([Site { at: [0; DEPTH], bytes: 0, count: 0 }; SITES]);
pub static TRACE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// heap poison (調べもの用。/proc/ai/ctl に heap poison on): 返したブロックの中身を POISON_BYTE で埋める。返したものを
/// あとで読むと 0x6b6b… の番地で落ちるので、古いものを持っているのはだれかがわかる (Linux の slub_debug=P)
pub static POISON: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// 埋めたブロックの終わりの 8 バイト (poison_check は、これのあるものだけ見る: poison を途中で on にしても、その前に
/// 返したものをまちがえない)
const POISON_MAGIC: u64 = 0x6b6b_4652_4545_446b;
static UAF_REPORTS: AtomicUsize = AtomicUsize::new(0);

/// 調べもの用のとりおき (/proc/ai/ctl に heap quarantine SIZE。0 で切る): poison のあいだ、中身が SIZE バイトのブロックは
/// 返さずに埋めてとりおき (QUAR_N こまで。あふれたら古いものから返す)、大きなロックを取ったとき・放すときに頭の 16 バイト
/// (Rc なら strong と weak の数) が変わっていないかを見る。返したあとに書いた人を、そのロックを持っていたものとして
/// つかまえる (放すときに見つかれば、そのロックを持っていたシステムコール。取るときなら、ロックの外で書かれた)
static QUAR_SIZE: AtomicUsize = AtomicUsize::new(0);
const QUAR_N: usize = 2048;

pub fn quarantine(size: usize) {
    QUAR_SIZE.store(round(size), Relaxed);
}
struct Quar {
    at: usize,
    blocks: [usize; QUAR_N],
    freed: [[usize; DEPTH]; QUAR_N],
}
static QUAR: crate::spinlock::SpinLock<Quar> = crate::spinlock::SpinLock::new(Quar { at: 0, blocks: [0; QUAR_N], freed: [[0; DEPTH]; QUAR_N] });

/// とりおきに入れる。いっぱいなら古いものを返す (TLSF へ)
fn quar_put(p: *mut u8, layout: Layout) -> bool {
    let qs = QUAR_SIZE.load(Relaxed);
    if qs == 0 || round(layout.size()) != qs || !POISON.load(Relaxed) {
        return false;
    }
    let bt = callers_from(0);
    let old = {
        let mut q = QUAR.lock();
        let i = q.at % QUAR_N;
        let old = q.blocks[i];
        q.blocks[i] = p as usize;
        q.freed[i] = bt;
        q.at += 1;
        old
    };
    if old != 0 {
        unsafe {
            let b = (old as *mut u8).sub(HDR);
            let mut h = HEAP.lock();
            let size = tlsf::block_size(b);
            USED.store(USED.load(Relaxed) - size, Relaxed);
            h.free(b);
        }
    }
    true
}

/// とりおきの頭 16 バイトを見る。tag はいま見ているところ (lock / unlock)
#[inline]
pub fn quar_check(tag: &str) {
    if QUAR_SIZE.load(Relaxed) != 0 {
        quar_scan(tag);
    }
}

#[cold]
fn quar_scan(tag: &str) {
    let q = QUAR.lock();
    for i in 0..QUAR_N {
        let p = q.blocks[i];
        if p == 0 {
            continue;
        }
        let (a, b) = unsafe { (*(p as *const u64), *((p + 8) as *const u64)) };
        if a != 0x6b6b_6b6b_6b6b_6b6b || b != 0x6b6b_6b6b_6b6b_6b6b {
            if UAF_REPORTS.fetch_add(1, Relaxed) < 8 {
                let me = crate::proc::cur_index().map(|_| crate::proc::current());
                let (pid, sys) = me.as_ref().map_or((0, (0, 0, 0)), |p| (p.pid, p.last_sys));
                let comm = me.as_ref().map(|p| p.comm).unwrap_or([0; 16]);
                // openat なら、そのパス (いまのプロセスのメモリから)
                let mut name = [0u8; 120];
                let read = sys.0 == 56 && me.as_ref().is_some_and(|p| p.mm.as_ref().is_some_and(|m| m.get().pt.copy_in_nofault(sys.2 as usize, &mut name)));
                let path = if read { core::str::from_utf8(name.split(|&c| c == 0).next().unwrap_or(&[])).unwrap_or("?") } else { "" };
                let du = crate::vm::DROPPED_UNMAPPED[crate::smp::id()].load(Relaxed);
                crate::println!("heap: quarantine hit at {} on cpu {}: block {:#x} words {:#x} {:#x}; pid {} ({}) last syscall {:?} path {:?}; unmapped file vmas dropped in this hold {}; freed by {:x?}", tag, crate::smp::id(), p, a, b, pid, core::str::from_utf8(&comm).unwrap_or("?").trim_end_matches('\0'), sys, path, du, q.freed[i]);
            }
            unsafe {
                *(p as *mut u64) = 0x6b6b_6b6b_6b6b_6b6b;
                *((p + 8) as *mut u64) = 0x6b6b_6b6b_6b6b_6b6b;
            }
        }
    }
}

/// 置き場から取りなおすブロック (中身の頭 p、中身の大きさ size) が、返したときのしるしのままか。ちがえば、どこがどう
/// 変わったかと、返した人 (+16 に書いた呼び出し) を出す (返したあとに書いた人: 古い Rc の数など)
fn poison_check(p: *mut u8, size: usize) {
    // 埋めたときの終わりのしるしのあるものだけ (呼び出しを書いたので、64 + 8 バイトから)
    if size < 72 || unsafe { *(p.add(size - 8) as *const u64) } != POISON_MAGIC {
        return;
    }
    let d = unsafe { core::slice::from_raw_parts(p, size - 8) };
    let bt_end = 16 + 8 * DEPTH;
    for (i, &b) in d.iter().enumerate() {
        if (16..bt_end).contains(&i) || b == POISON_BYTE {
            continue;
        }
        if UAF_REPORTS.fetch_add(1, Relaxed) < 8 {
            let w = i & !7;
            let word = if w + 8 <= size { u64::from_le_bytes(d[w..w + 8].try_into().unwrap()) } else { 0 };
            let mut freed = [0usize; DEPTH];
            for (k, f) in freed.iter_mut().enumerate() {
                *f = usize::from_le_bytes(d[16 + 8 * k..24 + 8 * k].try_into().unwrap());
            }
            crate::println!("heap: write after free: block {:#x} size {} at +{} word {:#x}; freed by {:x?}; now by {:x?}", p as usize, size, i, word, freed, callers());
        }
        return;
    }
}
pub const POISON_BYTE: u8 = 0x6b;

/// 呼び出し 6 段 (調べもの用: kalloc の page poison が、返した人を覚える)
// [lockless]
pub fn backtrace() -> [usize; DEPTH] {
    callers()
}

/// 呼び出し (alloc 自身の 2 段は飛ばす)
// [lockless]
fn callers() -> [usize; DEPTH] {
    callers_from(2)
}

/// フレームポインタをたどる。いちばん外の箱 (入口) の前の値は、ユーザーのレジスタそのもの: カーネルのスタックの中だけを読む
#[inline(never)]
// [lockless]
pub fn callers_from(skip0: usize) -> [usize; DEPTH] {
    let mut at = [0; DEPTH];
    let mut fp = crate::arch::frame_pointer();
    let mut i = 0;
    let mut skip = skip0;
    while i < DEPTH && fp % 16 == 0 && crate::memlayout::is_stack(fp, 16) {
        let (next, lr) = unsafe { (*(fp as *const usize), *((fp + 8) as *const usize)) };
        if lr == 0 {
            break;
        }
        if skip > 0 {
            skip -= 1;
        } else {
            at[i] = lr;
            i += 1;
        }
        if next <= fp {
            break;
        }
        fp = next;
    }
    at
}

/// HEAP のロックを持って呼ぶ。番号 + 1 (いっぱいなら 0)
fn site_add(bytes: usize) -> usize {
    let at = callers();
    let mut t = SITE.lock();
    let mut free = None;
    for (i, s) in t.iter_mut().enumerate() {
        if s.count > 0 && s.at == at {
            s.bytes += bytes;
            s.count += 1;
            return i + 1;
        }
        if s.count == 0 && free.is_none() {
            free = Some(i);
        }
    }
    let Some(i) = free else { return 0 };
    t[i] = Site { at, bytes, count: 1 };
    i + 1
}

fn site_sub(id: usize, bytes: usize) {
    if id == 0 || id > SITES {
        return;
    }
    let mut t = SITE.lock();
    let s = &mut t[id - 1];
    s.bytes = s.bytes.saturating_sub(bytes);
    s.count = s.count.saturating_sub(1);
}

/// heap check: 空きの管理の決まり (つながり、印、リスト、ビット) を確かめて kmsg に。ブロックをみなたどるので、
/// ロックを持ったままになる (数万のブロックで数 ms)
pub fn check() {
    let r = unsafe { HEAP.lock().check().and_then(|_| RESERVE.lock().check()).and_then(|_| ASIDE.lock().check()) };
    match r {
        Ok(()) => crate::println!("heap: check ok"),
        Err(e) => crate::println!("heap: check FAILED: {}", e),
    }
}

/// heap trace on|off|reset
pub fn trace(on: bool) {
    // 置き場のブロックは取ったところの番号を持たないので、この CPU の分は返しておく (ほかの CPU の分は、使われるまで残る)
    pcpu_drain();
    let _h = HEAP.lock();
    TRACE.store(on, Relaxed);
}

/// /proc/ai/heap に足す: heap trace on のあいだ、いま持っているバイトの多い場所 20 (1 行 1 つ)
pub fn sites_json(out: &mut alloc::string::String) {
    if !TRACE.load(Relaxed) {
        return;
    }
    let mut top: [(usize, usize, [usize; DEPTH]); 20] = [(0, 0, [0; DEPTH]); 20];
    {
        let t = SITE.lock();
        for s in t.iter() {
            if s.count == 0 {
                continue;
            }
            if let Some(m) = (0..top.len()).min_by_key(|&k| top[k].0) {
                if s.bytes > top[m].0 {
                    top[m] = (s.bytes, s.count, s.at);
                }
            }
        }
    }
    top.sort_by(|a, b| b.0.cmp(&a.0));
    for (bytes, count, at) in top.iter().filter(|t| t.0 > 0) {
        let at: alloc::vec::Vec<alloc::string::String> = at.iter().filter(|&&a| a != 0).map(|a| alloc::format!("\"{:#x}\"", a)).collect();
        out.push_str(&alloc::format!("{{\"bytes\":{},\"count\":{},\"at\":[{}]}}\n", bytes, count, at.join(",")));
    }
}

/// ヒープの大きさ (起動のときに RAM に合わせて決まる) と、いま使っているバイト
/// (ほかが混みぐあいを見て減らすため: ページキャッシュの表など)
static TOTAL: AtomicUsize = AtomicUsize::new(HEAP_SIZE);
pub fn size() -> usize {
    TOTAL.load(Relaxed)
}
// [lockless]
pub fn used() -> usize {
    USED.load(Relaxed)
}

/// (大きさ, 使っている, いちばん多かった, 空きのかたまりの数, 空きのいちばん大きなかたまり, 空きの全部, 取れなかった回数)。
/// どれもバイト (数のほかは)。/proc/ai/mem
pub fn stats() -> (usize, usize, usize, usize, usize, usize, usize) {
    let (n, big, free) = HEAP.lock().stats();
    (size(), USED.load(Relaxed), PEAK.load(Relaxed), n, big, free, FAILS.load(Relaxed))
}

const HEAP_SIZE: usize = 32 * 1024 * 1024;
const ALIGN: usize = 16;

#[repr(C, align(16))]
struct Area([u8; HEAP_SIZE]);

/// 起動のときの区画 (番地を TLSF に渡すだけ)
static AREA: Raw<Area> = Raw::new(Area([0; HEAP_SIZE]));

static HEAP: SpinLock<Tlsf> = SpinLock::new(Tlsf::new());

// ---- 足りないとき ----
// ふつうの道 (HEAP の TLSF) で取れなければ、順に:
//   1. 足す (grow): 続いた空きページ (kalloc::take_contiguous。buddy なので、返ってきたページもまとめなおしてある)
//      を区画として足す (GROW_CHUNK ずつ。上限は RAM の 1/4: max_total)。たいていはこれで足りる。前は起動のときに
//      決めた大きさ (RAM の 1/32) で、それを使いきると panic だった
//   2. 捨てる (shrink): だれも写していないページキャッシュのページを捨てる (表の分がヒープに戻り、ページは kalloc へ。
//      そこでまとまって続いた空きができるかもしれないので、もう一度足しにいく)
//   3. それでもなければ、耐えるところ (heap::fallible の区間の中: read/write の入れ物など、取れなければ ENOMEM を
//      返せるところ) には null (Vec::try_reserve が Err になる)
//   4. 耐えないところ (Vec::push など。Rust の既定は null で panic) には、128 KiB より大きければ、まず大きなもののための取りおき
//      (ASIDE) から: RAM が空いていても、長く動かして割れると、続いた場所だけがない。だれのせいでもないので、だれも終わらせない
//   5. それもなければ、予備 (RESERVE) から (大きなものは、先に、上限を少しこえて足した区画から: grow_over) 渡して EMERGENCY を立てる。
//      次のシステムコールの入り口で oom.rs が、いちばん多く持っているプロセスを終わらせて空ける (alloc の中では
//      殺せない: カーネルの表を変えている途中かもしれない)。予備もなければ null で、そこで panic する
// 遅い道の中で取ろうとしたもの (捨てるときなど) は CPU ごとの RECLAIMING で見分けて、遅い道をくりかえさない。
// /proc/ai/ctl の fail ... heap は 3 を、fail ... oom は 4 を、わざと起こす (fail.rs)

/// 足すときのひとかたまり (足りなければ、要る分まで半分ずつ小さくして)
const GROW_CHUNK: usize = 8 * 1024 * 1024;
/// 予備: 耐えないところへの最後の分。ここに手をつけたら oom.rs
const RESERVE_SIZE: usize = 2 * 1024 * 1024;

#[repr(C, align(16))]
struct ReserveArea([u8; RESERVE_SIZE]);

static RESERVE_AREA: Raw<ReserveArea> = Raw::new(ReserveArea([0; RESERVE_SIZE]));
static RESERVE: SpinLock<Tlsf> = SpinLock::new(Tlsf::new());

/// 大きなもの (BIG より) のための取りおき: 起動のときに、続いたまま (aside_size)。(はじめの番地, 使っているバイト, 渡した回数)
static ASIDE: SpinLock<Tlsf> = SpinLock::new(Tlsf::new());
static ASIDE_START: AtomicUsize = AtomicUsize::new(0);
static ASIDE_USED: AtomicUsize = AtomicUsize::new(0);
static ASIDE_TAKEN: AtomicUsize = AtomicUsize::new(0);
const BIG: usize = RESERVE_SIZE / 16;

/// 取りおきの大きさ: RAM の 1/512 (64 MiB まで。1 MiB より小さくなるなら、なし)
fn aside_size() -> usize {
    let n = (crate::memlayout::ram_size() / 512).min(64 << 20) & !(crate::memlayout::PGSIZE - 1);
    if n < 1 << 20 { 0 } else { n }
}

/// 取りおきの (大きさ, 使っているバイト, 渡した回数)。/proc/ai/heap
pub fn aside() -> (usize, usize, usize) {
    (if ASIDE_START.load(Relaxed) == 0 { 0 } else { aside_size() }, ASIDE_USED.load(Relaxed), ASIDE_TAKEN.load(Relaxed))
}

/// 動かしたまま足したバイト、遅い道に来た回数、予備のいま使っているバイト、予備に手をつけた回数
static GROWN: AtomicUsize = AtomicUsize::new(0);
static RECLAIMS: AtomicUsize = AtomicUsize::new(0);
static RESERVE_USED: AtomicUsize = AtomicUsize::new(0);
static EMERGENCIES: AtomicUsize = AtomicUsize::new(0);
/// 予備に手をつけている (oom::check が次のシステムコールの入り口で見て、空いたら下ろす)
pub static EMERGENCY: AtomicBool = AtomicBool::new(false);
/// わざと (fail ... oom) 予備に手をつけた: ふつうの道に空きがあっても、oom::check は 1 度は殺す (その道を確かめるため)
pub static FORCED: AtomicBool = AtomicBool::new(false);
/// この CPU は遅い道の中 (その中で取ろうとしても、また遅い道へは行かない)
static RECLAIMING: [AtomicBool; crate::smp::MAXCPU] = [const { AtomicBool::new(false) }; crate::smp::MAXCPU];

/// ヒープの大きさの上限 (起動のときの分も、動かしたまま足す分も): RAM の 1/4
pub fn max_total() -> usize {
    (crate::memlayout::ram_size() / 4).max(HEAP_SIZE)
}

/// bss の 32 MiB に、メモリが多ければ (1/32 が 32 MiB をこえる分) まだ使っていないページの続いたかたまりを足す
/// (ページキャッシュの表、tmpfs、プロセスの地図などがメモリに比例してふえるので、決まった大きさでは
/// 大きなビルドで足りなくなった。2 GiB で 64 MiB、16 GiB で 512 MiB。足りなくなれば動かしたまま足す: grow)。
/// 予備 (RESERVE) もここで。足す分 (boot_extra) は kalloc::init がカーネルのすぐうしろから切り出したもの (p)
pub fn init(p: Option<*mut u8>) {
    unsafe {
        HEAP.lock().add_region(AREA.ptr() as *mut u8, HEAP_SIZE);
        RESERVE.lock().add_region(RESERVE_AREA.ptr() as *mut u8, RESERVE_SIZE);
    }
    let (extra, aside) = (more_size(), aside_size());
    let Some(p) = p.filter(|_| extra + aside > 0) else { return };
    unsafe {
        if aside > 0 {
            ASIDE.lock().add_region(p.add(extra), aside);
            ASIDE_START.store(p as usize + extra, Relaxed);
        }
        if extra > 0 {
            HEAP.lock().add_region(p, extra);
        }
    }
    TOTAL.store(HEAP_SIZE + extra, Relaxed);
}

/// 起動のときに bss の分に足すバイト (RAM の 1/32 が 32 MiB をこえる分。512 MiB まで)
fn more_size() -> usize {
    ((crate::memlayout::ram_size() / 32).clamp(HEAP_SIZE, 512 * 1024 * 1024) - HEAP_SIZE) & !(crate::memlayout::PGSIZE - 1)
}

/// 起動のときに切り出してもらう、続いたところ (足す分と、取りおき)
pub fn boot_extra() -> usize {
    more_size() + aside_size()
}

fn round(n: usize) -> usize {
    (n + ALIGN - 1) & !(ALIGN - 1)
}

/// 確保したブロックのヘッダ (1 語目は tlsf の大きさと印、2 語目は、だれが取ったかの札)。中身はそのあと
const HDR: usize = tlsf::ALIGN;

// ---- だれが取ったか ----
// ヘッダの 2 語目に、取ったときにこの CPU で走っていたものの札を書く: 箱 (memcg の番号。10 ビット)、uid の下の 21 ビット、プロセスの番号
// (32 ビット。使いまわさない)。カーネルのスレッドと割り込みの中は 0。ふだんは書くだけで、数えない。足りなくなったとき (oom.rs) に、
// ヒープを歩いて、いちばん多く取ったまま持っているものをさがす (hoard)。inotify の待ち行列、ソケットのメッセージ、メモリの領域のように、
// カーネルの中にだけためるものは rss に出ないので、rss で選ぶと、ためたものより先に、ふつうに使っているものが殺される

/// 2 語目が札でなく、取ったところの番号 (heap trace)
const SITE_BIT: usize = 1 << 63;
const UID_BITS: u32 = 21;

/// (箱, uid) の組: 札の上の半分
pub fn group(slot: u16, uid: u32) -> u32 {
    ((slot & 0x3ff) as u32) << UID_BITS | uid & ((1 << UID_BITS) - 1)
}

/// 札 word の箱の番号 (0 は、数えないもの: 根のもの、カーネルのもの、heap trace の番号)
#[inline]
fn slot(word: usize) -> u16 {
    if word & SITE_BIT != 0 { 0 } else { (word >> (32 + UID_BITS)) as u16 }
}

/// 使っているブロック b の札
#[inline]
unsafe fn word_of(b: *mut u8) -> &'static AtomicUsize {
    unsafe { AtomicUsize::from_ptr((b as *mut usize).add(1)) }
}

/// 取ったブロック (札はもうついている) を、その箱に数える
#[inline]
unsafe fn count(b: *mut u8, word: usize) {
    if slot(word) != 0 {
        crate::memcg::heap_add(slot(word), unsafe { tlsf::size_unlocked(b) });
    }
}

/// 返すブロックの札を外し、箱から引く。外した札 (heap trace の番号は、つけたまま)
#[inline]
unsafe fn unmark(b: *mut u8) -> usize {
    let at = unsafe { word_of(b) };
    let mut word = at.load(Relaxed);
    if slot(word) != 0 {
        // (箱が消えて、いま、親のものになるところかもしれない: adopt)
        word = at.swap(0, Relaxed);
        crate::memcg::heap_sub(slot(word), unsafe { tlsf::size_unlocked(b) });
    } else if word & SITE_BIT == 0 {
        at.store(0, Relaxed);
    }
    word
}

/// 使いまわすメモリ p (alloc で取ったところ) を、いま走っているもののに (used)、またはだれのものでもなく
pub unsafe fn hand(p: *mut u8, used: bool) {
    let b = unsafe { p.sub(HDR) };
    if unsafe { unmark(b) } & SITE_BIT == 0 && used {
        let word = tag();
        unsafe {
            word_of(b).store(word, Relaxed);
            count(b, word);
        }
    }
}

/// 箱の番号 s の札のブロックをみな、to[s] のものに (memcg.rs の reparent)。ブロックの数だけかかる
pub fn adopt(to: &[u16]) {
    let (heap, spare, aside) = (HEAP.lock(), RESERVE.lock(), ASIDE.lock());
    let mut f = |size: usize, at: &AtomicUsize| {
        let word = at.load(Relaxed);
        let (s, p) = (slot(word), to[slot(word) as usize]);
        if s != p && at.compare_exchange(word, word & !(0x3ff << (32 + UID_BITS)) | (p as usize) << (32 + UID_BITS), Relaxed, Relaxed).is_ok() {
            crate::memcg::heap_add(p, size);
            crate::memcg::heap_sub(s, size);
        }
    };
    unsafe {
        heap.each_used(&mut f);
        spare.each_used(&mut f);
        aside.each_used(&mut f);
    }
}

/// p のものの札 (カーネルのスレッドは 0)
fn tag_of(p: &crate::proc::Proc) -> usize {
    if p.kthread { 0 } else { (group(p.memcg, p.cred.uid) as usize) << 32 | p.tgid as usize }
}

/// この CPU で、いま取るものの札
#[inline]
fn tag() -> usize {
    let set = PCPU.get().set;
    if set == OWN { OPEN[crate::smp::id()].own.load(Relaxed) } else { set }
}

/// この CPU で、これから取るものの札を p のものに (スケジューラの切りかえ)。None はカーネル。common は、みなの覚えを作っている途中か
/// (眠るまえの commons)。切りかえる前の commons を返す
pub fn run_as(p: Option<&crate::proc::Proc>, common: u32) -> u32 {
    OPEN[crate::smp::id()].own.store(p.map_or(0, tag_of), Relaxed);
    let pc = PCPU.get();
    (pc.base, pc.set) = (OWN, if common == 0 { OWN } else { 0 });
    core::mem::replace(&mut pc.common, common)
}

/// 走っているものの箱や uid が変わった: ほかの CPU のものも、これから取るものは、変わった先のもの (前は、つぎに切りかわったときから:
/// 走っているあいだに箱へ移されたものが、そのまま作った inotify にためたものは、ずっと箱に数えなかった)。大きなロックを持って呼ぶ
pub fn renamed() {
    for (cpu, o) in OPEN.iter().enumerate() {
        if let Some(p) = crate::proc::on_cpu(cpu) {
            o.own.store(tag_of(p), Relaxed);
        }
    }
}

/// みなで使う覚え (パスの覚え、ext4 の表) を作る区間: 中で取るものは、だれのものでもない (持つ量の上限は、その覚えがそれぞれ持つ)
pub struct Common(());

pub fn common() -> Common {
    let pc = PCPU.get();
    pc.common += 1;
    pc.set = 0;
    Common(())
}

impl Drop for Common {
    // [lockless]
    fn drop(&mut self) {
        let pc = PCPU.get();
        pc.common -= 1;
        if pc.common == 0 {
            pc.set = pc.base;
        }
    }
}

/// 作った人の札 (あとで、その人のものとして取るときの: as_tag)。ヒープのブロックに持つので、箱が消えれば親のものになる
pub struct Stamp(alloc::boxed::Box<u8>);

impl Stamp {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Stamp {
        Stamp(alloc::boxed::Box::new(0))
    }

    pub fn tag(&self) -> usize {
        let word = unsafe { word_of((&raw const *self.0 as *mut u8).sub(HDR)) }.load(Relaxed);
        if word & SITE_BIT != 0 { 0 } else { word }
    }
}

/// ほかのもののとして取る区間
pub struct AsTag(usize, usize);

/// これから取るものの札を tag に。0 はカーネル (割り込みの中: 割りこまれたもののせいではない)。ほかの人の口にためるもの (inotify のできごと)
/// は、その口を作った人の札で
pub fn as_tag(tag: usize) -> AsTag {
    let pc = PCPU.get();
    AsTag(core::mem::replace(&mut pc.base, tag), core::mem::replace(&mut pc.set, tag))
}

impl Drop for AsTag {
    fn drop(&mut self) {
        let pc = PCPU.get();
        (pc.base, pc.set) = (self.0, self.1);
    }
}

/// ヒープをいちばん多く取ったまま持っているもの (hoard)
#[derive(Clone, Copy, Default)]
pub struct Hoard {
    pub tgid: u32,
    pub bytes: usize,
    /// いちばん多い (箱, uid) の組 (終わったプロセスが取ったものもふくむ) と、そのバイト
    pub group: u32,
    pub group_bytes: usize,
}

/// 札のハッシュごとのバイト ([プロセスごと, 組ごと]) と、生きているプロセスの番号のハッシュ (ビット)。ヒープが足りないときに使うので、
/// 取らずに置いておく
static SUMS: SpinLock<([[usize; 256]; 2], [u64; 64])> = SpinLock::new(([[0; 256]; 2], [0; 64]));

/// ヒープを 2 度歩いて、いちばん多く持っている (生きている) プロセスと組を。1 度めは札のハッシュごとに足し、2 度めは、いちばん多かったところで
/// いちばん重いもの (Boyer–Moore の多数決) を選ぶ。バイトは、同じハッシュのものもふくむ (大きく持つものをさがすだけなので足りる)。
/// inside は、見る箱の番号。ブロックの数だけかかり (大きなプログラムがいると 100 ms をこえる)、そのあいだ、だれもヒープから取れない。だから、殺す
/// ものを選ぶときと、言われたとき (ctl の heap most) だけ。/proc/ai/heap を読むたびにしていたころは、見はりが読むたびに、
/// ほかのプログラムが 150 ms 止まった
pub fn hoard(inside: impl Fn(u16) -> bool) -> Hoard {
    let hash = |k: usize| k.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 56;
    let bit = |k: usize| (k.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 48 & 63, 1u64 << (k.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 54 & 63));
    let mut g = SUMS.lock();
    let (sums, alive) = &mut *g;
    *sums = [[0; 256]; 2];
    *alive = [0; 64];
    crate::proc::each_leader(|p| {
        let (i, b) = bit(p.tgid as usize);
        alive[i] |= b;
    });
    // (終わったプロセスのものは、組にだけ足す。プロセスの番号 0 は、だれのでもない)
    let keys = |w: usize| {
        let (pid, (i, b)) = (w & 0xffff_ffff, bit(w & 0xffff_ffff));
        if w == 0 || w & SITE_BIT != 0 || !inside(slot(w)) { None } else { Some([if alive[i] & b != 0 { pid } else { 0 }, w >> 32]) }
    };
    let heap = HEAP.lock();
    unsafe {
        heap.each_used(|size, w| {
            let w = w.load(Relaxed);
            for (s, k) in sums.iter_mut().zip(keys(w).into_iter().flatten()) {
                s[hash(k)] += size;
            }
        });
    }
    sums[0][hash(0)] = 0;
    let most = [0, 1].map(|j| (0..256).max_by_key(|&i| sums[j][i]).unwrap_or(0));
    let mut top = [(0usize, 0usize); 2];
    unsafe {
        heap.each_used(|size, w| {
            let w = w.load(Relaxed);
            for ((t, &m), k) in top.iter_mut().zip(&most).zip(keys(w).into_iter().flatten()) {
                if hash(k) != m {
                } else if t.0 == k {
                    t.1 += size;
                } else if t.1 >= size {
                    t.1 -= size;
                } else {
                    *t = (k, size - t.1);
                }
            }
        });
    }
    Hoard { tgid: top[0].0 as u32, bytes: sums[0][most[0]], group: top[1].0 as u32, group_bytes: sums[1][most[1]] }
}

// ---- CPU ごとの置き場 (Linux の slab の CPU ごとの freelist のように) ----
// 小さいブロック (ヘッダこみ PCPU_MAX バイトまで) は、返されたものを CPU ごと・大きさ (16 バイトきざみ) ごとに
// PCPU_DEPTH こまで持っておき、同じ大きさを取るときは HEAP のロックも TLSF も通らずに渡す (QEMU の TCG では取って返す
// のが 300〜400 ns で、そのうちロック 2 回が 100 ns ほど)。カーネルの中は IRQ を止めて走り (開けるのはアイドルで
// 割り込みを待つあいだだけ: そこで割り込まれても alloc の途中ではない)、alloc の中でほかへ切りかわることもないので、
// CPU ごとのものはロックなしで触れる。置き場にあるあいだも TLSF からは使っている (USED にも数えたまま。/proc/ai/heap
// の cached がその分)。大きさの組は、取るときと返すときの Layout から同じに決まる (返すときにヘッダを読まない)。
// heap trace (TRACE) と、わざとしくじらせる (fail.rs) あいだ、予備のブロック、取ったところの番号のあるものは通らない。
// 足りなくなったら (reclaim) 自分の CPU の分を TLSF に返す
// 大きいものは、中身がちょうど 1、2、4 KiB のもの (読み書きの入れ物と、伸びる Vec) だけを、PCPU_BIG こまで: 前は 4 KiB の
// write や getdents が 1 回ごとに HEAP のロックを 2 度取り、4 つの CPU でも 1 つ分しか進まなかった
const PCPU_MAX: usize = 512;
const PCPU_SMALL: usize = PCPU_MAX / ALIGN + 1;
const PCPU_CLASSES: usize = PCPU_SMALL + 3;
const PCPU_DEPTH: usize = 16;
const PCPU_BIG: usize = 4;

/// need バイト (ヘッダこみ) の置き場の番号と、持つ数。置き場のない大きさなら None
#[inline]
fn class(need: usize) -> Option<(usize, usize)> {
    if need <= PCPU_MAX {
        return Some((need / ALIGN, PCPU_DEPTH));
    }
    let k = match need - HDR {
        0x400 => 0,
        0x800 => 1,
        0x1000 => 2,
        _ => return None,
    };
    Some((PCPU_SMALL + k, PCPU_BIG))
}

struct Pcpu {
    /// いま取るものの札 (common の中では 0)。OWN なら、いま走っているもの (Open の own)
    set: usize,
    /// common の外での set (as_tag)
    base: usize,
    /// common の重なり
    common: u32,
    n: [u8; PCPU_CLASSES],
    blocks: [[*mut u8; PCPU_DEPTH]; PCPU_CLASSES],
}

static PCPU: PerCpu<Pcpu> = PerCpu::new([const { Pcpu { set: OWN, base: OWN, common: 0, n: [0; PCPU_CLASSES], blocks: [[ptr::null_mut(); PCPU_DEPTH]; PCPU_CLASSES] } }; crate::smp::MAXCPU]);
/// Pcpu の set が、いま走っているものの札
const OWN: usize = usize::MAX;

/// CPU ごとのもののうち、ほかの CPU からも読み書きするもの (だから Pcpu の外に、atomic で。CPU ごとにキャッシュの行を分ける: 同じ行だと、
/// 取るたびに CPU のあいだで行を取りあう)
#[repr(align(64))]
struct Open {
    /// 置き場が持っているバイト (ヘッダこみの need の合計。/proc/ai/heap の cached)
    bytes: AtomicUsize,
    /// いま走っているものの札 (run_as と renamed。大きなロックを持って書く)
    own: AtomicUsize,
}
static OPEN: [Open; crate::smp::MAXCPU] = [const { Open { bytes: AtomicUsize::new(0), own: AtomicUsize::new(0) } }; crate::smp::MAXCPU];

/// この CPU の置き場と、その持っているバイト (IRQ を止めて、とちゅうで切りかわらないところから: alloc と dealloc)
fn pcpu() -> Option<(&'static mut Pcpu, &'static AtomicUsize)> {
    Some((PCPU.get(), &OPEN[crate::smp::id()].bytes))
}

/// 置き場から need バイトのブロック (中身の頭)
#[inline]
fn pcpu_take(need: usize) -> Option<*mut u8> {
    let (c, _) = class(need)?;
    let (pc, bytes) = pcpu()?;
    let n = pc.n[c] as usize;
    if n == 0 {
        return None;
    }
    pc.n[c] = (n - 1) as u8;
    bytes.store(bytes.load(Relaxed) - need, Relaxed);
    let (b, tag) = (pc.blocks[c][n - 1], tag());
    let p = unsafe { b.add(HDR) };
    unsafe {
        word_of(b).store(tag, Relaxed);
        count(b, tag);
    }
    if POISON.load(Relaxed) {
        poison_check(p, need - HDR);
    }
    Some(p)
}

/// 返された need バイトのブロック (ヘッダの頭) を置き場に。いっぱいなら false (TLSF に返す)
#[inline]
fn pcpu_put(b: *mut u8, need: usize) -> bool {
    let Some((c, depth)) = class(need) else { return false };
    let Some((pc, bytes)) = pcpu() else { return false };
    let n = pc.n[c] as usize;
    if n == depth {
        return false;
    }
    pc.blocks[c][n] = b;
    pc.n[c] = (n + 1) as u8;
    bytes.store(bytes.load(Relaxed) + need, Relaxed);
    true
}

/// この CPU の置き場をみな TLSF に返す (足りないとき: reclaim。heap trace を始めるとき)
fn pcpu_drain() {
    let Some((pc, bytes)) = pcpu() else { return };
    let mut h = HEAP.lock();
    for c in 0..PCPU_CLASSES {
        for &b in &pc.blocks[c][..pc.n[c] as usize] {
            unsafe {
                USED.store(USED.load(Relaxed) - tlsf::block_size(b), Relaxed);
                h.free(b);
            }
        }
        pc.n[c] = 0;
    }
    bytes.store(0, Relaxed);
}

/// 置き場が持っているバイト (CPU ぜんぶ。ほかの CPU の分は、読むあいだにも変わる)
pub fn cached() -> usize {
    OPEN.iter().map(|b| b.bytes.load(Relaxed)).sum()
}

/// HEAP から need バイト (ヘッダこみ) のブロックを 1 つ。中身の頭 (なければ null)
unsafe fn take(need: usize) -> *mut u8 {
    let mut h = HEAP.lock();
    unsafe {
        let b = h.alloc(need);
        if b.is_null() {
            return b;
        }
        let size = tlsf::block_size(b);
        let used = USED.load(Relaxed) + size;
        USED.store(used, Relaxed);
        if used > PEAK.load(Relaxed) {
            PEAK.store(used, Relaxed);
        }
        // ヘッダの 2 語目: だれが取ったか (heap trace のあいだは、どこで取ったか)
        let word = if TRACE.load(Relaxed) { site_add(size) | SITE_BIT } else { tag() };
        word_of(b).store(word, Relaxed);
        drop(h);
        count(b, word);
        b.add(HDR)
    }
}

/// 予備から
unsafe fn take_reserve(need: usize) -> *mut u8 {
    unsafe { take_from(&RESERVE, &RESERVE_USED, need) }
}

/// 大きなもののための取りおきから
fn take_aside(need: usize) -> *mut u8 {
    let p = unsafe { take_from(&ASIDE, &ASIDE_USED, need) };
    if !p.is_null() && (ASIDE_TAKEN.fetch_add(1, Relaxed) + 1).is_power_of_two() {
        crate::println!(
            "heap: no run of pages for {} bytes ({} MiB free): from the memory set aside for big ones ({} of {} KiB in use)",
            need,
            crate::kalloc::nfree() * crate::memlayout::PGSIZE >> 20,
            ASIDE_USED.load(Relaxed) / 1024,
            aside_size() / 1024
        );
    }
    p
}

/// 予備か取りおきから (HEAP のロックも持つ: USED はその中でだけ変える)
unsafe fn take_from(from: &SpinLock<Tlsf>, held: &AtomicUsize, need: usize) -> *mut u8 {
    let _h = HEAP.lock();
    let mut r = from.lock();
    unsafe {
        let b = r.alloc(need);
        if b.is_null() {
            return b;
        }
        let size = tlsf::block_size(b);
        let used = USED.load(Relaxed) + size;
        USED.store(used, Relaxed);
        if used > PEAK.load(Relaxed) {
            PEAK.store(used, Relaxed);
        }
        held.store(held.load(Relaxed) + size, Relaxed);
        let word = tag();
        word_of(b).store(word, Relaxed);
        count(b, word);
        b.add(HDR)
    }
}

fn in_reserve(b: *mut u8) -> bool {
    let start = RESERVE_AREA.ptr() as usize;
    (start..start + RESERVE_SIZE).contains(&(b as usize))
}

fn in_aside(b: *mut u8) -> bool {
    let start = ASIDE_START.load(Relaxed);
    start != 0 && (start..start + aside_size()).contains(&(b as usize))
}

/// 遅い道: 足すか捨てるかできたら true (そのあと take をやりなおす)
fn reclaim(need: usize) -> bool {
    let cpu = crate::smp::id();
    if RECLAIMING[cpu].swap(true, Relaxed) {
        return false;
    }
    RECLAIMS.fetch_add(1, Relaxed);
    // まず自分の CPU の置き場を返す (そろった空きになるかもしれない)
    pcpu_drain();
    let ok = if grow(need, GROW_CHUNK) {
        true
    } else if crate::vm::shrink_cache_try(1024) > 0 {
        // 捨てたページがまとまって、続いた空きができたかもしれない (できなくても、表の分はヒープに戻った)
        grow(need, GROW_CHUNK);
        true
    } else {
        false
    };
    RECLAIMING[cpu].store(false, Relaxed);
    ok
}

/// ヒープの 3/4 をこえて使っている。ページキャッシュの表 (vm.rs) とパスの覚え (vfs.rs) は、このとき入れるのをやめる。
/// RAM に余裕があれば、その前に足す (足りたら false)。前はいまの大きさとだけくらべたので、RAM が 15 GB 空いていても、
/// tmpfs に大きな木があるとページキャッシュを捨てつづけ、プログラムを起こすたびにディスクから読みなおしていた
// [lockless]
pub fn crowded() -> bool {
    while tight() {
        // lockless-ok: 足すのは取る遅い道 (reclaim) と同じ grow。ページの表 (kalloc) とヒープは自分のロックで守る
        if !grow_early() {
            return true;
        }
    }
    false
}

/// crowded の、見るだけのもの (ロックを持っているところ用)
// [lockless]
pub fn tight() -> bool {
    used() > size() / 4 * 3
}

/// 足せなかったら、この時刻 (tick) までは試さない (足せないあいだ、呼ばれるたびに空きをまとめなおさないように)
static NEXT_EARLY: AtomicU64 = AtomicU64::new(0);

/// 取れなくなる前に足す: 大きさの 1/8 (続いた空きがなければ GROW_CHUNK まで半分ずつ)。空きが RAM の 1/8 より少なければ
/// 足さない (ヒープにしたページは戻らない)
fn grow_early() -> bool {
    let now = crate::timer::ticks();
    let free = crate::kalloc::nfree() * crate::memlayout::PGSIZE;
    if now < NEXT_EARLY.load(Relaxed) {
        return false;
    }
    let ok = free > crate::memlayout::ram_size() / 8 && grow(GROW_CHUNK - 4 * ALIGN, size() / 8);
    if !ok {
        NEXT_EARLY.store(now + 100, Relaxed);
    }
    ok
}

/// 予備に入れるには大きなもの (しくじれない所の、のびた表など) のために、上限をこえて (その 1/4 まで)、その分だけの区画を足す。続いた
/// 空きができるまで、ページキャッシュも捨てる
fn grow_over(need: usize) -> bool {
    let cpu = crate::smp::id();
    if RECLAIMING[cpu].swap(true, Relaxed) {
        return false;
    }
    let mut ok = false;
    for _ in 0..8 {
        ok = grow_to(max_total() / 4 * 5, need, need);
        if ok || crate::vm::shrink_cache_try(4096) == 0 {
            break;
        }
    }
    RECLAIMING[cpu].store(false, Relaxed);
    ok
}

/// 区画を足す: chunk (足りなければ need の分まで半分ずつ) の続いたページ。上限 max_total まで
fn grow(need: usize, chunk: usize) -> bool {
    grow_to(max_total(), need, chunk)
}

fn grow_to(cap: usize, need: usize, chunk: usize) -> bool {
    let total = TOTAL.load(Relaxed);
    if total >= cap {
        return false;
    }
    let page = crate::memlayout::PGSIZE;
    // ブロックと、区画の番兵とヘッダの分
    let least = (need + 4 * ALIGN).div_ceil(page) * page;
    let mut chunk = (chunk & !(page - 1)).max(least).min(cap - total);
    if chunk < least {
        return false;
    }
    loop {
        if let Some(p) = crate::kalloc::take_contiguous(chunk) {
            unsafe { HEAP.lock().add_region(p, chunk) };
            let total = TOTAL.fetch_add(chunk, Relaxed);
            GROWN.fetch_add(chunk, Relaxed);
            crate::println!("heap: grew by {} KiB to {} MiB (for {} bytes; {} KiB in use)", chunk / 1024, (total + chunk) >> 20, need, USED.load(Relaxed) / 1024);
            return true;
        }
        if chunk <= least {
            return false;
        }
        chunk = (chunk / 2).max(least);
    }
}

/// 空きが戻ったか (oom::check が EMERGENCY を下ろすために): ふつうの道に、予備くらいの続いた空きがある
pub fn recovered() -> bool {
    let (_, big, _) = HEAP.lock().stats();
    big >= RESERVE_SIZE
}

/// (動かしたまま足したバイト, 遅い道に来た回数, 予備のいま使っているバイト, 予備に手をつけた回数)。/proc/ai/mem
pub fn stats_more() -> (usize, usize, usize, usize) {
    (GROWN.load(Relaxed), RECLAIMS.load(Relaxed), RESERVE_USED.load(Relaxed), EMERGENCIES.load(Relaxed))
}


// ---- 耐えるところ ----

/// 取れなくても耐える区間: この中で取れなければ null (Vec::try_reserve が Err) で、予備は使わない。区間は取るところ
/// だけに短く (その中のほかの alloc も null になる)。深さはスレッドごと (proc の fallible)
pub struct Fallible(());

// [lockless]
pub fn fallible() -> Fallible {
    crate::proc::fallible_enter();
    Fallible(())
}

impl Drop for Fallible {
    fn drop(&mut self) {
        crate::proc::fallible_leave();
    }
}

/// これから小さなものをたくさん、合わせて bytes 取ってよいか (取るところの 1 つ 1 つはしくじれないので、先に見る。大きなメモリの写しなど)。
/// 取ったあと、ヒープの上限と、空いているか空けられるページのどちらも 1/16 のこらなければ (か、箱の memory.max をこえるなら) ENOMEM
pub fn may(bytes: usize) -> Result<(), i64> {
    let page = crate::memlayout::PGSIZE;
    let left = max_total().saturating_sub(used()).min(size() - used() + (crate::kalloc::nfree() + crate::vm::table_cached()) * page);
    if bytes > 1 << 16 && (bytes + max_total() / 16 > left || crate::memcg::full(slot(tag()), bytes)) {
        return Err(-12);
    }
    Ok(())
}

/// プロセスが終わってものこるもの (tmpfs の名前、SysV の IPC) を bytes ふやしてよいか。ヒープの上限の 3/4 まで、こえれば ENOMEM: のこりは、
/// 持ち主を終わらせれば返るものだけにしておく (でないと、足りないときに殺しても空かない)。箱の memory.max をこえるときも
pub fn keep(bytes: usize) -> Result<(), i64> {
    if used() + bytes > max_total() / 4 * 3 || crate::memcg::full(slot(tag()), bytes) { Err(-12) } else { Ok(()) }
}

/// v に、あと n こ入れる所を取る。取れなければ ENOMEM (ひとかたまりが大きくなるもの: fd の表、ソケットの列)
// [lockless]
pub fn room_in<T>(v: &mut alloc::vec::Vec<T>, n: usize) -> Result<(), i64> {
    if v.capacity() - v.len() >= n {
        return Ok(());
    }
    let _f = fallible();
    v.try_reserve(n).map_err(|_| -12)
}

/// 弱い参照の一覧 all を掃く。弱い参照がのこると、終わったものの入れものも返らないので、前に掃いてから終わったものの数 (gone: その
/// Drop が足す) が、のこりより多くなったら (均せば 1 つに O(1))。一覧をたどっているあいだに呼ばないこと
pub fn sweep<W>(all: &mut alloc::vec::Vec<W>, gone: &AtomicUsize, live: impl Fn(&W) -> bool) {
    if gone.load(Relaxed) >= (all.len() / 2).max(64) {
        gone.store(0, Relaxed);
        all.retain(live);
        if all.len() < all.capacity() / 4 {
            all.shrink_to(all.len() * 2);
        }
    }
}

/// 好きなだけ長くなりうる、その場かぎりの並び。Vec は長さぶんのひとかたまりがいるので、領域や fd の数だけ並べると何 MB にもなって、取れないと
/// カーネルが止まる。これは、32 KiB ずつに分けて持つ
pub struct Bag<T> {
    full: alloc::vec::Vec<alloc::vec::Vec<T>>,
    last: alloc::vec::Vec<T>,
}

impl<T> Bag<T> {
    const EACH: usize = if size_of::<T>() > 1 << 15 { 1 } else { (1 << 15) / size_of::<T>() };

    // [lockless]
    pub const fn new() -> Self {
        Bag { full: alloc::vec::Vec::new(), last: alloc::vec::Vec::new() }
    }

    // [lockless]
    pub fn push(&mut self, t: T) {
        if self.last.len() == Self::EACH {
            let next = alloc::vec::Vec::with_capacity(Self::EACH);
            self.full.push(core::mem::replace(&mut self.last, next));
        }
        self.last.push(t);
    }

    /// さいごのもの
    pub fn pop(&mut self) -> Option<T> {
        if self.last.is_empty() {
            self.last = self.full.pop()?;
        }
        self.last.pop()
    }

    pub fn len(&self) -> usize {
        self.full.len() * Self::EACH + self.last.len()
    }

    pub fn is_empty(&self) -> bool {
        self.last.is_empty() && self.full.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.full.iter().flatten().chain(&self.last)
    }
}

impl<T> IntoIterator for Bag<T> {
    type Item = T;
    type IntoIter = core::iter::Chain<core::iter::Flatten<alloc::vec::IntoIter<alloc::vec::Vec<T>>>, alloc::vec::IntoIter<T>>;
    // [lockless]
    fn into_iter(self) -> Self::IntoIter {
        self.full.into_iter().flatten().chain(self.last)
    }
}

impl<T> Extend<T> for Bag<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, it: I) {
        it.into_iter().for_each(|t| self.push(t));
    }
}

/// s の終わりに 1 行足す。のばす所が取れなければ ENOMEM。/proc の文字のうち、ふつうの人が好きなだけ長くできるもの (領域、マウント、
/// ソケットの数だけ行がある) は、これで書く: String はひとかたまりなので、何十 MB にもなると、予備からも取れない
pub fn line(s: &mut alloc::string::String, a: core::fmt::Arguments) -> Result<(), i64> {
    struct Soft<'a>(&'a mut alloc::string::String);
    impl core::fmt::Write for Soft<'_> {
        fn write_str(&mut self, t: &str) -> core::fmt::Result {
            if self.0.capacity() - self.0.len() < t.len() {
                let _f = fallible();
                self.0.try_reserve(t.len()).map_err(|_| core::fmt::Error)?;
            }
            self.0.push_str(t);
            Ok(())
        }
    }
    core::fmt::write(&mut Soft(s), a).map_err(|_| -12)
}

/// n バイトの Vec。取れなければ Err(-ENOMEM) (panic しない)。zero なら 0 で埋め、でなければ中身は決まっていない
/// (すぐ全部書くところ用)
// [lockless]
pub fn try_vec(n: usize, zero: bool) -> Result<alloc::vec::Vec<u8>, i64> {
    const ENOMEM: i64 = 12;
    let mut v = alloc::vec::Vec::new();
    {
        let _f = fallible();
        v.try_reserve_exact(n).map_err(|_| -ENOMEM)?;
    }
    if zero {
        v.resize(n, 0);
    } else {
        unsafe { v.set_len(n) };
    }
    Ok(v)
}

/// try_vec の 8 バイトにそろったもの (0 で埋めて n 語。ドライバに渡すメモリ: NVMe の PRP は 4 バイトにそろえる)
pub fn try_vec_u64(n: usize) -> Result<alloc::vec::Vec<u64>, i64> {
    const ENOMEM: i64 = 12;
    let mut v = alloc::vec::Vec::new();
    {
        let _f = fallible();
        v.try_reserve_exact(n).map_err(|_| -ENOMEM)?;
    }
    v.resize(n, 0);
    Ok(v)
}

struct Kernel;

unsafe impl GlobalAlloc for Kernel {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.align() > ALIGN {
            return ptr::null_mut();
        }
        let need = round(layout.size().max(1)) + HDR;
        // CPU ごとの置き場から (heap trace と、わざとしくじらせるあいだは通らない)
        if !TRACE.load(Relaxed)
            && !crate::debug::fail_armed()
            && let Some(p) = pcpu_take(need)
        {
            return p;
        }
        let fallible = crate::proc::in_fallible();
        // わざと取れなかったことに (/proc/ai/ctl の fail ... heap|oom。fail.rs): ふつうの道も遅い道もなしで下へ
        let struck = crate::debug::should_failslab(fallible);
        if !struck {
            let p = unsafe { take(need) };
            if !p.is_null() {
                return p;
            }
            if reclaim(need) {
                let p = unsafe { take(need) };
                if !p.is_null() {
                    return p;
                }
            }
        }
        if !struck && !fallible && need > BIG {
            let p = take_aside(need);
            if !p.is_null() {
                return p;
            }
        }
        FAILS.fetch_add(1, Relaxed);
        if fallible {
            return ptr::null_mut();
        }
        let mut p = ptr::null_mut();
        if !struck && need > BIG && grow_over(need) {
            p = unsafe { take(need) };
        }
        if p.is_null() {
            p = unsafe { take_reserve(need) };
        }
        if !p.is_null() {
            if struck {
                FORCED.store(true, Relaxed);
            }
            if !EMERGENCY.swap(true, Relaxed) {
                EMERGENCIES.fetch_add(1, Relaxed);
                crate::println!(
                    "heap: out of memory for {} bytes (used {} of {}): using the reserve; the one that holds the most goes at the next syscall",
                    need,
                    USED.load(Relaxed),
                    size()
                );
            }
            return p;
        }
        // 予備もない: どれだけ使っていて、空きがどれだけ割れているか (このあと panic になる。ヒープは使わずに書く)
        let (n, big, _) = HEAP.lock().stats();
        crate::println!(
            "heap: no {} bytes, not even in the reserve (used {} of {}, peak {}, {} free blocks, the largest {})",
            need,
            USED.load(Relaxed),
            size(),
            PEAK.load(Relaxed),
            n,
            big
        );
        ptr::null_mut()
    }

    unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
        unsafe {
            let b = p.sub(HDR);
            let word = unmark(b);
            if POISON.load(Relaxed) {
                // 置き場の大きさ (round) まで埋め、+16 に返した人の呼び出しを書く (poison_check が見る)
                let n = round(layout.size().max(1));
                core::ptr::write_bytes(p, POISON_BYTE, n);
                if quar_put(p, layout) {
                    return;
                }
                if n >= 72 {
                    // 返した人は近いところから (落とした関数がわかるように)。終わりにしるし
                    let at = callers_from(0);
                    for (k, a) in at.iter().enumerate() {
                        *(p.add(16 + 8 * k) as *mut usize) = *a;
                    }
                    *(p.add(n - 8) as *mut u64) = POISON_MAGIC;
                }
            }
            // 小さいものは CPU ごとの置き場へ (予備のもの、取ったところの番号のあるもの (heap trace) はロックの道で)
            if !TRACE.load(Relaxed) && !in_reserve(b) && word & SITE_BIT == 0 && pcpu_put(b, round(layout.size().max(1)) + HDR) {
                return;
            }
            // 大きさはロックの中で読む (ヘッダの PREV_FREE は、前のブロックを取ったり返したりするほかの CPU が変える)
            let mut h = HEAP.lock();
            let size = tlsf::block_size(b);
            USED.store(USED.load(Relaxed) - size, Relaxed);
            if word & SITE_BIT != 0 {
                site_sub(word & !SITE_BIT, size);
            }
            if in_reserve(b) {
                RESERVE_USED.store(RESERVE_USED.load(Relaxed) - size, Relaxed);
                RESERVE.lock().free(b);
            } else if in_aside(b) {
                ASIDE_USED.store(ASIDE_USED.load(Relaxed) - size, Relaxed);
                ASIDE.lock().free(b);
            } else {
                h.free(b);
            }
        }
    }
}

#[global_allocator]
static ALLOCATOR: Kernel = Kernel;
