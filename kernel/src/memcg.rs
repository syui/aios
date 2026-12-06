// cgroup v2 の memory controller の数 (Linux の mm/page_counter.c と、mm/memcontrol.c の charge と uncharge)。木と
// ファイルと OOM は cgroup.rs が持ち、ここはロックなしで触る数だけ (ページフォルトの速い道 (vm.rs の fast_fault) と
// ページを返すところ (kalloc::free) からも呼ぶ):
//
//   入れもの   memory を持つ cgroup ごとに 1 つ (番号 1..NSLOT。0 は根: 数えない)。親の番号と、使っているページの数
//              (usage: 子孫のものもふくむ。Linux の page_counter と同じく、charge は根の手前まで木をのぼって足す)、
//              上限 (max、high、low、min と swap.max、swap.high)、いちばん多かったとき (watermark と、memory.peak に
//              書いた口のための local_wm)、memory.stat の数 (子孫のものもふくむ)、memory.events (子孫も) と
//              memory.events.local
//   持ち主     ページ (kalloc の番号) ごとに、charge した入れものと種類 (無名、ファイル、shmem、ページ表) を 16 ビットで
//              (Linux の folio の memcg_data)。表ははじめて入れものを作るときに RAM のページの数だけ作る。ページを返す
//              (kalloc::free) と、その入れものから外す (uncharge)。fork で共有したページは、はじめに charge した
//              入れもののまま (Linux と同じ: 移っても charge はついていかない)
//   charge     タスクの入れもの (Proc の memcg) から根の手前まで足し、どこかで max をこえれば戻してしくじる (vm.rs は
//              大きなロックの道へ行き、そこで cgroup.rs の mem_oom が回収するか、入れものの中のものを OOM で殺す)。
//              high をこえたら、ユーザーへ戻るときに cgroup.rs の mem_high が待たせる (Proc の memcg_high: Linux の
//              memcg_nr_pages_over_high)。速い道は high もこえないときだけ charge する
//   ファイル   ext4 のキャッシュのページは、ディスクから読んだか書くために作ったタスクの入れものに (FILE。上限を見ずに:
//              ext4 の中では回収できないので、こえたらユーザーへ戻る前に cgroup.rs の mem_high が回収する。Linux の
//              filemap_add_folio の charge)。回収は vm.rs の reclaim_memcg (ext4 の memcg の shrinker が、その入れものと
//              子孫が持つ、写していない書いたあとのブロックを捨てる。足りなければ入れものの中のプロセスの写しを外す)
//   スワップ   無名のページを追い出すとき、スロットをページの持ち主の入れものに足す (memory.swap.current。swap.max を
//              こえるなら追い出さない)。スロットの持ち主は swap.rs が覚えていて、だれも使わなくなったら外す
//   スタック   タスクを作るときに、カーネルのスタック (proc.rs の 16 KiB) を作るタスクの入れものに足し (Linux の
//              memcg_charge_kernel_stack)、終わるときに外す (memory.stat の kernel_stack と kernel)
//   消えかけ   rmdir / -memory した入れものは、ページがなくなるまで番号を空けない (Linux の dying の memcg: 親の
//              usage にもそのぶん残る)。cgroup.rs の片づけ (sweep) が、ページがなくなってから release する
use alloc::boxed::Box;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, AtomicI64, AtomicPtr, AtomicU16, AtomicU64, AtomicU8, AtomicUsize, Ordering::*};

/// 入れものの数の上限 (番号 0 は根。Linux の MEM_CGROUP_ID_MAX は 65535)
pub const NSLOT: usize = 1024;
/// 持ち主の表の、入れものの番号のビット
const SLOT_MASK: u16 = 0x3ff;
/// "max" (Linux の PAGE_COUNTER_MAX: LONG_MAX / PAGE_SIZE ページ)
pub const MAX: u64 = i64::MAX as u64 / crate::memlayout::PGSIZE as u64;

/// ページの種類 (持ち主の表の上 4 ビット)
pub const ANON: u16 = 1;
pub const FILE: u16 = 2;
/// tmpfs のページ (Linux の shmem: file にも数える)
pub const SHMEM: u16 = 3;
/// ユーザーのページ表 (Linux の pagetables: kernel にも数える)
pub const PGTABLE: u16 = 4;
/// カーネルのスタック (Linux の kernel_stack: kernel にも数える)。持ち主の表には書かない (proc.rs のスタックは kalloc の
/// ページでない: charge_stack と uncharge_stack)
pub const KSTACK: u16 = 5;

/// memory.stat の数 (ページ)
pub const S_ANON: usize = 0;
pub const S_FILE: usize = 1;
pub const S_KERNEL: usize = 2;
pub const S_PGTABLE: usize = 3;
pub const S_SHMEM: usize = 4;
pub const S_KSTACK: usize = 5;
pub const NSTAT: usize = 6;

/// memory.stat の、できごとの数 (Linux の memcg_vm_event_stat と pgscan / pgsteal)
pub const V_PGFAULT: usize = 0;
pub const V_PGMAJFAULT: usize = 1;
pub const V_PGSCAN_DIRECT: usize = 2;
pub const V_PGSTEAL_DIRECT: usize = 3;
pub const V_PGSCAN_PROACTIVE: usize = 4;
pub const V_PGSTEAL_PROACTIVE: usize = 5;
pub const V_PSWPIN: usize = 6;
pub const V_PSWPOUT: usize = 7;
pub const NVM: usize = 8;

/// memory.events と memory.swap.events (Linux の enum memcg_memory_event の順)
pub const E_LOW: usize = 0;
pub const E_HIGH: usize = 1;
pub const E_MAX: usize = 2;
pub const E_OOM: usize = 3;
pub const E_OOM_KILL: usize = 4;
pub const E_OOM_GROUP_KILL: usize = 5;
pub const E_SOCK_THROTTLED: usize = 6;
pub const E_SWAP_HIGH: usize = 7;
pub const E_SWAP_MAX: usize = 8;
pub const E_SWAP_FAIL: usize = 9;
pub const NEV: usize = 10;

const FREE: u8 = 0;
const LIVE: u8 = 1;
const DYING: u8 = 2;

/// 入れもの (Linux の struct mem_cgroup の、数のところ)。ページの数はページ (4 KiB) で
pub struct Memcg {
    state: AtomicU8,
    /// 親の入れもの (0 は根)
    pub parent: AtomicU16,
    /// その cgroup の番号 (知らせる先)
    pub cg: AtomicU64,
    pub usage: AtomicU64,
    pub watermark: AtomicU64,
    pub local_wm: AtomicU64,
    pub max: AtomicU64,
    pub high: AtomicU64,
    pub low: AtomicU64,
    pub min: AtomicU64,
    pub swap: AtomicU64,
    pub swap_wm: AtomicU64,
    pub swap_local_wm: AtomicU64,
    pub swap_max: AtomicU64,
    pub swap_high: AtomicU64,
    pub stat: [AtomicI64; NSTAT],
    pub vm: [AtomicU64; NVM],
    pub ev: [AtomicU64; NEV],
    pub ev_local: [AtomicU64; NEV],
    pub oom_group: AtomicBool,
}

impl Memcg {
    fn new() -> Self {
        Memcg {
            state: AtomicU8::new(FREE),
            parent: AtomicU16::new(0),
            cg: AtomicU64::new(0),
            usage: AtomicU64::new(0),
            watermark: AtomicU64::new(0),
            local_wm: AtomicU64::new(0),
            max: AtomicU64::new(MAX),
            high: AtomicU64::new(MAX),
            low: AtomicU64::new(0),
            min: AtomicU64::new(0),
            swap: AtomicU64::new(0),
            swap_wm: AtomicU64::new(0),
            swap_local_wm: AtomicU64::new(0),
            swap_max: AtomicU64::new(MAX),
            swap_high: AtomicU64::new(MAX),
            stat: [const { AtomicI64::new(0) }; NSTAT],
            vm: [const { AtomicU64::new(0) }; NVM],
            ev: [const { AtomicU64::new(0) }; NEV],
            ev_local: [const { AtomicU64::new(0) }; NEV],
            oom_group: AtomicBool::new(false),
        }
    }

    /// 作りなおす (空いていた番号をまた使う。Linux の mem_cgroup_css_alloc: 上限は max、ほかは 0)
    fn reset(&self, parent: u16, cg: u64) {
        self.parent.store(parent, Relaxed);
        self.cg.store(cg, Relaxed);
        for a in [&self.usage, &self.watermark, &self.local_wm, &self.low, &self.min, &self.swap, &self.swap_wm, &self.swap_local_wm] {
            a.store(0, Relaxed);
        }
        for a in [&self.max, &self.high, &self.swap_max, &self.swap_high] {
            a.store(MAX, Relaxed);
        }
        for a in &self.stat {
            a.store(0, Relaxed);
        }
        for a in self.vm.iter().chain(&self.ev).chain(&self.ev_local) {
            a.store(0, Relaxed);
        }
        self.oom_group.store(false, Relaxed);
        self.state.store(LIVE, Release);
    }

    /// まだページを持つか (消えかけのものを空けてよいか)
    pub fn empty(&self) -> bool {
        self.usage.load(Acquire) == 0 && self.swap.load(Acquire) == 0
    }
}

static SLOTS: [AtomicPtr<Memcg>; NSLOT] = [const { AtomicPtr::new(null_mut()) }; NSLOT];
/// ページの持ち主の表 (kalloc のページの番号で引く。入れものの番号 | 種類 << 12。0 は charge していない)
static OWNER: AtomicPtr<AtomicU16> = AtomicPtr::new(null_mut());
static OWNER_N: AtomicUsize = AtomicUsize::new(0);
/// memory_localevents (マウントのオプション: memory.events を events.local と同じく、その入れもののものだけに。
/// Linux の CGRP_ROOT_MEMORY_LOCAL_EVENTS)
pub static LOCAL_EVENTS: AtomicBool = AtomicBool::new(false);

/// 番号 s の入れもの (根と、まだ作っていない番号は None)
// [lockless]
pub fn get(s: u16) -> Option<&'static Memcg> {
    if s == 0 || s as usize >= NSLOT {
        return None;
    }
    let p = SLOTS[s as usize].load(Acquire);
    // SAFETY: 置いたものは返さない (leak したもの。空けた番号は reset でまた使う)
    (!p.is_null()).then(|| unsafe { &*p })
}

/// s から根の手前までの入れもの (下から)
// [lockless]
pub fn chain(s: u16) -> impl Iterator<Item = (u16, &'static Memcg)> {
    let mut c = s;
    core::iter::from_fn(move || {
        let m = get(c)?;
        let me = c;
        c = m.parent.load(Relaxed);
        Some((me, m))
    })
}

/// a は b か b の子孫か
pub fn descends(a: u16, b: u16) -> bool {
    if b == 0 {
        return true;
    }
    chain(a).any(|(c, _)| c == b)
}

/// 持ち主の表を作る (はじめて入れものを作るとき: 大きなロックを持って)。続いたページがなければヒープから
fn alloc_owner() -> bool {
    if !OWNER.load(Acquire).is_null() {
        return true;
    }
    let n = crate::kalloc::npages();
    let p = match crate::kalloc::take_contiguous(n * 2) {
        Some(p) => {
            // SAFETY: take_contiguous は n * 2 バイトの続いたページを返す (中身はまえのまま)
            unsafe { core::ptr::write_bytes(p, 0, n * 2) };
            p as *mut AtomicU16
        }
        None => {
            let mut v = alloc::vec::Vec::new();
            if v.try_reserve_exact(n).is_err() {
                return false;
            }
            v.resize_with(n, || AtomicU16::new(0));
            Box::leak(v.into_boxed_slice()).as_mut_ptr()
        }
    };
    OWNER_N.store(n, Relaxed);
    OWNER.store(p, Release);
    true
}

/// 入れものを作る (cgroup.rs が、親が +memory したところと、そこに mkdir したときに)。番号 (空きがないか表が作れな
/// ければ None)
pub fn create(parent: u16, cg: u64) -> Option<u16> {
    if !alloc_owner() {
        return None;
    }
    // まだ使ったことのない番号から (空けた番号は、ほかの CPU の速い道がまだ古い番号を持っているかもしれないので、
    // なくなってからまた使う)
    if let Some((s, slot)) = SLOTS.iter().enumerate().skip(1).find(|(_, x)| x.load(Acquire).is_null()) {
        let m: &'static Memcg = Box::leak(Box::new(Memcg::new()));
        m.reset(parent, cg);
        slot.store(m as *const Memcg as *mut Memcg, Release);
        return Some(s as u16);
    }
    for s in 1..NSLOT as u16 {
        if let Some(m) = get(s)
            && m.state.load(Acquire) == FREE
        {
            m.reset(parent, cg);
            return Some(s);
        }
    }
    None
}

/// 入れものを使わなくなった (rmdir、-memory): ページがなくなるまで残す
pub fn offline(s: u16) {
    if let Some(m) = get(s) {
        m.state.store(DYING, Release);
    }
}

/// 消えかけで、もうページのない入れものの番号を空ける (cgroup.rs の片づけから)。空けたら true
pub fn release(s: u16) -> bool {
    match get(s) {
        Some(m) if m.state.load(Acquire) == DYING && m.empty() => {
            m.state.store(FREE, Release);
            true
        }
        _ => false,
    }
}

/// どこまで足してよいか
#[derive(Clone, Copy, PartialEq)]
pub enum Limit {
    /// 上限を見ない (ページ表: Linux も __GFP_ACCOUNT の表は、まず足してから回収する)
    None,
    /// memory.max まで
    Max,
    /// memory.high まで (速い道: こえるなら大きなロックの道で、待たせるか回収してから)
    High,
}

/// s から根の手前まで n ページ足す (Linux の page_counter_try_charge)。上限をこえるところがあれば、そこまでに足した
/// ぶんを戻して、そのところ (Linux の mem_over_limit) を返す。いちばん多かったときも上げる
// [lockless]
pub fn try_charge(s: u16, n: u64, lim: Limit) -> Result<(), u16> {
    let mut c = s;
    while let Some(m) = get(c) {
        let new = m.usage.fetch_add(n, AcqRel) + n;
        let cap = match lim {
            Limit::None => u64::MAX,
            Limit::Max => m.max.load(Relaxed),
            Limit::High => m.max.load(Relaxed).min(m.high.load(Relaxed)),
        };
        if new > cap {
            m.usage.fetch_sub(n, AcqRel);
            let mut u = s;
            while u != c {
                let Some(x) = get(u) else { break };
                x.usage.fetch_sub(n, AcqRel);
                u = x.parent.load(Relaxed);
            }
            return Err(c);
        }
        m.watermark.fetch_max(new, Relaxed);
        m.local_wm.fetch_max(new, Relaxed);
        c = m.parent.load(Relaxed);
    }
    Ok(())
}

/// s から根の手前まで n ページ引く
// [lockless]
pub fn uncharge(s: u16, n: u64) {
    for (_, m) in chain(s) {
        m.usage.fetch_sub(n, AcqRel);
    }
}

/// s から根の手前のどこかが memory.high をこえている (Linux の try_charge の終わりの mem_high)
// [lockless]
pub fn over_high(s: u16) -> bool {
    chain(s).any(|(_, m)| m.usage.load(Relaxed) > m.high.load(Relaxed))
}

/// 種類ごとの memory.stat の数 (s から根の手前まで)
// [lockless]
fn stat_add(s: u16, kind: u16, d: i64) {
    let (a, b) = match kind {
        ANON => (S_ANON, None),
        FILE => (S_FILE, None),
        SHMEM => (S_SHMEM, Some(S_FILE)),
        PGTABLE => (S_PGTABLE, Some(S_KERNEL)),
        KSTACK => (S_KSTACK, Some(S_KERNEL)),
        _ => return,
    };
    for (_, m) in chain(s) {
        m.stat[a].fetch_add(d, Relaxed);
        if let Some(b) = b {
            m.stat[b].fetch_add(d, Relaxed);
        }
    }
}

/// 足したページの持ち主を書く (try_charge のあとに)
// [lockless]
fn commit(s: u16, page: *mut u8, kind: u16) {
    let t = OWNER.load(Acquire);
    let i = crate::kalloc::page_index(page);
    if t.is_null() || i >= OWNER_N.load(Relaxed) {
        uncharge(s, 1);
        return;
    }
    // SAFETY: i は表の中 (上で見た)
    let old = unsafe { &*t.add(i) }.swap(s | kind << 12, AcqRel);
    stat_add(s, kind, 1);
    if old != 0 {
        // もう charge してあった (同じページを 2 度): 前のものを外す
        uncharge(old & SLOT_MASK, 1);
        stat_add(old & SLOT_MASK, old >> 12, -1);
    }
}

/// いまのタスクの入れものに page (kalloc のページ) を kind で足す。上限 (lim) をこえるなら足さずに false
/// (入れもののないタスクと、カーネルのスレッドはなにもしない)。大きなロックの道で high をこえたら、ユーザーへ戻るときに
/// 待たせる印をつける。1 ページずつ charge するので、memory.current は使っているページの数そのもの
/// aios がえらんだちがい (memcg-exact-charge): Linux は CPU ごとに 64 ページずつまとめて charge して先にとっておく
/// (MEMCG_CHARGE_BATCH) ので、memory.current が使っているより多く見え、とっておいたぶんで触るあいだは増えない
// [lockless]
pub fn charge(page: *mut u8, kind: u16, lim: Limit) -> bool {
    // 入れものをまだ作っていない (起動のときのページ表など: いまのタスクもまだないかもしれない)
    if OWNER.load(Relaxed).is_null() {
        return true;
    }
    let p = crate::proc::current();
    let s = p.memcg;
    if s == 0 {
        return true;
    }
    if try_charge(s, 1, lim).is_err() {
        return false;
    }
    commit(s, page, kind);
    // high か (上限を見ない charge: ファイルのページで) max をこえたら、ユーザーへ戻る前に回収する
    if lim != Limit::High && (over_high(s) || (lim == Limit::None && over_limit(s))) {
        p.memcg_high = p.memcg_high.saturating_add(1);
    }
    true
}

/// タスクを作るとき: 新しいタスクのカーネルのスタック (n ページ) を、いまの (作る) タスクの入れものに足す (Linux の
/// memcg_charge_kernel_stack と account_kernel_stack: 新しいタスクが入る入れもの (CLONE_INTO_CGROUP) でなく、作った
/// タスクのもの。移っても戻らない)。上限を見ずに足し、high か max をこえたらユーザーへ戻る前に回収する。足した入れもの
/// (0 は根: 足さない)。タスクが終わるときに uncharge_stack で外す
pub fn charge_stack(n: u64) -> u16 {
    let p = crate::proc::current();
    let s = p.memcg;
    if s == 0 || try_charge(s, n, Limit::None).is_err() {
        return 0;
    }
    stat_add(s, KSTACK, n as i64);
    if over_high(s) || over_limit(s) {
        p.memcg_high = p.memcg_high.saturating_add(n as u32);
    }
    s
}

/// charge_stack で足したスタックを外す (Linux の exit_task_stack_account: タスクが終わるとき)
pub fn uncharge_stack(s: u16, n: u64) {
    if s != 0 {
        uncharge(s, n);
        stat_add(s, KSTACK, -(n as i64));
    }
}

/// スワップのスロットを 1 つ、s から根の手前まで足す (Linux の __mem_cgroup_try_charge_swap: 無名のページを追い出すとき)。
/// memory.swap.max をこえるところがあれば足さずに、s の memory.swap.events に max と fail を数えて false。いちばん多かった
/// ときも上げる
pub fn try_charge_swap(s: u16) -> bool {
    let mut c = s;
    while let Some(m) = get(c) {
        let new = m.swap.fetch_add(1, AcqRel) + 1;
        if new > m.swap_max.load(Relaxed) {
            m.swap.fetch_sub(1, AcqRel);
            let mut u = s;
            while u != c {
                let Some(x) = get(u) else { break };
                x.swap.fetch_sub(1, AcqRel);
                u = x.parent.load(Relaxed);
            }
            notify(s, E_SWAP_MAX);
            notify(s, E_SWAP_FAIL);
            return false;
        }
        m.swap_wm.fetch_max(new, Relaxed);
        m.swap_local_wm.fetch_max(new, Relaxed);
        c = m.parent.load(Relaxed);
    }
    true
}

/// try_charge_swap で足したスロットを外す (だれも使わなくなったとき: swap.rs の free)
pub fn uncharge_swap(s: u16) {
    for (_, m) in chain(s) {
        m.swap.fetch_sub(1, AcqRel);
    }
}

/// s がまだスワップへ追い出せるページの数 (s から根の手前までの memory.swap.max ののこりのいちばん小さいもの。Linux の
/// mem_cgroup_get_nr_swap_pages: 0 なら無名のページは回収しない)
pub fn swap_room(s: u16) -> u64 {
    chain(s).map(|(_, m)| m.swap_max.load(Relaxed).saturating_sub(m.swap.load(Relaxed))).min().unwrap_or(u64::MAX)
}

/// s から根の手前のどこかが memory.max をこえている (上限を見ない charge のあと: ファイルのページ)
// [lockless]
pub fn over_limit(s: u16) -> bool {
    chain(s).any(|(_, m)| m.usage.load(Relaxed) > m.max.load(Relaxed))
}

/// page (kalloc のページ) を charge した入れもの (していなければ 0)。入れものの中の回収 (ext4 のキャッシュ) が見る
pub fn owner(page: *mut u8) -> u16 {
    let t = OWNER.load(Acquire);
    let i = crate::kalloc::page_index(page);
    if t.is_null() || i >= OWNER_N.load(Relaxed) {
        return 0;
    }
    // SAFETY: i は表の中 (上で見た)
    unsafe { &*t.add(i) }.load(Relaxed) & SLOT_MASK
}

/// kalloc::free から: ページ (番号 i) を charge していれば外す (Linux の mem_cgroup_uncharge)
// [lockless]
#[inline]
pub fn freed(i: usize) {
    let t = OWNER.load(Relaxed);
    if t.is_null() || i >= OWNER_N.load(Relaxed) {
        return;
    }
    // SAFETY: i は表の中
    let e = unsafe { &*t.add(i) };
    if e.load(Relaxed) == 0 {
        return;
    }
    let e = e.swap(0, AcqRel);
    if e != 0 {
        let s = e & SLOT_MASK;
        stat_add(s, e >> 12, -1);
        uncharge(s, 1);
    }
}

/// できごとを数える (s から根の手前まで: memory.stat の pgfault など)
// [lockless]
pub fn vm_event(s: u16, v: usize, n: u64) {
    for (_, m) in chain(s) {
        m.vm[v].fetch_add(n, Relaxed);
    }
}

/// memory.events のできごと (Linux の __memcg_memory_event): s の events.local と、s から根の手前までの events
/// (memory_localevents なら s だけ)。知らせる入れもの (s から上へ) を f に渡す (local か)
pub fn event(s: u16, e: usize, mut f: impl FnMut(u64, bool)) {
    let Some(m) = get(s) else { return };
    m.ev_local[e].fetch_add(1, Relaxed);
    f(m.cg.load(Relaxed), true);
    for (_, x) in chain(s) {
        x.ev[e].fetch_add(1, Relaxed);
        f(x.cg.load(Relaxed), false);
        if LOCAL_EVENTS.load(Relaxed) {
            break;
        }
    }
}

/// cgroup.rs のもの (main.rs が register_hooks で置く)
#[derive(Clone, Copy)]
pub struct Hooks {
    /// cgroup の番号から、そこにいるタスクの入れもの (clone3 の CLONE_INTO_CGROUP)
    pub of_cgroup: fn(u64) -> u16,
    /// charge が memory.max でしくじった (over は上限をこえた入れもの。大きなロックを持って): 回収するか、OOM で
    /// 入れものの中のものを殺す。やりなおしてよければ true (いまのタスクが殺されたなら false)
    pub oom: fn(u16) -> bool,
    /// ユーザーへ戻る前: memory.high をこえて charge したぶん (Proc の memcg_high) を回収して待たせる。上限を見ない
    /// charge (ファイルのページ) で memory.max をこえたものも回収する
    pub high: fn(),
    /// memory.events / memory.swap.events のできごとを数えて、そのファイルを見張っているものに知らせる
    pub event: fn(u16, usize),
}
static HOOKS: crate::cell::Early<Option<Hooks>> = crate::cell::Early::new(None);

pub fn register_hooks(h: Hooks) {
    HOOKS.set(Some(h));
}

pub fn of_cgroup(id: u64) -> u16 {
    HOOKS.get().map_or(0, |h| (h.of_cgroup)(id))
}

/// memory.events / memory.swap.events のできごと (cgroup.rs が数えて知らせる)
pub fn notify(s: u16, e: usize) {
    if let Some(h) = HOOKS.get() {
        (h.event)(s, e);
    }
}

/// charge がしくじったあと (大きなロックを持って): やりなおしてよいか
pub fn oom(over: u16) -> bool {
    HOOKS.get().is_some_and(|h| (h.oom)(over))
}

/// ユーザーへ戻る前に (Proc の memcg_high があるとき)
pub fn handle_high() {
    if let Some(h) = HOOKS.get() {
        (h.high)();
    }
    crate::proc::current().memcg_high = 0;
}

/// いまのタスクの入れもので、memory.max をこえるところ (いまこえているもの: なければ 0)。charge のしくじりのあとに
pub fn over_max(s: u16) -> u16 {
    chain(s).find(|(_, m)| m.usage.load(Relaxed) + 1 > m.max.load(Relaxed)).map_or(0, |(c, _)| c)
}
