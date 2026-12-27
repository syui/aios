// 複数 CPU
//
// カーネルは大きなロック (BKL) 1 つで守る: カーネルの中を走れるのはいつも 1 つの CPU だけで、
// ユーザーのプログラムはすべての CPU で同時に動く (Linux 2.0 のころと同じ)。
//   EL0 から例外で入ったらロックを取り、EL0 へ戻る直前に放す (trap.rs、forkret)。
//   スケジューラはロックを持ったまま回し、することがなければ放して割り込みを待つ。
// これでいままでの 1 CPU 向けのコード (static mut、RefCell) はそのまま使える。
// ロックなしで通すもの: 自分のことを読むだけのシステムコール (syscall::fast) と、自分だけの無名の
// 領域のページフォルト (vm.rs fast_fault。表を変える側は mutating() でそれを止めて待つ)、コンソールの
// 送信の割り込み (uart.rs intr_fast。輪から次の文字を出すだけ)。
//
// 2 つめからの CPU は、aarch64 では DTB の cpu ノードの enable-method で起こす:
//   psci        PSCI の CPU_ON (QEMU virt、UEFI)
//   spin-table  cpu-release-addr に入口を書いて sev (ラズパイのファームウェア)
// x86_64 では ACPI の MADT にある LAPIC に、INIT と SIPI を送る。
// 起きた CPU は boot.rs と同じページ表で MMU を入れ、自分のスタックでスケジューラに入る。
// TPIDR_EL1 (x86_64 は GS の指すところ) に CPU の番号を入れておく。
use alloc::vec::Vec;
use crate::cell::Line;
use crate::lastwords::Wait;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, AtomicUsize, Ordering};

pub const MAXCPU: usize = crate::arch::MAXCPU;
pub const STACK_SIZE: usize = 16 * 1024;

#[repr(C, align(16))]
struct Stacks([[u8; STACK_SIZE]; MAXCPU]);

#[unsafe(no_mangle)]
static secondary_stacks: crate::cell::Raw<Stacks> = crate::cell::Raw::new(Stacks([[0; STACK_SIZE]; MAXCPU]));

/// 動いている CPU の数
static ONLINE: AtomicUsize = AtomicUsize::new(1);
/// CPU の番号ごとの、CPU 間の割り込みの宛先 (arch の ipi_target)
static TARGET: [AtomicUsize; MAXCPU] = [const { AtomicUsize::new(0) }; MAXCPU];

/// 1 つの CPU のいるところ (arch の topology が決める)。同じパッケージ、同じダイ、同じコアのものは同じ番号。core はパッケージの中の
/// 番号、cluster は arch::NO_CLUSTER なら、わからない
#[derive(Clone, Copy, PartialEq)]
pub struct Topo {
    pub package: i32,
    pub die: i32,
    pub cluster: i32,
    pub core: i32,
}

/// CPU の番号ごとの Topo (起きたときに、その CPU が書く)
static TOPO: [[AtomicI32; 4]; MAXCPU] = [const { [const { AtomicI32::new(0) }; 4] }; MAXCPU];

/// CPU の番号ごとの、同じコアの CPU (自分も) のビット (Linux の cpu_smt_mask)
static CORE: [AtomicUsize; MAXCPU] = [const { AtomicUsize::new(0) }; MAXCPU];

/// CPU の番号ごとの、いちばん速く走れる速さ (大きいほど速い。Linux の sched_core_priority: Intel の P コアと E コア、Turbo Boost Max 3.0、
/// AMD の preferred core)。arch の pstate.rs が CPU から読む。aios.rank=10,10,6,6 のように決めることもできる (試すため)
static RANK: [AtomicU32; MAXCPU] = [const { AtomicU32::new(0) }; MAXCPU];
/// 速さのちがうコアがあるか
static UNEVEN: AtomicBool = AtomicBool::new(false);

fn rank(cpu: usize) -> u32 {
    RANK[cpu].load(Ordering::Relaxed)
}

/// cpu よりはっきり (1/8 より多く) 速いもの
pub fn faster(cpu: usize) -> usize {
    if !UNEVEN.load(Ordering::Relaxed) {
        return 0;
    }
    (0..online()).filter(|&c| rank(c) * 7 > rank(cpu) * 8).fold(0, |m, c| m | 1 << c)
}

/// set (空でない) から 1 つ: near があって、いちばん速いものとあまりちがわなければ near (キャッシュが温かい)、でなければ、いちばん速いもの
fn best(set: usize, near: usize) -> usize {
    let near = Some(near).filter(|&c| c < MAXCPU && set >> c & 1 != 0);
    if UNEVEN.load(Ordering::Relaxed) {
        let top = (0..MAXCPU).filter(|c| set >> c & 1 != 0).rev().max_by_key(|&c| rank(c)).unwrap_or(0);
        return near.filter(|&c| rank(c) * 8 >= rank(top) * 7).unwrap_or(top);
    }
    near.unwrap_or(set.trailing_zeros() as usize)
}

/// 起きた cpu のいるところを書く (大きなロックを持って)
fn init_topology(cpu: usize) {
    let t = crate::arch::topology(cpu);
    for (a, v) in TOPO[cpu].iter().zip([t.package, t.die, t.cluster, t.core]) {
        a.store(v, Ordering::Relaxed);
    }
    let rank = crate::dtb::arg("aios.rank").and_then(|l| l.split(',').nth(cpu)?.parse().ok()).unwrap_or_else(crate::arch::pstate::rank);
    RANK[cpu].store(rank, Ordering::Relaxed);
    if (0..MAXCPU).any(|c| CORE[c].load(Ordering::Relaxed) != 0 && RANK[c].load(Ordering::Relaxed) != rank) {
        UNEVEN.store(true, Ordering::Relaxed);
    }
    let same = (0..MAXCPU).filter(|&c| CORE[c].load(Ordering::Relaxed) != 0 && topology(c) == t).fold(1 << cpu, |m, c| m | 1 << c);
    for c in (0..MAXCPU).filter(|c| same >> c & 1 != 0) {
        CORE[c].store(same, Ordering::Relaxed);
    }
}

/// cpu と同じコアの CPU (自分も)
pub fn core(cpu: usize) -> usize {
    CORE[cpu].load(Ordering::Relaxed) | 1 << cpu
}

/// idle のうち、コアの CPU がみなそこにいるもの (まるごと空いているコア)
fn whole(idle: usize) -> usize {
    let (mut left, mut out) = (idle, 0);
    while left != 0 {
        let c = core(left.trailing_zeros() as usize);
        if idle & c == c {
            out |= c;
        }
        left &= !c;
    }
    out
}

/// cpu 番めの CPU のいるところ (/sys の cpuN/topology: cputopo.rs)
pub fn topology(cpu: usize) -> Topo {
    let [package, die, cluster, core] = [0, 1, 2, 3].map(|i| TOPO[cpu][i].load(Ordering::Relaxed));
    Topo { package, die, cluster, core }
}

/// cpu 番めの CPU への、CPU 間の割り込みの宛先
// [lockless]
pub fn target(cpu: usize) -> usize {
    TARGET[cpu].load(Ordering::Relaxed)
}

/// 仕事がなくて眠っている CPU (ビット)。割り込みを送って起こしたものは、もう外れている
static IDLE: AtomicUsize = AtomicUsize::new(0);
/// 割り込みを送って起こしたけれど、まだ起きてきていない CPU (ビット)
static KICKED: AtomicUsize = AtomicUsize::new(0);

/// 起こした CPU が、いま来るところか
pub fn coming() -> bool {
    KICKED.load(Ordering::Relaxed) & !(1 << id()) != 0
}

/// この CPU は眠る / 起きた (スケジューラが、大きなロックを持ったまま呼ぶ)
pub fn set_idle(on: bool) {
    let bit = 1 << id();
    if on {
        KICKED.fetch_and(!bit, Ordering::Relaxed);
        IDLE.fetch_or(bit, Ordering::AcqRel);
    } else {
        IDLE.fetch_and(!bit, Ordering::AcqRel);
        KICKED.fetch_and(!bit, Ordering::Relaxed);
        // membarrier は眠っている CPU を飛ばすので、起きたらユーザーへ戻る前にバリアを通る
        core::sync::atomic::fence(Ordering::SeqCst);
    }
}

/// cpu 番めの CPU が眠っているか
// [lockless]
pub fn idle(cpu: usize) -> bool {
    IDLE.load(Ordering::Acquire) & 1 << cpu != 0
}

/// 眠っている CPU を起こす (動けるプロセスができた)。sev ではなく割り込みで:
/// Mac の Hypervisor.framework (HVF) では wfe が眠らず sev も届かないので、ひまな CPU は wfi で眠っている。
/// 眠っている CPU のうち mask にあるもの (走れるようになったものが走ってよい CPU: sched_setaffinity) を n まで
/// (動けるようになったものの数だけ) 起こす。起こしたものがあれば true。
/// みな起こすと、起きた CPU がいっせいに大きなロックを取りあい、1 つずつ表を見て「仕事がない」と眠りなおす
/// あいだ、起こしたものが待たされる (QEMU の TCG で、起こしてから走るまでが 2.4 ms だった)。
/// 起こした CPU の眠りの印は、ここで外す: 起きてくるまえに、また同じ CPU を選ばない (Linux の TIF_NEED_RESCHED も、ついていれば
/// 割り込みを送らない)。前は、起きて印を自分で外すまで何度でも送ったので、眠っては起こしあう 2 人が、番号の若い CPU (cpu0) を割り込みの
/// 中に 10 ms も閉じこめ、そのタイマも待たせた。
/// 選ぶ順 (Linux の select_idle_sibling と select_idle_core): 1 つのコアの 2 つのスレッドは、いっしょに働くと 1 つずつが 6 割ほどの速さしか
/// 出ないので、まるごと空いているコアを先に。どちらの中でも、near (前に走った CPU。キャッシュが温かい) から。速さのちがうコアがあれば、速いものから
pub fn wake_idle_in(n: usize, mask: u64, near: usize) -> bool {
    let idle = IDLE.load(Ordering::Acquire) & !(1 << id());
    let ok = idle & mask as usize;
    let mut sent = 0;
    for (mut left, alone) in [(whole(idle) & ok, true), (ok, false)] {
        while left != 0 && sent < n {
            let cpu = best(left, near);
            left &= !if alone { core(cpu) } else { 1 << cpu };
            sent += wake(cpu) as usize;
        }
    }
    sent > 0
}

/// この CPU のコアで、ほかの CPU も働いているか
pub fn shared() -> bool {
    core(id()) & !(IDLE.load(Ordering::Acquire) | 1 << id()) != 0
}

/// mask の中に、まるごと空いていて、ここより広いコアがあるか: ここが shared ならどれでも、でなければ、ここより速いもの。あれば、そのコアの CPU
pub fn roomier(mask: u64) -> usize {
    let want = if shared() { !0 } else { faster(id()) } & mask as usize;
    if want == 0 { 0 } else { whole(IDLE.load(Ordering::Acquire) & !(1 << id())) & want }
}

/// cpu が眠っていれば起こす。起こしたら true (眠っていないか、もうだれかが起こしたなら、自分で選びなおす)
pub fn wake(cpu: usize) -> bool {
    let sent = cpu != id() && idle(cpu) && IDLE.fetch_and(!(1 << cpu), Ordering::AcqRel) >> cpu & 1 != 0;
    if sent {
        KICKED.fetch_or(1 << cpu, Ordering::Relaxed);
        crate::irq::send_ipi(target(cpu));
    }
    sent
}

/// ほかの CPU に、EL0 から戻ってくるように知らせる (殺された、シグナルが来た)
pub fn kick(cpu: usize) {
    if cpu != id() && cpu < online() {
        crate::irq::send_ipi(target(cpu));
    }
}

/// いまの CPU の番号 (0 から)
// [lockless]
pub fn id() -> usize {
    crate::arch::cpu_id()
}

// [lockless]
pub fn online() -> usize {
    ONLINE.load(Ordering::Acquire)
}

// ---- 大きなロック ----

/// いま持てる番号 << 8 | 持っている CPU の番号 + 1 (0 なら空き)。1 つの語なので、放すのは番号を進めて空きにする 1 回の書きこみ
static BKL: AtomicUsize = AtomicUsize::new(0);
const HOLDER: usize = 0xff;
const _: () = assert!(MAXCPU < HOLDER);
/// チケット: 次に配る番号。来た順に持つ (早い者勝ちだと、放したばかりの CPU が
/// すぐまた取り、ほかの CPU (起こされた音のスレッドなど) がいつまでも取れないことがある)
static NEXT: AtomicUsize = AtomicUsize::new(0);

// VM の中では、番の来た CPU をホストが止めていることがある (ホストの CPU より多い CPU の VM、ホストがいそがしいとき)。来た順だけだと、
// ロックは空いているのに、その CPU がまた動くまで (ミリ秒) ほかの CPU がみな回って待ち、回っているぶんホストの CPU を取って、もっと
// おそくなる。Linux は、VM の中では来た順をやめる (x86 の virt_spin_lock) か、頭の CPU が動いていないあいだだけ追いこさせる
// (qspinlock_paravirt.h の pv_hybrid_queued_unfair_trylock)。ここは後のほうの考えで、空いたまま LATE たっても番の CPU が取らなければ、
// 動いて待っている CPU がその番で取り、札をとりかえる (trade): 遅れた CPU は、追いこした CPU の番を待つ。札の数は変わらず、
// 動いている CPU の順はそのままなので、待ちつづけるものはない

/// 待っている CPU の札 (trade が書きかえる)
static TICKET: [AtomicUsize; MAXCPU] = [const { AtomicUsize::new(usize::MAX) }; MAXCPU];
/// 札をとりかえてよいか: VM の中 (aios.trade=0 か 1 で決められる。2 からは、LATE の ns)。ほかの CPU を起こす前に決める
static TRADE: AtomicBool = AtomicBool::new(false);
/// 空いたままこれだけ (ns) たったら。動いている CPU なら 1 µs もかからず、止められた CPU がもどるのは数ミリ秒あと。
/// QEMU の TCG、ホストの CPU 4 つに 8 つの CPU の VM で、みなが大きなロックを取りつづけるとき (test/lockturn.c)、1 秒に
/// 1.1 万回が 2.2 万回に (50 µs では 1.2 万回)
static LATE: AtomicU64 = AtomicU64::new(3_000);
/// 札をとりかえた数 (/proc/bkl)
pub static TRADES: AtomicU64 = AtomicU64::new(0);
/// 時計を読む前に、空いているのを見る回数
const LOOKS: u32 = crate::arch::WAIT_LOOKS;

/// 番号 turn の番で、空いていれば取る
#[inline(always)]
fn claim(turn: usize, me: usize) -> bool {
    if !TRADE.load(Ordering::Relaxed) {
        // 番の CPU のほかは、だれも書かない
        if BKL.load(Ordering::Acquire) != turn << 8 {
            return false;
        }
        BKL.store(turn << 8 | me, Ordering::Relaxed);
        return true;
    }
    BKL.compare_exchange(turn << 8, turn << 8 | me, Ordering::Acquire, Ordering::Relaxed).is_ok()
}

/// 番号 turn の番でロックを取ったこの CPU の札を、turn の札の CPU のものととりかえる。その CPU がまだ札を書いていなければ false
fn trade(turn: usize, me: usize) -> bool {
    let Some(late) = TICKET.iter().find(|t| t.load(Ordering::Acquire) == turn) else { return false };
    late.store(TICKET[me - 1].swap(usize::MAX, Ordering::Relaxed), Ordering::Release);
    TRADES.fetch_add(1, Ordering::Relaxed);
    true
}

/// 番を待って取る
#[cold]
fn queue(ticket: usize, me: usize) {
    let mine = &TICKET[me - 1];
    mine.store(ticket, Ordering::Release);
    let (mut n, mut watch) = (0u32, crate::lastwords::Watch::new());
    // 空いているのを見た番と、その回数と、LOOKS 回見たときの時刻
    let (mut idle, mut looks, mut since) = (usize::MAX, 0u32, 0u64);
    loop {
        // 順番が来るまで wfe で休む (放す側が sev で起こす)。回りつづけると、QEMU (TCG) では待っている CPU が
        // 本当の CPU を取りあって、ロックを持っている CPU まで遅くなる
        crate::arch::wait_event();
        // ロックを持ったものが membarrier で待っているかもしれない
        crate::membarrier::serve();
        let v = BKL.load(Ordering::Acquire);
        let turn = v >> 8;
        n = n.wrapping_add(1);
        if n % (1 << 12) == 0 {
            watch.look(turn, v & HOLDER);
        }
        if turn == mine.load(Ordering::Acquire) {
            if v & HOLDER == 0 && claim(turn, me) {
                return;
            }
            continue;
        }
        if v & HOLDER != 0 || !TRADE.load(Ordering::Relaxed) {
            continue;
        }
        if idle != turn {
            (idle, looks) = (turn, 0);
        }
        looks += 1;
        if looks == LOOKS {
            since = crate::timer::uptime_ns();
        } else if looks > LOOKS && looks % LOOKS == 0 && crate::timer::uptime_ns() - since > LATE.load(Ordering::Relaxed) && claim(turn, me) {
            if trade(turn, me) {
                return;
            }
            BKL.store(turn << 8, Ordering::Release);
            crate::arch::send_event();
        }
    }
}

/// CPU ごとの、いま走らせているプロセスのページ表 (vm::PageTable のアドレス。スケジューラの中や眠っているあいだは 0)。
/// スケジューラがプロセスへ切りかえるときに置き、もどったときに 0 にする (set_user_pt)
static USER_PT: [AtomicUsize; MAXCPU] = [const { AtomicUsize::new(0) }; MAXCPU];
/// 大きなロックを持っている CPU が、プロセスの中で使っているページ表 (USER_PT。なければ 0)。スレッドで分けた表の大きな
/// ロックなしの mmap / munmap (vm::PageTable::write_enter) は、これが自分の表なら入らない。大きなロックの側は、これを
/// 置いてから、その表のロックなしの書き手が終わるのを待つ (vm::wait_writer)。どちらかがかならず相手を見る (SeqCst)。
/// これで、同じ表のスレッドが大きなロックを持って領域の木 (vmas) やページ表を読んだり、物理アドレスを引いてユーザーの
/// ページに書いたりしているあいだに、ほかのスレッドがロックなしで領域を外してページを返すことはない
static BKL_PT: AtomicUsize = AtomicUsize::new(0);

/// CPU ごとの、いま走らせているプロセスの fd の表 (proc::Shared<Files> の id。スケジューラの中や眠っているあいだは 0)。
/// USER_PT と同じところで置く (set_user_files。exec や unshare で表が入れかわったときも)
static USER_FILES: [AtomicUsize; MAXCPU] = [const { AtomicUsize::new(0) }; MAXCPU];
/// 大きなロックを持っている CPU の fd の表 (USER_FILES)。スレッドで分けた表の大きなロックなしの close
/// (file::fast_close_shared) は、表の箱 (FILES_WRITING) に印を立ててから、これが自分の表なら入らない。大きなロックの側は、
/// これを置いてから、その箱の印が消えるのを待つ。大きなロックの中で表を読む人 (file_of で OpenFile を写す) は門を
/// 通らないので、同じ表のスレッドが大きなロックを持っているあいだは、ロックなしで fd を外さない
static BKL_FILES: AtomicUsize = AtomicUsize::new(0);
/// fd の表のロックなしの close が表を変えている印 (表の id のハッシュの箱。ぶつかれば、ほかの表の大きなロックの側が
/// 少し待つだけ)
pub static FILES_WRITING: [AtomicUsize; 64] = [const { AtomicUsize::new(0) }; 64];

/// fd の表 (id) の箱
// [lockless]
pub fn files_box(files: usize) -> &'static AtomicUsize {
    &FILES_WRITING[((files >> 6) ^ (files >> 12)) % FILES_WRITING.len()]
}

/// 大きなロックの持ち主がいまのプロセスの fd の表を使う: BKL_FILES を置いて、その表のロックなしの close を待つ
fn own_user_files() {
    let f = USER_FILES[id()].load(Ordering::Relaxed);
    BKL_FILES.store(f, Ordering::SeqCst);
    if f != 0 {
        core::sync::atomic::fence(Ordering::SeqCst);
        let b = files_box(f);
        let mut w = Wait::new();
        while b.load(Ordering::SeqCst) != 0 {
            w.spin();
        }
    }
}

/// スケジューラがプロセスへ切りかえる・もどった (0)、exec や unshare で fd の表が入れかわった。大きなロックを持って呼ぶ
pub fn set_user_files(files: usize) {
    USER_FILES[id()].store(files, Ordering::Relaxed);
    own_user_files();
}

/// 大きなロックを持っている CPU が、いま使っている fd の表 (file::fast_close_shared が見る)
// [lockless]
pub fn bkl_files() -> usize {
    BKL_FILES.load(Ordering::SeqCst)
}

/// 大きなロックの持ち主がいまのプロセスの表を使う: BKL_PT を置いて、その表のロックなしの書き手を待つ
fn own_user_pt() {
    let pt = USER_PT[id()].load(Ordering::Relaxed);
    BKL_PT.store(pt, Ordering::SeqCst);
    if pt != 0 {
        core::sync::atomic::fence(Ordering::SeqCst);
        crate::vm::wait_writer(pt);
    }
}

/// スケジューラがプロセスへ切りかえる (pt はその表のアドレス) / もどった (0)。大きなロックを持って呼ぶ
pub fn set_user_pt(pt: usize) {
    USER_PT[id()].store(pt, Ordering::Relaxed);
    own_user_pt();
}

/// 大きなロックを持っている CPU が、いまプロセスの中で使っている表 (vm::PageTable::write_enter が見る)
// [lockless]
pub fn bkl_pt() -> usize {
    BKL_PT.load(Ordering::SeqCst)
}

/// 取る。取った時刻 (ns) を返す (trap.rs が、持っていた時間を数えるのに時計を読みなおさないため)。測らない回は 0。
/// 時計を読むのはくじにあたったときだけ (SAMPLE。待ったものも)
pub fn lock() -> u64 {
    let me = id() + 1;
    debug_assert!(!holding(), "BKL: cpu{} locks twice", me - 1);
    let c = &STATS.cpu[me - 1];
    let w = weigh(c);
    let timed = w != 0;
    let ticket = NEXT.fetch_add(1, Ordering::Relaxed);
    let t0 = if claim(ticket, me) {
        None
    } else {
        let t0 = if timed { crate::timer::uptime_ns() } else { 0 };
        queue(ticket, me);
        Some(t0)
    };
    add(&c.locks, 1);
    // くじにあたったものだけ、待った時間と持っていた時間を測って SAMPLE 倍。待ったものをいつも測ると、TCG では
    // 取ったあとに時計を読むのが重く (いくつもの CPU が同時に読むと 1 回 1 µs ほど: timer の粗い時計)、ロックを持つ
    // 時間が測るために伸びていた
    let now = if timed { crate::timer::uptime_ns() } else { 0 };
    if let (true, Some(t0)) = (timed, t0) {
        add(&c.wait, (now - t0) * w);
    }
    c.since.store(now, Ordering::Relaxed);
    c.weight.store(w, Ordering::Relaxed);
    crate::heap::quar_check("lock");
    crate::vm::DROPPED_UNMAPPED[me - 1].store(0, Ordering::Relaxed);
    own_user_pt();
    own_user_files();
    now
}

/// 空いていれば取る (待たない)
fn try_lock() -> bool {
    let me = id() + 1;
    let s = BKL.load(Ordering::Acquire) >> 8;
    if NEXT.compare_exchange(s, s + 1, Ordering::Acquire, Ordering::Relaxed).is_err() {
        return false;
    }
    // 持っているものも待っているものもなかった。あとから来たものが trade しようとして (この札は書いていないので、できずに)
    // すこしのあいだ持つことがあるだけ
    while !claim(s, me) {
        core::hint::spin_loop();
    }
    let c = &STATS.cpu[me - 1];
    add(&c.locks, 1);
    let w = weigh(c);
    c.since.store(if w != 0 { crate::timer::uptime_ns() } else { 0 }, Ordering::Relaxed);
    c.weight.store(w, Ordering::Relaxed);
    own_user_pt();
    own_user_files();
    true
}

/// now (いまの時刻) までを持っていた時間に足して放す
fn release(now: u64) {
    let c = &STATS.cpu[id()];
    let w = c.weight.load(Ordering::Relaxed);
    if w != 0 {
        add(&c.hold, now.saturating_sub(c.since.load(Ordering::Relaxed)) * w);
        // 例外のとちゅうで放す (give_way、unlocked)
        let s = &SEG[id()];
        if s.2.load(Ordering::Relaxed) != 0 {
            longest(s.1.load(Ordering::Relaxed), s.0.load(Ordering::Relaxed), now);
        }
    }
    BKL_PT.store(0, Ordering::SeqCst);
    BKL_FILES.store(0, Ordering::SeqCst);
    // 持っているあいだは、ほかのだれも書かないので、読んで書くだけでいい
    BKL.store(turn() + 1 << 8, Ordering::Release);
    // wfe で待っている CPU を起こす
    crate::arch::send_event();
}

/// 放す。そのまえとあとに、大きなロックなしの道が頼んでいった「起こす」を片づける (defer_wake)。
/// あとにも見るのは、放すまぎわに頼まれたもの (頼んだほうは取れなかったので、こちらに任せている) のため
pub fn unlock() {
    unlock_at(timed_now());
}

/// いまの時刻。この CPU のいまの hold も、いまの例外の区間 (SEG) も測っていなければ、時計を読まずに 0
pub fn timed_now() -> u64 {
    let i = id();
    if STATS.cpu[i].weight.load(Ordering::Relaxed) != 0 || SEG[i].2.load(Ordering::Relaxed) != 0 {
        crate::timer::uptime_ns()
    } else {
        0
    }
}

/// unlock と同じ。now は読んだばかりの時刻 (trap.rs: 時計をもう一度読まない)
pub fn unlock_at(now: u64) {
    crate::heap::quar_check("unlock");
    let mut now = Some(now);
    loop {
        let woke = drain_wakes();
        let t = match now.take() {
            Some(t) if !woke => t,
            _ => timed_now(),
        };
        release(t);
        // defer_wake と組 (あちらは PENDING_N を書いてから、こちらは放してから SeqCst の fence。どちらかが相手のものを見る)
        core::sync::atomic::fence(Ordering::SeqCst);
        if PENDING_N.load(Ordering::Relaxed) == 0 || !try_lock() {
            return;
        }
    }
}

// ---- ファイルシステムのロック (いまは ext4: extfs.rs が使う) ----
// 大きなロック (上) のほかに、ext4 の中 (ExtFs の Shared と ACell、ブロックのキャッシュ、ExtInode の数と Rc<ExtFs> の数) を守る。
// 読み書きロック: ext4 に入るところ (ExtInode の Inode の関数、ExtFs の外から呼ぶ関数) は、ひとりで持つ (fs_lock)。
// 大きなロックなしの作る・消す (fastdir.rs) と、ExtInode を落とすところ (数を減らすだけのとき) は、いっしょに持つ
// (fs_lock_shared): ちがうディレクトリなら同時に動く (Linux はディレクトリごとの i_rwsem と、グループごとのロック)。
// いっしょに持つものどうしは、ディレクトリごとのロック (DIR_LOCKS)、inode とブロックを取る・返すロック (ALLOC)、
// 帳簿のロック (BOOK、META_BOOK、NAME_BOOK: ExtFs の Shared をさわるあいだだけ) で分ける。ひとりで持とうとするものは、いっしょに持つものが
// みな出るのを待ち、待っているあいだは新しくいっしょには入れない (ひとりで持つ道が待ちつづけないように)。
// ひとりで持つのはスレッド (proc の番号。スケジューラの中は CPU) で、重ねて取れる。眠るとき (proc::sched) は手放し、
// 起きたらまた取る (大きなロックと同じく、眠っているあいだにほかが ext4 を変えてよい: with_block の wgen がそれを見る)。
// いっしょに持つのは CPU ごとに数える (カーネルは割り込みを止めて動き、いっしょに持ったまま眠らない) ので、重ねて取れる
// (ひとりで持っているものが、いっしょにと頼めば、重ねて取ったことに)。いっしょに持ったまま、ひとりで持とうとしては
// いけない (panic)。fd の表の門 (proc::Gate) より内側: 門の中でこのロックを待つのはよいが、このロックを持ったまま門を
// 待ってはいけない (file::gate_wait)。
static FS_OWNER: Line<AtomicUsize> = Line(AtomicUsize::new(0));
/// 重ねて取った数 (持ち主だけが書く)
static FS_DEPTH: AtomicUsize = AtomicUsize::new(0);
/// ひとりで持とうとして待っているものの数
static FS_WANT: AtomicUsize = AtomicUsize::new(0);
/// CPU ごとの、いっしょに持っている重ねた数 (その CPU だけが書く)。ひとりで持つ人は、みなが 0 になるのを待つ: 入るたびに同じ行を
/// 取りあわない
static FS_SHARED: [Line<AtomicUsize>; MAXCPU] = [const { Line(AtomicUsize::new(0)) }; MAXCPU];
/// 待った回数と時間 (ns。SAMPLE 回に 1 回測った見つもり) (/proc/bkl)
pub static FS_WAIT: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

// [lockless]
fn fs_me() -> usize {
    crate::proc::cur_index().unwrap_or(crate::proc::NPROC + id()) + 1
}

/// ext4 のロックを持っているしるし (落とすと放す)。true はいっしょに
pub struct FsGuard(bool);

/// ひとりで持つ
pub fn fs_lock() -> FsGuard {
    let me = fs_me();
    if FS_OWNER.0.load(Ordering::Relaxed) == me {
        FS_DEPTH.store(FS_DEPTH.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
        return FsGuard(false);
    }
    if FS_SHARED[id()].0.load(Ordering::Relaxed) != 0 {
        panic!("extfs: the ext4 lock is wanted alone while this CPU holds it shared");
    }
    fs_acquire(me);
    FS_DEPTH.store(1, Ordering::Relaxed);
    FsGuard(false)
}

/// いっしょに持つ (fastdir の作る・消すと、ExtInode を落とすところ)。ひとりで持っていれば、それを重ねて
// [lockless]
pub fn fs_lock_shared() -> FsGuard {
    if FS_OWNER.0.load(Ordering::Relaxed) == fs_me() {
        FS_DEPTH.store(FS_DEPTH.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
        return FsGuard(false);
    }
    #[cfg(aios_yield)]
    crate::debug::race_wait();
    let c = &FS_SHARED[id()].0;
    match c.load(Ordering::Relaxed) {
        0 => fs_acquire_shared(c),
        n => c.store(n + 1, Ordering::Relaxed),
    }
    FsGuard(true)
}

/// 待ちはじめ: 回数はいつも、時間は SAMPLE 回に 1 回だけ時計で測って SAMPLE 倍 (大きなロックと同じ: TCG では取ったあとに
/// 時計を読むのが重く、ロックを持つ時間が伸びる)
// [lockless]
fn wait_begin() -> u64 {
    let timed = FS_WAIT[0].fetch_add(1, Ordering::Relaxed) % SAMPLE == 0;
    if timed { crate::timer::uptime_ns().max(1) } else { 0 }
}

// [lockless]
fn wait_end(t0: u64) {
    if t0 != 0 {
        FS_WAIT[1].fetch_add((crate::timer::uptime_ns() - t0) * SAMPLE, Ordering::Relaxed);
    }
}

// [lockless]
pub fn sev() {
    crate::arch::send_event();
}

fn fs_acquire(me: usize) {
    let mut t0 = None;
    if FS_OWNER.0.compare_exchange(0, me, Ordering::SeqCst, Ordering::Relaxed).is_err() {
        t0 = Some(wait_begin());
        FS_WANT.fetch_add(1, Ordering::SeqCst);
        let mut w = Wait::new();
        loop {
            w.rest();
            if FS_OWNER.0.load(Ordering::Relaxed) == 0 && FS_OWNER.0.compare_exchange(0, me, Ordering::SeqCst, Ordering::Relaxed).is_ok() {
                break;
            }
        }
        FS_WANT.fetch_sub(1, Ordering::SeqCst);
    }
    // いっしょに持っているものが出るのを待つ (FS_OWNER を立てたので、新しくは入らない。入りかけたものは FS_OWNER を見て出る)
    let mut w = Wait::new();
    while FS_SHARED[..online()].iter().any(|c| c.0.load(Ordering::SeqCst) != 0) {
        if t0.is_none() {
            t0 = Some(wait_begin());
        }
        w.rest();
    }
    if let Some(t) = t0 {
        wait_end(t);
    }
}

// [lockless]
fn fs_acquire_shared(mine: &AtomicUsize) {
    let mut t0 = None;
    let mut w = Wait::new();
    loop {
        if FS_OWNER.0.load(Ordering::SeqCst) == 0 && FS_WANT.load(Ordering::SeqCst) == 0 {
            // 自分の印を立ててから持ち主を見る (ひとりで持つ人は、持ち主を書いてから印を見る: どちらかがかならず気づく)
            mine.store(1, Ordering::SeqCst);
            if FS_OWNER.0.load(Ordering::SeqCst) == 0 {
                break;
            }
            // ひとりで持とうとするものが先だった
            mine.store(0, Ordering::SeqCst);
            sev();
        }
        if t0.is_none() {
            t0 = Some(wait_begin());
        }
        w.rest();
    }
    if let Some(t) = t0 {
        wait_end(t);
    }
}

fn fs_release() {
    FS_DEPTH.store(0, Ordering::Relaxed);
    FS_OWNER.0.store(0, Ordering::Release);
    sev();
}

impl Drop for FsGuard {
    fn drop(&mut self) {
        if self.0 {
            let c = &FS_SHARED[id()].0;
            let n = c.load(Ordering::Relaxed);
            c.store(n - 1, Ordering::Release);
            if n == 1 {
                sev();
            }
            return;
        }
        let d = FS_DEPTH.load(Ordering::Relaxed);
        if d > 1 {
            FS_DEPTH.store(d - 1, Ordering::Relaxed);
        } else {
            fs_release();
        }
    }
}

/// 眠る前 (proc::sched): いまのスレッドが ext4 のロックを持っていれば手放し、重ねた数を返す (0 なら持っていない)
pub fn fs_unlock_for_sleep() -> usize {
    if FS_SHARED[id()].0.load(Ordering::Relaxed) != 0 {
        panic!("extfs: sleeping while holding the ext4 lock shared");
    }
    if FS_OWNER.0.load(Ordering::Relaxed) != fs_me() {
        return 0;
    }
    let d = FS_DEPTH.load(Ordering::Relaxed);
    fs_release();
    d
}

/// 起きたあと: fs_unlock_for_sleep が手放したものを取りなおす
pub fn fs_relock_after_sleep(d: usize) {
    if d > 0 {
        fs_acquire(fs_me());
        FS_DEPTH.store(d, Ordering::Relaxed);
    }
}

/// システムコールや例外から戻るとき: ext4 のロックを持ったままなら、取ったところと放すところの組がこわれている
/// (そのままでは ext4 に入るものがみな止まる)
// [lockless]
pub fn fs_check_released() {
    if FS_OWNER.0.load(Ordering::Relaxed) == fs_me() {
        panic!("extfs: the ext4 lock is still held on the way out (depth {})", FS_DEPTH.load(Ordering::Relaxed));
    }
    if FS_SHARED[id()].0.load(Ordering::Relaxed) != 0 {
        panic!("extfs: the ext4 lock is still held shared on the way out");
    }
}

/// この CPU が、ファイルシステムのロックをいっしょに持っている
// [lockless]
pub fn fs_shared_here() -> bool {
    FS_SHARED[id()].0.load(Ordering::Relaxed) != 0
}

/// いまのスレッドが、ファイルシステムのロックをひとりで持っている
// [lockless]
pub fn fs_owned_here() -> bool {
    FS_OWNER.0.load(Ordering::Relaxed) == fs_me()
}

// ---- 大きなロックなしの道からの「起こす」 ----
// パイプの読み書きの速い道 (file::Pipe::fast_rw) は、眠っている人や待っている人がいても進めて、起こすのは
// ここに頼む。大きなロックが空いていればシステムコールの終わりに取って起こし、だれかが持っていれば、その CPU が放すときに起こす

const NPENDING: usize = 64;
static PENDING: crate::spinlock::SpinLock<([usize; NPENDING], usize)> = crate::spinlock::SpinLock::new(([0; NPENDING], 0));
/// PENDING の数 (PENDING を持って書く)。放すたびに見るので、PENDING を取らずに読めるように
static PENDING_N: AtomicUsize = AtomicUsize::new(0);

/// この CPU が頼んだものがある (wake_deferred で見る)
static KICK: [AtomicBool; MAXCPU] = [const { AtomicBool::new(false) }; MAXCPU];
/// PENDING がいっぱいで入らなかったもの (CPU ごと。wake_deferred で自分で起こす)
static OVERFLOW: [crate::spinlock::SpinLock<Vec<usize>>; MAXCPU] = [const { crate::spinlock::SpinLock::new(Vec::new()) }; MAXCPU];

/// key (パイプ) で待っているものを起こしてもらう。大きなロックを持たずに呼ぶ。ここでは頼むだけで、大きなロックは取らない:
/// 呼ぶほうは fd の表の門 (proc::Gate) の中にいることがあり、大きなロックを取ると、同じ表のロックなしの close が終わるのを
/// 待つ (own_user_files)。その close は門の中の人が出るのを待つので、どちらも進まなくなる。取るのは、門を出たあと、
/// システムコールの終わりの wake_deferred で
// [lockless]
pub fn defer_wake(key: usize) {
    {
        let mut p = PENDING.lock();
        let n = p.1;
        if !p.0[..n].contains(&key) {
            if n < NPENDING {
                p.0[n] = key;
                p.1 = n + 1;
                PENDING_N.store(n + 1, Ordering::Relaxed);
            } else {
                drop(p);
                OVERFLOW[id()].lock().push(key);
            }
        }
    }
    KICK[id()].store(true, Ordering::Relaxed);
}

/// 大きなロックなしのシステムコールの終わり (entry.rs。何のロックも門も持たずに): defer_wake で頼んだものがあり、大きな
/// ロックが空いていれば、取って起こす。だれかが持っていれば、その CPU が放すときに起こす
#[inline]
// [lockless]
pub fn wake_deferred() {
    if KICK[id()].load(Ordering::Relaxed) {
        wake_deferred_slow();
    }
}

#[cold]
// [lockless]
fn wake_deferred_slow() {
    KICK[id()].store(false, Ordering::Relaxed);
    let over = core::mem::take(&mut *OVERFLOW[id()].lock());
    if !over.is_empty() {
        // lockless-ok: ここで大きなロックを取る (起こすのはその中で)
        lock();
        for k in over {
            // lockless-ok: 大きなロックの中
            crate::file::wake_key(k);
        }
        // lockless-ok: 取ったものを放す
        unlock();
        return;
    }
    core::sync::atomic::fence(Ordering::SeqCst);
    // lockless-ok: 空いていれば大きなロックを取って放す (放すときに頼んだものを起こす: unlock_at)
    if try_lock() {
        // lockless-ok: 取ったものを放す
        unlock();
    }
}

/// 頼まれていたものを起こす (大きなロックを持って)。起こしたら true
pub fn drain_wakes() -> bool {
    let mut woke = false;
    // 見おとしても、放したあとに unlock_at が見なおす
    while PENDING_N.load(Ordering::Relaxed) != 0 {
        let (keys, n) = {
            let mut p = PENDING.lock();
            let n = p.1;
            p.1 = 0;
            PENDING_N.store(0, Ordering::Relaxed);
            (p.0, n)
        };
        for &k in &keys[..n] {
            crate::file::wake_key(k);
        }
        woke |= n > 0;
    }
    // 起こしたものにこの CPU をゆずることになった: ここはユーザーへ戻るときの見なおし (take_resched) のあとか、それのない速い道なので、
    // 自分に割り込みを送って、戻ったところで見る (前は、つぎの tick まで待たせた)
    if woke && crate::proc::resched_due() {
        crate::irq::send_ipi(target(id()));
    }
    woke
}

// ---- 大きなロックの統計 (/proc/bkl。ロックを細かくするとき、どこから分けるかを決めるため) ----

const NSYS: usize = 512;

/// ロックを待った時間と持っていた時間は、SAMPLE 回に 1 回ほどだけ時計で測り、SAMPLE 倍して足す。QEMU の TCG では時計 (cntvct) を読むのが 150〜240 ns と、システムコールのほかのところぜんぶ (1 µs ほど)
/// にくらべて重く、出入りで 2 回読むと 4 割になっていた。Linux もプロセスの時間を出入りのたびには測らず、時計の割り込みの
/// たびに見る (tick で数える)。どれを測るかはくじ (xorshift) で選ぶ: 決まった順だと、交互に呼ぶもの (read と write など)
/// の片方だけが測られる
pub const SAMPLE: u64 = 8;

pub struct CpuStat {
    /// ロックを待っていた時間 (ns)
    pub wait: AtomicU64,
    /// ロックを持っていた時間 (ns。SAMPLE のぶん、見つもり)
    pub hold: AtomicU64,
    pub locks: AtomicU64,
    /// いま持ちはじめた時刻 (測らない回は 0)
    pub since: AtomicU64,
    /// いま持っている分を測っているなら、その重み (1 か SAMPLE)。0 は測っていない
    pub weight: AtomicU64,
    /// くじ (xorshift の種)
    pub dice: AtomicU64,
}

/// くじを引く: SAMPLE 回に 1 回ほどあたる (上の 3 ビットが 0)
/// この CPU のくじ (SAMPLE 回に 1 回ほど true): ほかの統計も、時計を読む回をこれで選ぶ
pub fn draw_here() -> bool {
    draw(&STATS.cpu[id()])
}

/// ロックを取るたびに、みな測る (/proc/bkl に all と書く: LONGEST を取りこぼさない)。でなければ、くじにあたった回だけ
pub static WEIGH_ALL: AtomicBool = AtomicBool::new(false);

/// いま取るロックを測る重み (0 なら測らない)
fn weigh(c: &CpuStat) -> u64 {
    if WEIGH_ALL.load(Ordering::Relaxed) {
        1
    } else if draw(c) {
        SAMPLE
    } else {
        0
    }
}

fn draw(c: &CpuStat) -> bool {
    let mut x = c.dice.load(Ordering::Relaxed);
    x ^= x << 13;
    x ^= x >> 7;
    x ^= x << 17;
    c.dice.store(x, Ordering::Relaxed);
    x >> (64 - SAMPLE.trailing_zeros()) == 0
}

pub struct Stats {
    pub cpu: [CpuStat; MAXCPU],
    /// システムコールの番号ごとの (回数, ロックを持っていた時間)。途中で眠ったものは、眠るまでと起きてからの分
    pub sys: [(AtomicU64, AtomicU64); NSYS],
    pub fault: (AtomicU64, AtomicU64),
    pub irq: (AtomicU64, AtomicU64),
    /// カーネルのスレッド (proc::kthread) が 1 回まわるあいだ
    pub kthread: (AtomicU64, AtomicU64),
    /// syscall::FD_SYS のシステムコールの、fd の開いたものの種類 (file::CLASSES) ごとの (回数, 時間)。sys には数えない
    pub fd: [[(AtomicU64, AtomicU64); NCLASS]; NFD],
    /// 途中で眠ったので数えなかったもの
    pub slept: AtomicU64,
    /// 数えはじめた時刻 (書くと 0 からやりなおす)
    pub start: AtomicU64,
}

const Z: AtomicU64 = AtomicU64::new(0);
/// STATS の数に足す。書くのは大きなロックを持っているものだけ (stats_reset も) なので、読んで書くだけでいい
/// (fetch_add の ldxr/stxr の輪より軽い)
// [lockless]
fn add(a: &AtomicU64, v: u64) {
    a.store(a.load(Ordering::Relaxed) + v, Ordering::Relaxed);
}

pub static STATS: Stats = Stats {
    cpu: [const { CpuStat { wait: Z, hold: Z, locks: Z, since: Z, weight: Z, dice: AtomicU64::new(0x9e37_79b9_7f4a_7c15) } }; MAXCPU],
    sys: [const { (Z, Z) }; NSYS],
    fault: (Z, Z),
    irq: (Z, Z),
    kthread: (Z, Z),
    fd: [const { [const { (Z, Z) }; NCLASS] }; NFD],
    slept: Z,
    start: Z,
};

/// スケジューラでほかのプロセスへ切りかえた回数 (ロックを持ったまま眠ったかを見る)
pub static SWITCHES: AtomicU64 = AtomicU64::new(0);

/// 起こされたものにゆずらせた数 (proc.rs preempt)
pub static PREEMPTS: AtomicUsize = AtomicUsize::new(0);
/// 大きなロックなしで片づけたページフォルト (vm.rs fast_fault)
pub static FAST_FAULTS: AtomicU64 = AtomicU64::new(0);
/// ページフォールトの数 (起きてからずっと。/proc/vmstat の pgfault)
pub static FAULTS: AtomicU64 = AtomicU64::new(0);
/// そのうち、メモリになくてディスクから読んだもの (pgmajfault)
pub static MAJFAULTS: AtomicU64 = AtomicU64::new(0);

/// 例外 1 つぶんの、ロックを持っていた時間を数える (trap.rs)。sys はシステムコールの番号
pub enum Cause {
    Sys(u64),
    /// syscall::FD_SYS の何番めか、fd の開いたものの種類 (file::CLASSES の番号)
    SysFd(usize, usize),
    Fault,
    Irq,
    /// カーネルのスレッドの 1 回 (vfs::flusher)
    Kthread,
}

const NFD: usize = crate::syscall::FD_SYS.len();
const NCLASS: usize = crate::file::CLASSES.len();

impl Cause {
    /// システムコール nr (1 つめの引数 a0)。fd を取るもの (syscall::FD_SYS) は、その fd の開いたものの種類で分ける
    /// (大きなロックを持って呼ぶ: fd の表を見る)
    pub fn sys(nr: u64, a0: u64) -> Cause {
        match crate::syscall::FD_SYS.iter().position(|&n| n == nr) {
            Some(j) => Cause::SysFd(j, crate::file::class_of(a0)),
            None => Cause::Sys(nr),
        }
    }
}

/// 原因の番号 (index_of) の数
pub const NCAUSE: usize = NSYS + 3 + NFD * NCLASS;

/// 原因ごとの、放さずに (ゆずらずに) 持ちつづけた時間のいちばん長いもの (ns)。測るのは、くじにあたった回だけ
pub static LONGEST: [AtomicU64; NCAUSE] = [const { AtomicU64::new(0) }; NCAUSE];

/// 区間 (from から now まで) の終わり: そのあいだにロックを取りなおしていれば、そこから
fn longest(idx: u64, from: u64, now: u64) {
    let since = STATS.cpu[id()].since.load(Ordering::Relaxed);
    if since != 0
        && now != 0
        && let Some(l) = LONGEST.get(idx as usize)
    {
        let ns = now.saturating_sub(from.max(since));
        if ns > l.load(Ordering::Relaxed) {
            l.store(ns, Ordering::Relaxed);
        }
    }
}

/// 原因 idx の名前。fd のシステムコールは「read pipe」のように種類ごと
pub fn cause_name(idx: usize) -> alloc::string::String {
    use alloc::format;
    let sys = |i: u64| crate::syscall::name(i).map_or(format!("sys{}", i), |x| x.to_ascii_lowercase());
    match idx {
        n if n < NSYS => sys(n as u64),
        n if n == NSYS => "(page fault)".into(),
        n if n == NSYS + 1 => "(irq)".into(),
        n if n == NCAUSE - 1 => "(kernel thread)".into(),
        n => format!("{} {}", sys(crate::syscall::FD_SYS[(n - NSYS - 2) / NCLASS]), crate::file::CLASSES[(n - NSYS - 2) % NCLASS]),
    }
}

pub fn slot_of(idx: u64) -> Option<&'static (AtomicU64, AtomicU64)> {
    match idx as usize {
        n if n < NSYS => Some(&STATS.sys[n]),
        n if n == NSYS => Some(&STATS.fault),
        n if n == NSYS + 1 => Some(&STATS.irq),
        n if n < NSYS + 2 + NFD * NCLASS => Some(&STATS.fd[(n - NSYS - 2) / NCLASS][(n - NSYS - 2) % NCLASS]),
        n if n == NSYS + 2 + NFD * NCLASS => Some(&STATS.kthread),
        _ => None,
    }
}

fn index_of(cause: &Cause) -> u64 {
    match *cause {
        Cause::Sys(n) if (n as usize) < NSYS => n,
        Cause::Sys(_) => u64::MAX,
        Cause::SysFd(j, k) => (NSYS + 2 + j * NCLASS + k) as u64,
        Cause::Fault => NSYS as u64,
        Cause::Irq => NSYS as u64 + 1,
        Cause::Kthread => (NSYS + 2 + NFD * NCLASS) as u64,
    }
}

/// CPU ごとの、いまロックを持って動いている区間 (始まった時刻, 原因の番号, 重み)。途中で眠るシステムコールも、
/// 眠るまでと起きてからの分を数えるため (sched が区切る)。重みはロックを取ったときのくじ (SAMPLE)、0 なら時間は測らない
static SEG: [(AtomicU64, AtomicU64, AtomicU64); MAXCPU] = [const { (AtomicU64::new(0), AtomicU64::new(u64::MAX), AtomicU64::new(0)) }; MAXCPU];

/// 例外の始まり (ロックを取ったあと。t0 は取った時刻、測らない回は 0)
pub fn seg_begin(cause: &Cause, t0: u64) {
    let i = id();
    let s = &SEG[i];
    s.0.store(t0, Ordering::Relaxed);
    s.1.store(index_of(cause), Ordering::Relaxed);
    s.2.store(STATS.cpu[i].weight.load(Ordering::Relaxed), Ordering::Relaxed);
}

/// 眠る (ほかへ切りかえる) まえ: ここまでの分を足す。返すのは (原因の番号, 重み) (起きたら seg_resume に)
pub fn seg_pause() -> (u64, u64) {
    let s = &SEG[id()];
    let idx = s.1.swap(u64::MAX, Ordering::Relaxed);
    let w = s.2.swap(0, Ordering::Relaxed);
    if w != 0
        && let Some(slot) = slot_of(idx)
    {
        let (from, now) = (s.0.load(Ordering::Relaxed), crate::timer::uptime_ns());
        longest(idx, from, now);
        add(&slot.1, now.saturating_sub(from) * w);
    }
    (idx, w)
}

/// 起きた (切りかえから戻った): 続きの区間を始める
pub fn seg_resume((idx, w): (u64, u64)) {
    let s = &SEG[id()];
    s.0.store(if w != 0 { crate::timer::uptime_ns() } else { 0 }, Ordering::Relaxed);
    s.1.store(idx, Ordering::Relaxed);
    s.2.store(w, Ordering::Relaxed);
}

/// 例外 1 つぶんを数える (trap.rs)。ns はロックを取ってからの時間、now はいまの時刻 (timed_now。測らない回は 0)。
/// 回数はいつも、時間は区間の重みで
pub fn account(cause: Cause, ns: u64, slept: bool, now: u64) {
    let s = &SEG[id()];
    let w = s.2.swap(0, Ordering::Relaxed);
    s.1.store(u64::MAX, Ordering::Relaxed);
    let idx = index_of(&cause);
    let Some(slot) = slot_of(idx) else { return };
    add(&slot.0, 1);
    if w != 0 {
        longest(idx, s.0.load(Ordering::Relaxed), now);
    }
    if slept {
        // 眠るまでの分は seg_pause が足した。起きてからの分を
        add(&STATS.slept, 1);
        if w != 0 {
            add(&slot.1, now.saturating_sub(s.0.load(Ordering::Relaxed)) * w);
        }
        return;
    }
    add(&slot.1, ns * w);
}

/// デバイスの終わりを回って待った回数と時間 (ns): 0 はディスク (virtio-blk)、1 は画面 (virtio-gpu)。
/// 2 はスケジューラが次を選んでページ表を載せるまで (ロックを持ったまま)。3 は起こされてから走りだすまで (待ち時間)。
/// 大きなロックを持ったまま待つものがどれだけあるかを /proc/bkl で見るため
pub static DEV_WAIT: [(AtomicU64, AtomicU64); 4] = [const { (AtomicU64::new(0), AtomicU64::new(0)) }; 4];
/// ディスクを眠って待った数。数えるのは装置 (Linux の vm_event の数と同じく、数は core に置く)
pub static DISK_SLEPT: AtomicU64 = AtomicU64::new(0);
/// ディスクを、眠らずに、大きなロックを持ったまま待った数、合わせた ns、いちばん長い ns。そのあいだ、ほかの CPU はカーネルに
/// 入れない: 答えの遅いディスク (USB) では、機械がまるごと固まって見える
pub static DISK_HELD: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
/// DISK_HELD の、さいごの 4 つの原因の番号 (cause_name。数を 4 で割ったあまりのところに)
pub static DISK_HELD_BY: [AtomicU64; 4] = [const { AtomicU64::new(u64::MAX) }; 4];
/// AF_UNIX の大きなロックなしの read / write (unix.rs の fast_rw) の数: 書いた、読んだ、ふつうの道へ
pub static UNIX_FAST: crate::cell::Tally<3> = crate::cell::Tally::new();

/// DEV_WAIT に 1 回分を足す
pub fn dev_wait(i: usize, t0: u64) {
    DEV_WAIT[i].0.fetch_add(1, Ordering::Relaxed);
    DEV_WAIT[i].1.fetch_add(crate::timer::uptime_ns().saturating_sub(t0), Ordering::Relaxed);
}

/// ディスクを t0 から待ちおわった (sleep: 眠って待った)
pub fn disk_wait(t0: u64, sleep: bool) {
    dev_wait(0, t0);
    if sleep {
        DISK_SLEPT.fetch_add(1, Ordering::Relaxed);
    } else if crate::proc::try_current().is_some() {
        let ns = crate::timer::uptime_ns().saturating_sub(t0);
        let n = DISK_HELD[0].fetch_add(1, Ordering::Relaxed);
        DISK_HELD_BY[n as usize % 4].store(SEG[id()].1.load(Ordering::Relaxed), Ordering::Relaxed);
        DISK_HELD[1].fetch_add(ns, Ordering::Relaxed);
        DISK_HELD[2].fetch_max(ns, Ordering::Relaxed);
    }
}

/// いまの番 (放すたびに 1 つ進む: 同じなら、そのあいだ持ったまま)
pub fn turn() -> usize {
    BKL.load(Ordering::Relaxed) >> 8
}

/// 持っているロックを、ほかの CPU が待っているか
pub fn waited() -> bool {
    NEXT.load(Ordering::Relaxed) != turn() + 1
}

/// この CPU がロックを持っているか
// [lockless]
pub fn holding() -> bool {
    BKL.load(Ordering::Relaxed) & HOLDER == id() + 1
}

/// 持っていれば大きなロックを放して f をし、取りなおす (gpu::unlocked と同じ)。f は大きなロックのものにさわらない
/// (ロックなしの道の印のあるものと、自分だけのもの。Rc の数も変えない)。システムコールの中は割り込みが止まっているので、途中で
/// 放しても横取りされない。取りなおすときに、いまのプロセスの表と fd の表をまた置く (lock の own_user_pt / own_user_files)
pub fn unlocked<R>(f: impl FnOnce() -> R) -> R {
    if !holding() {
        return f();
    }
    unlock();
    let r = f();
    lock();
    r
}

// ---- 2 つめからの CPU ----

#[unsafe(no_mangle)]
pub extern "C" fn secondary_main(cpu: usize) -> ! {
    crate::trap::init();
    crate::irq::init_cpu();
    crate::timer::init_cpu();
    lock();
    init_topology(cpu);
    ONLINE.fetch_add(1, Ordering::AcqRel);
    println!("smp: cpu{} online", cpu);
    crate::proc::scheduler()
}

/// DTB の CPU を起こす (cpu0 から、ロックを持って)。maxcpus=N / nosmp で減らせる
pub fn start() {
    let max = if crate::dtb::arg("nosmp").is_some() || crate::dtb::bootargs().is_some_and(|a| a.split_whitespace().any(|w| w == "nosmp")) {
        1
    } else {
        crate::dtb::arg("maxcpus").and_then(|n| n.parse().ok()).unwrap_or(MAXCPU).clamp(1, MAXCPU)
    };
    let me = crate::arch::hw_cpu_id();
    TARGET[0].store(crate::arch::ipi_target(me), Ordering::Relaxed);
    init_topology(0);
    let trade = crate::dtb::arg("aios.trade").map_or_else(crate::arch::guest, |v| v != "0");
    TRADE.store(trade, Ordering::Relaxed);
    if let Some(ns) = crate::dtb::arg("aios.trade").and_then(|v| v.parse().ok()).filter(|&ns| ns > 1) {
        LATE.store(ns, Ordering::Relaxed);
    }
    let mut n = 1;
    let mut started = 0;
    crate::dtb::each_cpu(|mpidr, method, release| {
        if mpidr == me || n >= max {
            return;
        }
        let cpu = n;
        TARGET[cpu].store(crate::arch::ipi_target(mpidr), Ordering::Relaxed);
        match crate::arch::smpboot::start(cpu, mpidr, method, release) {
            Ok(()) => {
                n += 1;
                started += 1;
            }
            Err(r) => println!("smp: cannot start cpu {:#x} ({})", mpidr, r),
        }
    });
    if started == 0 {
        return;
    }
    // 起きた CPU はロックを待っているので、いったん放して待つ
    let want = 1 + started;
    unlock();
    for _ in 0..50_000_000 {
        if online() >= want {
            break;
        }
        core::hint::spin_loop();
    }
    lock();
    println!("smp: {} cpus", online());
    crate::vm::calibrate_tlbi();
}
