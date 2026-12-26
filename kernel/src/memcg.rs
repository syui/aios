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
//   ヒープ     カーネルのヒープ (heap.rs) のブロックは、取ったタスクの入れものに (札が番号を持つ。Linux の slab と obj_cgroup)。バイトで
//              数え、4 KiB ごとに 1 ページを足す。上限を見ずに足して、こえたらユーザーへ戻る前に回収し、それでもこえていれば、ヒープを
//              いちばんためているものを殺す。プロセスが終わってものこる、みんなの覚え (パスの覚えなど) はだれのものでもない。パイプの中身の
//              ページも (KPAGE)
//   スタック   タスクを作るときに、カーネルのスタック (proc.rs の 16 KiB) を作るタスクの入れものに足し (Linux の
//              memcg_charge_kernel_stack)、終わるときに外す (memory.stat の kernel_stack と kernel)
//   消えかけ   rmdir / -memory した入れものは、ページがなくなるまで番号を空けない (Linux の dying の memcg: 親の
//              usage にもそのぶん残る)。cgroup.rs の片づけ (sweep) が、ページがなくなってから release する
//   v1         cgroup v1 の木の入れもの (mount -t cgroup -o memory: Linux の MEMCG_V1) も同じ。v1 にだけあるもの:
//              memory とスワップをあわせた上限 (memsw_max: Linux の memsw の page_counter。charge は memory より先に
//              見る) といちばん多かったとき、上限に当たった数 (failcnt と memsw_failcnt: Linux の track_failcnt)、
//              kmem (ページ表とスタック) のいちばん多かったとき、swappiness、oom_kill_disable と under_oom、
//              memory.stat の pgpgin と pgpgout
//   しきい値   v1 の cgroup.event_control の usage と memsw のしきい値 (Linux の mem_cgroup_threshold)。cgroup.rs が
//              入れものごとに、いまの usage をはさむしきい値の窓 (下と上) を置く。charge と uncharge (スワップも) で窓を
//              出たら印をつけ、ユーザーから大きなロックの道へ入ったところとロックなしの速い道のあと (trap.rs が events_due
//              を呼ぶ) で cgroup.rs がこえたしきい値の eventfd に知らせる (Linux は charge のその場で: aios の charge は
//              ロックなしの道からもする)。
//              根は数えていないので、ユーザーのページの出入り 128 ごとに印をつける (ROOT_WATCH、ROOT_DUE)
use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::vec::Vec;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, AtomicI64, AtomicPtr, AtomicU16, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering::*};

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

/// カーネルのヒープのブロック (Linux の slab: kernel にも数える)。持ち主の表でなく、ブロックの札が箱を持つ (heap.rs。heap_add)
pub const SLAB: u16 = 6;
/// カーネルが持つページ (パイプの中身。kernel に数える)
pub const KPAGE: u16 = 7;

/// memory.stat の数 (ページ)
pub const S_ANON: usize = 0;
pub const S_FILE: usize = 1;
pub const S_KERNEL: usize = 2;
pub const S_PGTABLE: usize = 3;
pub const S_SHMEM: usize = 4;
pub const S_KSTACK: usize = 5;
pub const S_SLAB: usize = 6;
pub const NSTAT: usize = 7;

/// memory.stat の、できごとの数 (Linux の memcg_vm_event_stat と pgscan / pgsteal)
pub const V_PGFAULT: usize = 0;
pub const V_PGMAJFAULT: usize = 1;
pub const V_PGSCAN_DIRECT: usize = 2;
pub const V_PGSTEAL_DIRECT: usize = 3;
pub const V_PGSCAN_PROACTIVE: usize = 4;
pub const V_PGSTEAL_PROACTIVE: usize = 5;
pub const V_PSWPIN: usize = 6;
pub const V_PSWPOUT: usize = 7;
/// charge と uncharge したユーザーのページ (無名、ファイル、shmem: v1 の memory.stat の pgpgin と pgpgout)
pub const V_PGPGIN: usize = 8;
pub const V_PGPGOUT: usize = 9;
/// 捨てたファイルのページを読みなおしたもの、そのうちすぐのもの、2 度目からのもの (workingset.rs)
pub const V_WS_REFAULT: usize = 10;
pub const V_WS_ACTIVATE: usize = 11;
pub const V_WS_RESTORE: usize = 12;
pub const NVM: usize = 13;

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
    /// ここのタスクが取ったまま、まだ返していないヒープのバイト (子孫はふくまない。その 4 KiB ごとを、ページとして usage に)。
    /// 番号を使いまわしても 0 に戻さない: 足すのと引くのが、いつも同じ数になるように
    pub heap: AtomicI64,
    pub vm: [AtomicU64; NVM],
    pub ev: [AtomicU64; NEV],
    pub ev_local: [AtomicU64; NEV],
    pub oom_group: AtomicBool,
    /// v1: memory.memsw.limit_in_bytes (memory とスワップをあわせたもの: usage + swap の上限) と、そのいちばん多かったとき
    pub memsw_max: AtomicU64,
    pub memsw_wm: AtomicU64,
    /// v1: memory の上限と memsw の上限に当たって charge にしくじった数 (memory.failcnt と memory.memsw.failcnt)
    pub failcnt: AtomicU64,
    pub memsw_failcnt: AtomicU64,
    /// v1: kmem (memory.stat の kernel: ページ表とスタック) のいちばん多かったとき
    pub kmem_wm: AtomicU64,
    /// v1: memory.kmem.tcp.limit_in_bytes (覚えて見せるだけ。aios はソケットのメモリを数えない)
    pub tcp_max: AtomicU64,
    /// v1: memory.swappiness (Linux の memcg->swappiness: 作るときに親のもの。0 なら回収で無名のページを追い出さない)
    pub swappiness: AtomicU32,
    /// v1: memory.oom_control の oom_kill_disable (上限に当たったら殺さずに待たせる。作るときに親のもの) と
    /// under_oom (ここか祖先で上限に当たって待っているタスクの数: Linux の mem_cgroup_mark_under_oom)
    pub oom_kill_disable: AtomicBool,
    pub under_oom: AtomicU32,
    /// v1 の木のもの (回収の swappiness はこの入れもののもの。v2 は vm.swappiness)
    pub v1: AtomicBool,
    /// v1: cgroup.event_control のしきい値の窓 (Linux の current_threshold の前後): usage が thr_lo より下か thr_hi 以上、
    /// memsw (usage + swap) が msw_lo より下か msw_hi 以上になったら thr_due の印をつける。しきい値がなければ watch は
    /// false (charge は見ない)
    pub watch: AtomicBool,
    pub thr_lo: AtomicU64,
    pub thr_hi: AtomicU64,
    pub msw_lo: AtomicU64,
    pub msw_hi: AtomicU64,
    pub thr_due: AtomicBool,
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
            heap: AtomicI64::new(0),
            stat: [const { AtomicI64::new(0) }; NSTAT],
            vm: [const { AtomicU64::new(0) }; NVM],
            ev: [const { AtomicU64::new(0) }; NEV],
            ev_local: [const { AtomicU64::new(0) }; NEV],
            oom_group: AtomicBool::new(false),
            memsw_max: AtomicU64::new(MAX),
            memsw_wm: AtomicU64::new(0),
            failcnt: AtomicU64::new(0),
            memsw_failcnt: AtomicU64::new(0),
            kmem_wm: AtomicU64::new(0),
            tcp_max: AtomicU64::new(MAX),
            swappiness: AtomicU32::new(60),
            oom_kill_disable: AtomicBool::new(false),
            under_oom: AtomicU32::new(0),
            v1: AtomicBool::new(false),
            watch: AtomicBool::new(false),
            thr_lo: AtomicU64::new(0),
            thr_hi: AtomicU64::new(u64::MAX),
            msw_lo: AtomicU64::new(0),
            msw_hi: AtomicU64::new(u64::MAX),
            thr_due: AtomicBool::new(false),
        }
    }

    /// 作りなおす (空いていた番号をまた使う。Linux の mem_cgroup_css_alloc: 上限は max、ほかは 0)
    fn reset(&self, parent: u16, cg: u64) {
        self.parent.store(parent, Relaxed);
        self.cg.store(cg, Relaxed);
        for a in [
            &self.usage,
            &self.watermark,
            &self.local_wm,
            &self.low,
            &self.min,
            &self.swap,
            &self.swap_wm,
            &self.swap_local_wm,
            &self.memsw_wm,
            &self.failcnt,
            &self.memsw_failcnt,
            &self.kmem_wm,
        ] {
            a.store(0, Relaxed);
        }
        for a in [&self.max, &self.high, &self.swap_max, &self.swap_high, &self.memsw_max, &self.tcp_max] {
            a.store(MAX, Relaxed);
        }
        for a in &self.stat {
            a.store(0, Relaxed);
        }
        for a in self.vm.iter().chain(&self.ev).chain(&self.ev_local) {
            a.store(0, Relaxed);
        }
        self.oom_group.store(false, Relaxed);
        // v1 の swappiness と oom_kill_disable は親のもの (Linux の mem_cgroup_css_alloc。根の swappiness は vm.swappiness)
        let up = get(parent);
        self.swappiness.store(up.map_or(crate::vm::SWAPPINESS.load(Relaxed) as u32, |p| p.swappiness.load(Relaxed)), Relaxed);
        self.oom_kill_disable.store(up.is_some_and(|p| p.oom_kill_disable.load(Relaxed)), Relaxed);
        self.under_oom.store(0, Relaxed);
        self.v1.store(false, Relaxed);
        self.set_window(false, (0, u64::MAX), (0, u64::MAX));
        self.thr_due.store(false, Relaxed);
        self.state.store(LIVE, Release);
    }

    /// memory とスワップをあわせたもの (v1 の memsw.usage_in_bytes)
    pub fn memsw(&self) -> u64 {
        self.usage.load(Relaxed) + self.swap.load(Relaxed)
    }

    /// memory.max と v1 の memsw の上限を、こえているページの数 (大きいほう)
    // [lockless]
    pub fn over(&self) -> u64 {
        self.short(0)
    }

    /// あと n ページ足すと、memory.max と v1 の memsw の上限をこえるページの数
    // [lockless]
    pub fn short(&self, n: u64) -> u64 {
        let u = self.usage.load(Relaxed) + n;
        u.saturating_sub(self.max.load(Relaxed)).max((u + self.swap.load(Relaxed)).saturating_sub(self.memsw_max.load(Relaxed)))
    }

    /// あと n ページ足しても memory.max と v1 の memsw の上限をこえない
    pub fn fits(&self, n: u64) -> bool {
        self.short(n) == 0
    }

    /// v1 の memsw の上限に当たっている (スワップへ追い出しても空かない: Linux の MEMCG_RECLAIM_MAY_SWAP を落とす)
    pub fn memsw_full(&self) -> bool {
        self.memsw() >= self.memsw_max.load(Relaxed)
    }

    /// まだページを持つか (消えかけのものを空けてよいか)
    pub fn empty(&self) -> bool {
        self.usage.load(Acquire) == 0 && self.swap.load(Acquire) == 0 && self.heap.load(Acquire) == 0
    }

    /// しきい値の窓を置く (cgroup.rs: 大きなロックを持って)。置くあいだに窓を出たかもしれないので、いまの usage でも見る
    pub fn set_window(&self, watch: bool, thr: (u64, u64), msw: (u64, u64)) {
        self.thr_lo.store(thr.0, Relaxed);
        self.thr_hi.store(thr.1, Relaxed);
        self.msw_lo.store(msw.0, Relaxed);
        self.msw_hi.store(msw.1, Relaxed);
        self.watch.store(watch, Release);
        if watch {
            self.check(self.usage.load(Relaxed));
        }
    }

    /// usage (変わったあと) か memsw が、しきい値の窓を出たら印をつける (watch のときに)
    // [lockless]
    pub fn check(&self, usage: u64) {
        let sw = usage + self.swap.load(Relaxed);
        if usage < self.thr_lo.load(Relaxed) || usage >= self.thr_hi.load(Relaxed) || sw < self.msw_lo.load(Relaxed) || sw >= self.msw_hi.load(Relaxed) {
            self.thr_due.store(true, Relaxed);
            EVENTS_DUE.store(true, Release);
        }
    }
}

static SLOTS: [AtomicPtr<Memcg>; NSLOT] = [const { AtomicPtr::new(null_mut()) }; NSLOT];
/// ページの持ち主の表 (kalloc のページの番号で引く。入れものの番号 | 種類 << 12。0 は charge していない)
static OWNER: AtomicPtr<AtomicU16> = AtomicPtr::new(null_mut());
static OWNER_N: AtomicUsize = AtomicUsize::new(0);
/// memory_localevents (マウントのオプション: memory.events を events.local と同じく、その入れもののものだけに。
/// Linux の CGRP_ROOT_MEMORY_LOCAL_EVENTS)
pub static LOCAL_EVENTS: AtomicBool = AtomicBool::new(false);
/// しきい値の窓を出た入れものがある (thr_due。events_due が cgroup.rs に知らせさせる)
static EVENTS_DUE: AtomicBool = AtomicBool::new(false);
/// v1 の根の memory のしきい値がある (cgroup.rs が置く)。根の usage はシステムぜんたいで数えていないので、Linux の
/// memcg1_check_events のように、ユーザーのページの出入り 128 ごとに見る印 (ROOT_DUE) をつける
pub static ROOT_WATCH: AtomicBool = AtomicBool::new(false);
pub static ROOT_DUE: AtomicBool = AtomicBool::new(false);
static ROOT_EVENTS: AtomicU64 = AtomicU64::new(0);

/// ユーザーのページ (kind) を 1 つ足したか外した (根のページを外すのは数えない: Linux の uncharge_folio は根の
/// nr_memory を足さない)。128 ごとに根のしきい値を見る印をつける
// [lockless]
#[inline]
fn root_event(kind: u16) {
    if ROOT_WATCH.load(Relaxed) && matches!(kind, ANON | FILE | SHMEM) && ROOT_EVENTS.fetch_add(1, Relaxed) % 128 == 127 {
        ROOT_DUE.store(true, Relaxed);
        EVENTS_DUE.store(true, Release);
    }
}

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
/// ぶんを戻して、そのところ (Linux の mem_over_limit) を返す。いちばん多かったときも上げる。v1 の memsw の上限 (usage +
/// swap) は memory の上限より先に見る (Linux の try_charge_memcg の do_memsw_account)。memory.max と memsw に当たったら
/// failcnt を数える (速い道の high はのぞく: 大きなロックの道でもう一度 max で見る)
// [lockless]
pub fn try_charge(s: u16, n: u64, lim: Limit) -> Result<(), u16> {
    let mut c = s;
    while let Some(m) = get(c) {
        let new = m.usage.fetch_add(n, AcqRel) + n;
        let swap = m.swap.load(Relaxed);
        let (max, cap) = match lim {
            Limit::None => (u64::MAX, u64::MAX),
            Limit::Max => (m.max.load(Relaxed), m.max.load(Relaxed)),
            Limit::High => (m.max.load(Relaxed), m.max.load(Relaxed).min(m.high.load(Relaxed))),
        };
        let memsw_over = lim != Limit::None && new + swap > m.memsw_max.load(Relaxed);
        if memsw_over || new > cap {
            if memsw_over {
                m.memsw_failcnt.fetch_add(1, Relaxed);
            } else if new > max && lim == Limit::Max {
                m.failcnt.fetch_add(1, Relaxed);
            }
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
        m.memsw_wm.fetch_max(new + swap, Relaxed);
        if m.watch.load(Relaxed) {
            m.check(new);
        }
        c = m.parent.load(Relaxed);
    }
    Ok(())
}

/// s から根の手前まで n ページ引く
// [lockless]
pub fn uncharge(s: u16, n: u64) {
    for (_, m) in chain(s) {
        let new = m.usage.fetch_sub(n, AcqRel).saturating_sub(n);
        if m.watch.load(Relaxed) {
            m.check(new);
        }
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
        SLAB => (S_SLAB, Some(S_KERNEL)),
        KPAGE => (S_KERNEL, None),
        ANON => (S_ANON, None),
        FILE => (S_FILE, None),
        SHMEM => (S_SHMEM, Some(S_FILE)),
        PGTABLE => (S_PGTABLE, Some(S_KERNEL)),
        KSTACK => (S_KSTACK, Some(S_KERNEL)),
        _ => return,
    };
    let user = matches!(kind, ANON | FILE | SHMEM);
    for (_, m) in chain(s) {
        for i in [Some(a), b].into_iter().flatten() {
            let new = m.stat[i].fetch_add(d, Relaxed) + d;
            if i == S_KERNEL {
                m.kmem_wm.fetch_max(new.max(0) as u64, Relaxed);
            }
        }
        if user {
            m.vm[if d > 0 { V_PGPGIN } else { V_PGPGOUT }].fetch_add(d.unsigned_abs(), Relaxed);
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
        root_event(kind);
        return true;
    }
    if try_charge(s, 1, lim).is_err() {
        return false;
    }
    commit(s, page, kind);
    root_event(kind);
    // high か (上限を見ない charge: ファイルのページで) max をこえたら、ユーザーへ戻る前に回収する
    if lim != Limit::High && (over_high(s) || (lim == Limit::None && over_limit(s))) {
        p.memcg_high = p.memcg_high.saturating_add(1);
    }
    true
}

/// 箱 s のものがヒープに n バイト取った (heap.rs: ブロックに札をつけたとき)。4 KiB をまたいだら、そのページを足す (Linux の
/// obj_cgroup_charge)。取るところは途中でやめられないので上限を見ずに足し、high か max をこえたら、ユーザーへ戻る前に回収する。
/// ヒープは大きなロックの外からも取るので、ここから下は atomic だけで
pub fn heap_add(s: u16, n: usize) {
    heap_move(s, n as i64);
}

/// 箱 s の札のブロック n バイトを返した
pub fn heap_sub(s: u16, n: usize) {
    heap_move(s, -(n as i64));
}

#[inline]
fn heap_move(s: u16, n: i64) {
    const SHIFT: u32 = crate::memlayout::PGSIZE.trailing_zeros();
    let Some(m) = get(s) else { return };
    let old = m.heap.fetch_add(n, AcqRel);
    // (切り捨ての割り算: ほかの CPU の足すのと引くのが前後して、しばらく負になっても合う)
    let d = ((old + n) >> SHIFT) - (old >> SHIFT);
    if d != 0 {
        heap_pages(s, d);
    }
}

fn heap_pages(s: u16, d: i64) {
    if d < 0 {
        uncharge(s, d.unsigned_abs());
        stat_add(s, SLAB, d);
        return;
    }
    let _ = try_charge(s, d as u64, Limit::None);
    stat_add(s, SLAB, d);
    if (over_high(s) || over_limit(s))
        && let Some(p) = crate::proc::try_current()
    {
        p.memcg_high = p.memcg_high.saturating_add(d as u32);
    }
}

/// s から根の手前のどこかで、捨てられるもの (ファイルのページ) のほかに bytes 足すと memory.max をこえる
pub fn full(s: u16, bytes: usize) -> bool {
    let n = bytes.div_ceil(crate::memlayout::PGSIZE) as u64;
    chain(s).any(|(_, m)| {
        let st = |i: usize| m.stat[i].load(Relaxed).max(0) as u64;
        m.usage.load(Relaxed).saturating_sub(st(S_FILE).saturating_sub(st(S_SHMEM))) + n > m.max.load(Relaxed)
    })
}

/// 消えかけで、ヒープのブロックのほかには何も持たない入れものが、least こ以上あるか。あれば、そのブロックを、消えていない先祖のものに
/// (Linux の reparent_objcgs)。ヒープを 1 度歩くので、まとめて
pub fn reparent(least: usize) -> bool {
    let only_heap = |s: u16| get(s).is_some_and(|m| m.state.load(Acquire) == DYING && m.heap.load(Relaxed) > 0 && m.swap.load(Relaxed) == 0 && m.usage.load(Relaxed) as i64 <= m.heap.load(Relaxed) >> 12);
    if (1..NSLOT as u16).filter(|&s| only_heap(s)).count() < least {
        return false;
    }
    let to: Vec<u16> = (0..NSLOT as u16)
        .map(|s| if s != 0 && only_heap(s) { chain(s).find(|(_, m)| m.state.load(Acquire) == LIVE).map_or(0, |(c, _)| c) } else { s })
        .collect();
    crate::heap::adopt(&to);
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
        if m.watch.load(Relaxed) {
            m.check(m.usage.load(Relaxed));
        }
        c = m.parent.load(Relaxed);
    }
    true
}

/// try_charge_swap で足したスロットを外す (だれも使わなくなったとき: swap.rs の free)
pub fn uncharge_swap(s: u16) {
    for (_, m) in chain(s) {
        m.swap.fetch_sub(1, AcqRel);
        if m.watch.load(Relaxed) {
            m.check(m.usage.load(Relaxed));
        }
    }
}

/// s がまだスワップへ追い出せるページの数 (s から根の手前までの memory.swap.max ののこりのいちばん小さいもの。Linux の
/// mem_cgroup_get_nr_swap_pages: 0 なら無名のページは回収しない)
pub fn swap_room(s: u16) -> u64 {
    chain(s).map(|(_, m)| m.swap_max.load(Relaxed).saturating_sub(m.swap.load(Relaxed))).min().unwrap_or(u64::MAX)
}

/// s から根の手前のどこかが memory.max (か v1 の memsw の上限) をこえている (上限を見ない charge のあと: ファイルのページ)
// [lockless]
pub fn over_limit(s: u16) -> bool {
    chain(s).any(|(_, m)| m.over() > 0)
}

/// s と子孫が使っているページの数
pub fn usage(s: u16) -> u64 {
    get(s).map_or(0, |m| m.usage.load(Relaxed))
}

/// s から根の手前までの、いちばん小さい memory.max か memory.high (ページの数。入れもののないタスクは u64::MAX)
pub fn cap(s: u16) -> u64 {
    chain(s).map(|(_, m)| m.max.load(Relaxed).min(m.high.load(Relaxed))).min().unwrap_or(u64::MAX)
}

/// 入れものごとの、キャッシュのページの列 (Linux の入れものごとの LRU: lruvec)。K はページをさがす鍵 (ext4 のブロック、写しの表の
/// 鍵)。入れものの中の回収は、その入れものと子孫の列だけを見る: 前は機械ぜんぶのキャッシュを古いものから見ていて、小さな
/// 入れもの 1 つが上限に当たると、回収のたびに何万ものブロックをめぐり、大きなロックを持ったまま何秒も止まった。
/// 列に入れるのは、charge したページを表に足すとき。表から外すときは列をさわらず、見つけた古い鍵はそのとき捨てる
pub struct Lists<K> {
    by: BTreeMap<u16, VecDeque<K>>,
    n: usize,
}

/// Lists::walk の答え
pub enum Next<K> {
    /// まだ捨てられない: 列の後ろへ
    Keep,
    /// 列の後ろへ、この鍵で
    Again(K),
    /// 列から外す (捨てたか、もう表にないか、ほかの入れもののもの)
    Drop,
    /// ここまで (この鍵は列に残す)
    Stop,
}

impl<K: Copy + Ord> Lists<K> {
    pub const fn new() -> Self {
        Lists { by: BTreeMap::new(), n: 0 }
    }

    /// 表に足したページ page の鍵 k (印つきでよい) を、その持ち主の入れものの列に
    // [lockless]
    pub fn add(&mut self, page: *mut u8, k: K) {
        let s = owner(page);
        if s != 0 {
            self.by.entry(s).or_default().push_back(k);
            self.n += 1;
        }
    }

    /// 古い鍵がたまりすぎた (表には live こしかない): tidy で作りなおす
    // [lockless]
    pub fn crowded(&self, live: usize) -> bool {
        self.n > 2 * live + 4096
    }

    /// いまも表にあって (page_of) その入れもののものだけを、1 つずつのこす
    // [lockless]
    pub fn tidy(&mut self, page_of: impl Fn(&K) -> Option<*mut u8>) {
        for (&s, q) in self.by.iter_mut() {
            let mut seen = BTreeSet::new();
            q.retain(|k| page_of(k).is_some_and(|p| owner(p) == s) && seen.insert(*k));
        }
        self.by.retain(|_, q| !q.is_empty());
        self.n = self.by.values().map(|q| q.len()).sum();
    }

    /// 入れもの s とその子孫の列を、古いものから、それぞれ look こまで (多くて 1 周) 見る。f に (列の入れもの, 鍵)
    pub fn walk(&mut self, s: u16, look: usize, mut f: impl FnMut(u16, K) -> Next<K>) {
        for (&c, q) in self.by.iter_mut().filter(|(c, _)| descends(**c, s)) {
            for _ in 0..q.len().min(look) {
                let Some(k) = q.pop_front() else { break };
                match f(c, k) {
                    Next::Keep => q.push_back(k),
                    Next::Again(k) => q.push_back(k),
                    Next::Drop => self.n -= 1,
                    Next::Stop => {
                        q.push_front(k);
                        return;
                    }
                }
            }
        }
        self.by.retain(|_, q| !q.is_empty());
    }
}

/// page (kalloc のページ) を charge した入れもの (していなければ 0)。入れものの中の回収 (ext4 のキャッシュ) が見る
// [lockless]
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
        root_event(e >> 12);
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
    /// これから n ページ足す: memory.max に入るように、先に回収する (空かなければ、そのまま)
    pub room: fn(u64),
    /// memory.events / memory.swap.events のできごとを数えて、そのファイルを見張っているものに知らせる
    pub event: fn(u16, usize),
    /// v1 のしきい値の窓を出た入れもの (thr_due) の、こえたしきい値の eventfd に知らせる (大きなロックを持って)
    pub thresholds: fn(),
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

/// しきい値を見る印がある (trap.rs: ロックなしの道で charge したあと、ユーザーへ戻る前に events_due を呼ぶか)
#[inline]
pub fn due() -> bool {
    EVENTS_DUE.load(Relaxed)
}

/// ユーザーから大きなロックの道へ入ったところで (trap.rs): しきい値の窓を出た入れものがあれば、cgroup.rs が知らせる
#[inline]
pub fn events_due() {
    if EVENTS_DUE.load(Relaxed)
        && EVENTS_DUE.swap(false, Acquire)
        && let Some(h) = HOOKS.get()
    {
        (h.thresholds)();
    }
}

/// charge がしくじったあと (大きなロックを持って): やりなおしてよいか
pub fn oom(over: u16) -> bool {
    HOOKS.get().is_some_and(|h| (h.oom)(over))
}

/// これより多くのページを上限をこえて足したら、1 回の呼び出しのとちゅうでも払う (Linux の MEMCG_CHARGE_BATCH)
pub const OVER_BATCH: u32 = 64;

/// ユーザーへ戻る前と、長い呼び出しのとちゅうで (proc::give_way): Proc の memcg_high があるとき
pub fn handle_high() {
    if core::mem::replace(&mut crate::proc::current().memcg_paying, true) {
        return;
    }
    if let Some(h) = HOOKS.get() {
        (h.high)();
    }
    let p = crate::proc::current();
    (p.memcg_high, p.memcg_paying) = (0, false);
}

/// いまのタスクが、これから bytes ずつ読み書きしたい (何も借りていないところから。vm::free_room): 入れものに入るように先に回収して、
/// 1 度に使ってよいバイト数を返す (入れものの 1/16 まで: 写すバッファと、キャッシュの両方を持つ。ext4 のキャッシュは 1 ブロックに
/// 1 ページなので、1 KiB のブロックなら 4 倍)
pub fn free_room(bytes: usize) -> usize {
    let s = crate::proc::try_current().map_or(0, |p| p.memcg);
    if s == 0 {
        return bytes;
    }
    const PG: usize = crate::memlayout::PGSIZE;
    let bytes = bytes.min((cap(s) as usize).saturating_mul(PG / 16).max(64 << 10));
    let n = (2 * bytes).div_ceil(PG) as u64;
    if chain(s).any(|(_, m)| !m.fits(n))
        && let Some(h) = HOOKS.get()
    {
        (h.room)(n);
    }
    bytes
}

/// いまのタスクの入れもので、memory.max (か v1 の memsw の上限) をこえるところ (いまこえているもの: なければ 0)。
/// charge のしくじりのあとに
pub fn over_max(s: u16) -> u16 {
    chain(s).find(|(_, m)| !m.fits(1)).map_or(0, |(c, _)| c)
}

/// 子の入れもの (消えかけのものも: v1 の memory.stat の、その入れものだけの数をだすのに引く)
pub fn kids(s: u16) -> impl Iterator<Item = &'static Memcg> {
    (1..NSLOT as u16).filter_map(get).filter(move |m| m.state.load(Acquire) != FREE && m.parent.load(Relaxed) == s)
}

/// s とその子孫の入れものの番号 (消えかけのものも)
pub fn subtree(s: u16) -> impl Iterator<Item = u16> {
    (1..NSLOT as u16).filter(move |&c| get(c).is_some_and(|m| m.state.load(Acquire) != FREE) && descends(c, s))
}

/// 入れもの s の上限の回収で、無名のページをスワップへ追い出してよいか (Linux の get_scan_count: cgroup の回収で
/// swappiness が 0 なら SCAN_FILE。v1 の swappiness はその入れもののもの、v2 は vm.swappiness。v1 の memsw の上限に
/// 当たっているときも追い出さない: Linux の try_charge_memcg が MEMCG_RECLAIM_MAY_SWAP を落とす)
pub fn may_swap(s: u16) -> bool {
    let Some(m) = get(s) else { return true };
    let sw = if m.v1.load(Relaxed) { m.swappiness.load(Relaxed) as usize } else { crate::vm::SWAPPINESS.load(Relaxed) };
    sw != 0 && !m.memsw_full()
}
