// cgroup v2 の io controller の数と上限 (Linux の block/blk-cgroup.c の iostat と、block/blk-throttle.c)。木とファイルは
// cgroup.rs が持ち、ここはロックなしで触る数だけ (ディスクの読み書き (block.rs の count) から、大きなロックなしでも呼ぶ):
//
//   入れもの   io を持つ cgroup ごとに 1 つ (番号 1..NSLOT。0 は根: 数えない。根の io.stat はディスクの数)。親の番号と、
//              ディスクの読み書きの数 (rbytes、wbytes、rios、wios: 子孫のものもふくむ。Linux の blkg_iostat を rstat で
//              親へ足したもの)、io.stat に行を出すか (Linux の blkg ができた: 読み書きしたか、io.max を書いた)。数と上限は
//              ディスクごと (Blkg。番号は block.rs の io_disks): root のあるディスク (0) のものはいつもあり、ほかはそのディスクを
//              はじめて使ったときにつなぐ (つないだものは放さない: ロックなしでたどる)。loop の上のファイルシステムは、もとの
//              ファイルのあるディスクに
//   数える     読み書きしたタスクの入れもの (Proc の iocg: cgroup.rs が cgroup と入れものが変わるたびになおす) から根の
//              手前まで (Linux の blk_cgroup_bio_start: バイトは bio ごと、回数は分けたあとの要求ごと)。カーネルの
//              スレッド (書き出し) のものは根に
//   汚す       memory も持つ v2 の入れもののタスクがファイルに書いたものは、書き出すときでなく、キャッシュのブロックを汚したときに
//              数える (dirtied。Linux の cgroup writeback: 書き出すのがだれでも、汚した cgroup のもの)。つづきのブロックは 1 MiB
//              まで 1 回に。書き出すとき (paid) は、もう数えたので数えない。上限をこえた人は、書く前か戻るときに待つ (Linux は、
//              書き出しを遅くして、汚れたものがたまると待たせる)。MAP_SHARED の写しに書いたものも、はじめて書くフォルトで
//   上限       io.max の rbps、wbps、riops、wiops (Linux の throtl_grp の bps と iops)。読み書きするたびに、入れものと祖先の
//              上限ごとに「次に出せる時刻」を進め (bytes / bps 秒。使わなかったぶんは 1 スライス (Linux の
//              DFL_THROTL_SLICE: 100 ms) までしかためない)、いちばん遅いものまでタスクを待たせる (Proc の io_until:
//              ユーザーへ戻るときに眠る。Linux は bio をためて、その時刻に出す。同期の読み書きなら、どちらもそのぶん
//              システムコールが長くなる。ロックを持ったまま眠らないように、待つのは戻るときにまとめて)
//   v1         v1 の木 (blkio) の入れもの: 上限は自分のものだけ (Linux の throtl_pd_init: v1 は平ら)。数は自分のもの
//              (local) だけを足し、子孫の和は読むときに (blkio.throttle.*_recursive)。数えるのは、どこかで上限を
//              決めてから (ACTIVE: Linux の blk_throtl_init のあとの blk_should_throtl)
//   重さ       iocost (Linux の blk-iocost.c) が enable のあいだ (COST_ON: cgroup.rs の io.cost.qos)、v2 の入れものの
//              読み書きの重さを入れものと祖先と根に足す (io.stat の cost.usage)。重さは io.cost.model の係数から
//              (root のあるディスクだけ。Linux の calc_vtime_cost: 前の読み書きの終わり (cursor) から 4096 ページより飛べば randio、でなければ
//              seqio に、ページの数 × page)。単位は vtime (1 秒 = 1 << 37: Linux の VTIME_PER_SEC)
use alloc::boxed::Box;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU16, AtomicU64, Ordering::*};

/// 入れものの数の上限 (番号 0 は根)
pub const NSLOT: usize = 256;
/// io.max の "max" (bps は U64_MAX、iops は UINT_MAX: Linux の throtl_grp)
pub const BPS_MAX: u64 = u64::MAX;
pub const IOPS_MAX: u64 = u32::MAX as u64;
const NO_LIMIT: [u64; 4] = [BPS_MAX, BPS_MAX, IOPS_MAX, IOPS_MAX];
/// どのディスクでもない (tmpfs の上の loop など): 数えない
pub const NO_DISK: u8 = u8::MAX;
/// 使わなかったぶんをためる長さ (Linux の DFL_THROTL_SLICE: HZ / 10)
const SLICE_NS: u64 = 100_000_000;
/// ディスクの上限を決めたことがある (Linux の blk_throtl_activated: io.max か blkio.throttle.* に書いた。消えない)
static ACTIVE: AtomicBool = AtomicBool::new(false);
/// 重さを数える (iocost が enable)
static COST_ON: AtomicBool = AtomicBool::new(false);
/// 重さの係数 (vtime): [読み, 書き] × [page, seqio, randio] (Linux の lcoefs)
static COEF: [[AtomicU64; 3]; 2] = [const { [const { AtomicU64::new(0) }; 3] }; 2];
/// 根の重さ (子孫の和)
static ROOT_COST: AtomicU64 = AtomicU64::new(0);
/// 1 秒の vtime (Linux の VTIME_PER_SEC)
const VTIME_PER_SEC: u64 = 1 << 37;
/// これより遠くへ飛んだ読み書きは randio (ページ: Linux の LCOEF_RANDIO_PAGES)
const RANDIO_PAGES: u64 = 4096;

/// io.stat の数の順
pub const RBYTES: usize = 0;
pub const WBYTES: usize = 1;
pub const RIOS: usize = 2;
pub const WIOS: usize = 3;
pub const DBYTES: usize = 4;
pub const DIOS: usize = 5;
/// io.max の順 (rbps wbps riops wiops)
pub const RBPS: usize = 0;
pub const WBPS: usize = 1;
pub const RIOPS: usize = 2;
pub const WIOPS: usize = 3;

pub struct Blkcg {
    used: AtomicBool,
    /// 親の入れもの (0 は根)
    pub parent: AtomicU16,
    /// v1 の木の入れもの (上限は自分のものだけ、数は local に)
    v1: AtomicBool,
    /// root のあるディスク (0) のものと、つないだほかのディスクのもの
    first: Blkg,
}

/// 入れものの、1 つのディスクのぶん (Linux の blkcg_gq と throtl_grp)
struct Blkg {
    disk: u8,
    next_disk: AtomicPtr<Blkg>,
    /// io.stat に行を出す (Linux の blkg ができた)
    seen: AtomicBool,
    /// io.stat の数 (RBYTES WBYTES RIOS WIOS DBYTES DIOS)
    stat: [AtomicU64; 6],
    /// v1 の自分の数 (Linux の blkg の stat_bytes と stat_ios: ACTIVE のあとだけ)
    local: [AtomicU64; 4],
    lim: [AtomicU64; 4],
    /// 上限ごとの、次に出せる時刻 (起動からの ns)
    next: [AtomicU64; 4],
    /// 子孫もふくめた読み書きの重さ (vtime)
    cost: AtomicU64,
    /// 前の読み書きの終わりのセクタ (0 はまだない: Linux の iocg の cursor)
    cursor: AtomicU64,
}

impl Blkcg {
    const fn new() -> Self {
        Blkcg { used: AtomicBool::new(false), parent: AtomicU16::new(0), v1: AtomicBool::new(false), first: Blkg::new(0) }
    }

    /// つないである、ディスクごとのもの
    // [lockless]
    fn disks(&self) -> impl Iterator<Item = &Blkg> {
        // SAFETY: つないだ Blkg は放さない
        core::iter::successors(Some(&self.first), |g| unsafe { g.next_disk.load(Acquire).as_ref() })
    }

    /// ディスク disk のもの (まだ使っていなければ None)
    // [lockless]
    fn find(&self, disk: u8) -> Option<&Blkg> {
        self.disks().find(|g| g.disk == disk)
    }

    /// ディスク disk のもの。なければ終わりにつなぐ
    // [lockless]
    fn on(&self, disk: u8) -> &Blkg {
        if let Some(g) = self.find(disk) {
            return g;
        }
        let new = Box::into_raw(Box::new(Blkg::new(disk)));
        let mut last = &self.first;
        loop {
            match last.next_disk.compare_exchange(core::ptr::null_mut(), new, AcqRel, Acquire) {
                // SAFETY: つないだら放さない
                Ok(_) => return unsafe { &*new },
                // SAFETY: 同じ
                Err(n) => last = unsafe { &*n },
            }
            if last.disk == disk {
                // ほかの CPU が先に
                // SAFETY: new はまだだれにも見せていない
                drop(unsafe { Box::from_raw(new) });
                return last;
            }
        }
    }
}

impl Blkg {
    const fn new(disk: u8) -> Self {
        Blkg {
            disk,
            next_disk: AtomicPtr::new(core::ptr::null_mut()),
            seen: AtomicBool::new(false),
            stat: [const { AtomicU64::new(0) }; 6],
            local: [const { AtomicU64::new(0) }; 4],
            lim: [AtomicU64::new(BPS_MAX), AtomicU64::new(BPS_MAX), AtomicU64::new(IOPS_MAX), AtomicU64::new(IOPS_MAX)],
            next: [const { AtomicU64::new(0) }; 4],
            cost: AtomicU64::new(0),
            cursor: AtomicU64::new(0),
        }
    }

    /// 使っていないときの形に
    fn clear(&self) {
        self.seen.store(false, Relaxed);
        for v in self.stat.iter().chain(&self.local).chain(&self.next).chain([&self.cost, &self.cursor]) {
            v.store(0, Relaxed);
        }
        self.limit(NO_LIMIT);
    }

    /// 上限を lim に。待ちの時刻は新しく数えなおす (Linux の tg_conf_updated)
    fn limit(&self, lim: [u64; 4]) {
        for (i, v) in lim.into_iter().enumerate() {
            self.lim[i].store(v, Relaxed);
            self.next[i].store(0, Relaxed);
        }
    }
}

static SLOTS: [Blkcg; NSLOT] = [const { Blkcg::new() }; NSLOT];

/// 番号 s の入れもの (根と、使っていない番号は None)
// [lockless]
pub fn get(s: u16) -> Option<&'static Blkcg> {
    let b = SLOTS.get(s as usize).filter(|_| s != 0)?;
    b.used.load(Acquire).then_some(b)
}

/// s から根の手前までの入れもの (下から)
// [lockless]
fn chain(s: u16) -> impl Iterator<Item = &'static Blkcg> {
    let mut c = s;
    core::iter::from_fn(move || {
        let b = get(c)?;
        c = b.parent.load(Relaxed);
        Some(b)
    })
}

/// 親 parent の下に入れものを作る (cgroup.rs: 大きなロックを持って。v1 は v1 の木のもの)。いっぱいなら None
pub fn create(parent: u16, v1: bool) -> Option<u16> {
    let (s, b) = SLOTS.iter().enumerate().skip(1).find(|(_, b)| !b.used.load(Acquire))?;
    b.parent.store(parent, Relaxed);
    b.v1.store(v1, Relaxed);
    b.disks().for_each(Blkg::clear);
    b.used.store(true, Release);
    Some(s as u16)
}

/// 入れものを捨てる (-io、rmdir)。数はそのまま親に残る (読み書きしたときに祖先にも足してある)
pub fn release(s: u16) {
    if let Some(b) = get(s) {
        b.used.store(false, Release);
    }
}

/// ディスクを外した (block.rs の free_disk): 数も上限も消える (Linux の blkg_destroy_all。番号は、あとでべつのディスクが使う)
pub fn forget(disk: u8) {
    SLOTS.iter().filter_map(|b| b.find(disk)).for_each(Blkg::clear);
}

/// io.stat の、ディスク disk の数 (行を出さないなら None)
pub fn stat(s: u16, disk: u8) -> Option<[u64; 6]> {
    let b = get(s)?.find(disk).filter(|b| b.seen.load(Relaxed))?;
    Some(core::array::from_fn(|i| b.stat[i].load(Relaxed)))
}

/// v1 の数 (blkio.throttle.io_service_bytes ほか: 行を出さないなら None。recursive なら子孫の和も: Linux の
/// blkg_rwstat_recursive_sum。根は行がいつもある)
pub fn stat_v1(s: u16, disk: u8, recursive: bool, root: bool) -> Option<[u64; 4]> {
    let b = get(s)?;
    let g = b.find(disk);
    if !ACTIVE.load(Relaxed) || !(root || g.is_some_and(|g| g.seen.load(Relaxed))) {
        return None;
    }
    if !recursive {
        return Some(core::array::from_fn(|i| g.map_or(0, |g| g.local[i].load(Relaxed))));
    }
    let mut v = [0; 4];
    for t in (1..NSLOT as u16).filter(|&t| chain(t).any(|x| core::ptr::eq(x, b))) {
        let Some(x) = SLOTS[t as usize].find(disk) else { continue };
        for (i, v) in v.iter_mut().enumerate() {
            *v += x.local[i].load(Relaxed);
        }
    }
    Some(v)
}

/// blkio.reset_stats (Linux の blkcg_reset_stats: その入れものの数を 0 に)
pub fn reset_v1(s: u16) {
    for v in get(s).iter().flat_map(|b| b.disks()).flat_map(|g| &g.local) {
        v.store(0, Relaxed);
    }
}

/// 上限を決めはじめる (io.max か blkio.throttle.* にディスクを書いた: Linux の blk_throtl_init)
pub fn activate() {
    ACTIVE.store(true, Relaxed);
}

/// io.max の上限 (rbps wbps riops wiops)
pub fn limits(s: u16, disk: u8) -> [u64; 4] {
    get(s).and_then(|b| b.find(disk)).map_or(NO_LIMIT, |b| core::array::from_fn(|i| b.lim[i].load(Relaxed)))
}

/// ディスク disk の io.max を書いた (Linux の blkg_conf_prep: その入れものと祖先に blkg を作る。上限は lim が Some のとき)
pub fn configure(s: u16, disk: u8, lim: Option<[u64; 4]>) {
    for b in chain(s) {
        b.on(disk).seen.store(true, Relaxed);
    }
    if let (Some(b), Some(lim)) = (get(s), lim) {
        b.on(disk).limit(lim);
    }
}

/// io.cost.model の係数 (rbps rseqiops rrandiops wbps wseqiops wrandiops flushiops) から、重さの係数を決める (Linux の
/// calc_lcoefs)。on は数えるか (cgroup.rs: io.cost.qos と io.cost.model を書いたとき)
pub fn set_cost(on: bool, u: &[u64; 7]) {
    for (w, c) in COEF.iter().enumerate() {
        let (bps, seqiops, randiops) = (u[w * 3], u[w * 3 + 1], u[w * 3 + 2]);
        let page = if bps == 0 { 0 } else { VTIME_PER_SEC.div_ceil(bps.div_ceil(4096)) };
        let io = |iops: u64| if iops == 0 { 0 } else { VTIME_PER_SEC.div_ceil(iops).saturating_sub(page) };
        c[0].store(page, Relaxed);
        c[1].store(io(seqiops), Relaxed);
        c[2].store(io(randiops), Relaxed);
    }
    COST_ON.store(on, Relaxed);
}

/// 入れもの s (0 は根) の読み書きの重さ (µs: Linux の cost.usage。vrate はいつも 100%)
pub fn cost_us(s: u16) -> u64 {
    let v = if s == 0 { ROOT_COST.load(Relaxed) } else { get(s).map_or(0, |b| b.first.cost.load(Relaxed)) };
    v / (VTIME_PER_SEC / 1_000_000)
}

/// 入れもの b がディスクの sector から bytes バイト読み書きする重さ (Linux の calc_vtime_cost_builtin)
// [lockless]
fn vcost(b: &Blkg, write: bool, sector: u64, bytes: u64) -> u64 {
    let c = &COEF[write as usize];
    let sectors = bytes / 512;
    let cur = b.cursor.swap(sector + sectors, Relaxed);
    let seek = if cur != 0 { sector.abs_diff(cur) >> 3 } else { 0 };
    let io = c[if seek > RANDIO_PAGES { 2 } else { 1 }].load(Relaxed);
    io + (sectors >> 3).max(1) * c[0].load(Relaxed)
}

/// ディスク disk の bytes バイトを ios 回で捨てた (block.rs の count_hw: Linux の blk_cgroup_bio_start の BLKG_IOSTAT_DISCARD)。入れものと
/// 祖先の io.stat の dbytes と dios に (v2 だけ。aios は捨てるのを io.max の上限にかけない)
pub fn account_discard(disk: u8, bytes: u64, ios: u64) {
    let Some(p) = crate::proc::try_current() else { return };
    let s = p.iocg;
    if s == 0 || p.kthread || get(s).is_some_and(|b| b.v1.load(Relaxed)) {
        return;
    }
    for b in chain(s).map(|b| b.on(disk)) {
        b.seen.store(true, Relaxed);
        b.stat[DBYTES].fetch_add(bytes, Relaxed);
        b.stat[DIOS].fetch_add(ios, Relaxed);
    }
}

/// ファイルに書いたものを、汚したときに数えるタスクの入れもの (でなければ 0)。v2 は +memory もあるもの (Linux の cgroup writeback)、v1 は
/// いつも: Linux の v1 は fsync した人が書き出すので、その人に数える。aios では先に書き出しのスレッドが出していることが多く、出したときに
/// 数えると、だれのものにもならない (上限も効かない)
// [lockless]
pub fn dirtier() -> u16 {
    crate::proc::try_current().map_or(0, |p| early(p))
}

// [lockless]
fn early(p: &crate::proc::Proc) -> u16 {
    if !p.kthread && get(p.iocg).is_some_and(|b| p.memcg != 0 || b.v1.load(Relaxed)) { p.iocg } else { 0 }
}

/// いまのタスクが、ディスク disk (か NO_DISK) のきれいだったブロック block (bytes バイト) を汚した: /proc/PID/io の write_bytes (Linux の
/// folio_account_dirtied) と、入れものの数に。もう数えたもの (paid) なら何もしない
// [lockless]
pub fn dirtied(disk: u8, block: u64, bytes: u64) {
    let Some(p) = crate::proc::try_current().filter(|p| !p.io_paid) else { return };
    p.ioac.add(crate::proc::IO_WRITE_BYTES, bytes);
    let s = early(p);
    if s != 0 && disk != NO_DISK {
        let more = follows(&mut p.io_dirtied, block, bytes);
        p.io_until = p.io_until.max(charge(s, disk, true, block * bytes / 512, bytes, !more as u64));
    }
}

/// block は last のつづきで、1 つの要求 (1 MiB まで) に入るか。last を block に
// [lockless]
fn follows(last: &mut u64, block: u64, bytes: u64) -> bool {
    block == core::mem::replace(last, block).wrapping_add(1) && block * bytes % (1 << 20) != 0
}

/// 入れもの s のタスクが大きなロックなしの pwrite (vm::write_fast) で書いていたブロックが、きれいなものだったと、いまわかった
/// (last は前のもの)。書いた人は、次に書く前に待つ (pace)
pub fn dirtied_by(s: u16, disk: u8, last: &mut u64, block: u64, bytes: u64) {
    if s != 0 && disk != NO_DISK {
        let more = follows(last, block, bytes);
        charge(s, disk, true, block * bytes / 512, bytes, !more as u64);
    }
}

/// f の中で汚したり書いたりするのは、もう数えたもの
pub fn paid<T>(f: impl FnOnce() -> T) -> T {
    let set = |on| crate::proc::try_current().is_some_and(|p| core::mem::replace(&mut p.io_paid, on));
    let old = set(true);
    let r = f();
    set(old);
    r
}

/// ディスク disk のファイルに書くまえに (何も借りていないところ): 入れものが、もう 1 スライスより多く先まで使っていれば、そこまで待つ。1 度の大きな write
/// が、上限よりずっと多く汚さないように (Linux の balance_dirty_pages)
pub fn pace(disk: u8) {
    if !crate::proc::may_throttle() || crate::proc::current().io_paid {
        return;
    }
    let limit = |b: &Blkg, k: usize, max| if b.lim[k].load(Relaxed) < max { b.next[k].load(Relaxed) } else { 0 };
    let until = chain(dirtier()).filter_map(|b| b.find(disk)).map(|b| limit(b, WBPS, BPS_MAX).max(limit(b, WIOPS, IOPS_MAX))).max().unwrap_or(0);
    if until > crate::timer::uptime_ns() + SLICE_NS {
        let p = crate::proc::current();
        p.io_until = p.io_until.max(until);
        wait();
    }
}

/// ディスク disk の sector から bytes バイト、ios 回 読んだ・書いた (block.rs の count: 読み書きしたタスクの中で。大きなロック
/// なしでも)
pub fn account(disk: u8, write: bool, sector: u64, bytes: u64, ios: u64) {
    // 起動のとき (まだタスクがない) と、カーネルのスレッド (根にいる) は数えない
    let Some(p) = crate::proc::try_current() else { return };
    if p.iocg != 0 && !p.kthread && !(write && p.io_paid && early(p) != 0) {
        p.io_until = p.io_until.max(charge(p.iocg, disk, write, sector, bytes, ios));
    }
}

/// 入れもの s と祖先に足す。io.max の上限をこえていれば、待つ時刻 (Proc の io_until。でなければ 0)
// [lockless]
fn charge(s: u16, disk: u8, write: bool, sector: u64, bytes: u64, ios: u64) -> u64 {
    let (sb, si) = if write { (WBYTES, WIOS) } else { (RBYTES, RIOS) };
    let (lb, li) = if write { (WBPS, WIOPS) } else { (RBPS, RIOPS) };
    let now = crate::timer::uptime_ns();
    let mut until = 0;
    // v1 は自分の数と上限だけ (祖先は行ができるだけ)
    let v1 = get(s).is_some_and(|b| b.v1.load(Relaxed));
    // 重さは自分の cursor で決めて、祖先と根にも
    let cost = match get(s) {
        Some(b) if !v1 && disk == 0 && bytes != 0 && COST_ON.load(Relaxed) => vcost(&b.first, write, sector, bytes),
        _ => 0,
    };
    if cost != 0 {
        ROOT_COST.fetch_add(cost, Relaxed);
    }
    for (n, b) in chain(s).map(|b| b.on(disk)).enumerate() {
        b.seen.store(true, Relaxed);
        if v1 {
            if n > 0 {
                continue;
            }
            if ACTIVE.load(Relaxed) {
                b.local[sb].fetch_add(bytes, Relaxed);
                b.local[si].fetch_add(ios, Relaxed);
            }
        } else {
            b.stat[sb].fetch_add(bytes, Relaxed);
            b.stat[si].fetch_add(ios, Relaxed);
            b.cost.fetch_add(cost, Relaxed);
        }
        for (k, amount, max) in [(lb, bytes, BPS_MAX), (li, ios, IOPS_MAX)] {
            let lim = b.lim[k].load(Relaxed);
            if lim >= max || amount == 0 {
                continue;
            }
            let cost = (amount as u128 * 1_000_000_000 / lim as u128).min(u64::MAX as u128) as u64;
            let mut n = b.next[k].load(Relaxed);
            loop {
                let new = n.max(now.saturating_sub(SLICE_NS)).saturating_add(cost);
                match b.next[k].compare_exchange_weak(n, new, Relaxed, Relaxed) {
                    Ok(_) => {
                        until = until.max(new);
                        break;
                    }
                    Err(x) => n = x,
                }
            }
        }
    }
    if until > now { until } else { 0 }
}

/// ユーザーへ戻る前に (Proc の io_until があるとき): その時刻まで眠る (ふつうのシグナルでは起きない。Linux の throttle で
/// 待つ bio は、シグナルでは戻らない)
pub fn wait() {
    let until = core::mem::take(&mut crate::proc::current().io_until);
    crate::proc::as_io(|| crate::proc::sleep_killable_until_ns(until));
}

/// cgroup.rs のフック (main.rs がつなぐ)
pub struct Hooks {
    /// cgroup の番号から、そこにいるタスクの入れもの (clone3 の CLONE_INTO_CGROUP)
    pub of_cgroup: fn(u64) -> u16,
}
static HOOKS: crate::cell::Early<Option<Hooks>> = crate::cell::Early::new(None);

pub fn register_hooks(h: Hooks) {
    HOOKS.set(Some(h));
}

pub fn of_cgroup(id: u64) -> u16 {
    HOOKS.get().as_ref().map_or(0, |h| (h.of_cgroup)(id))
}
