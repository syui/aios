// membarrier(2) (Linux の kernel/sched/membarrier.c): 呼んだスレッドが 1 度重いことをするかわりに、相手のスレッドは
// バリアを書かなくてよくなる。.NET (GC がスレッドを止めるとき)、JVM、liburcu、jemalloc が使う
//
//   PRIVATE_EXPEDITED             自分のアドレス空間のスレッドを走らせている CPU に、いますぐバリアを通らせる
//   PRIVATE_EXPEDITED_SYNC_CORE   あわせて、先に読んでいた命令も捨てさせる (JIT が書きかえたあと)
//   GLOBAL, GLOBAL_EXPEDITED      どのプロセスのスレッドにも (Linux の GLOBAL は RCU を待つので ms かかる。ここでは同じ道)
//   REGISTER_*                    先に頼んでおくもの (mm ごと。fork は受けつぎ、exec で消える)。PRIVATE_* は、ないと EPERM
//   PRIVATE_EXPEDITED_RSEQ        あわせて、rseq のひと続きの命令 (rseq.rs) を、はじめからやりなおさせる。flags が 1 なら、cpu の
//                                 番号の CPU だけに (CPU ごとの表を、ほかの CPU から片づけるとき: librseq、tcmalloc)
//
// 相手の CPU ごとに番号 (need) を置いて割り込みを送り、done がそこへ追いつくのを待つ。相手は、割り込みの入口か、大きな
// ロックを待っているあいだに serve で答える (カーネルの中は割り込みを止めているので、ロックを待つものが答えないと、
// ロックを持って待つこちらと止まりあう)。表を載せていない CPU は飛ばす: 載せかえる道 (vm::activate) がバリアを通る。
// たしかめは test/membarrier.c
//
// 同じ頼みで、ほかの CPU を安全なところに止めておくこともできる (stopped: Linux の stop_machine)
use crate::cell::StoreMb;
use crate::smp::{id, idle, online, target};
use crate::vm::may_be_loaded;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering, fence};

const GLOBAL: i32 = 1 << 0;
const GLOBAL_EXPEDITED: i32 = 1 << 1;
const REGISTER_GLOBAL_EXPEDITED: i32 = 1 << 2;
const PRIVATE_EXPEDITED: i32 = 1 << 3;
const REGISTER_PRIVATE_EXPEDITED: i32 = 1 << 4;
const PRIVATE_EXPEDITED_SYNC_CORE: i32 = 1 << 5;
const REGISTER_PRIVATE_EXPEDITED_SYNC_CORE: i32 = 1 << 6;
const PRIVATE_EXPEDITED_RSEQ: i32 = 1 << 7;
const REGISTER_PRIVATE_EXPEDITED_RSEQ: i32 = 1 << 8;
const GET_REGISTRATIONS: i32 = 1 << 9;
/// flags: cpu の番号の CPU だけに (PRIVATE_EXPEDITED_RSEQ だけ)
const FLAG_CPU: u32 = 1;
/// QUERY の答え
const ALL: i32 = GLOBAL
    | GLOBAL_EXPEDITED
    | REGISTER_GLOBAL_EXPEDITED
    | PRIVATE_EXPEDITED
    | REGISTER_PRIVATE_EXPEDITED
    | PRIVATE_EXPEDITED_SYNC_CORE
    | REGISTER_PRIVATE_EXPEDITED_SYNC_CORE
    | PRIVATE_EXPEDITED_RSEQ
    | REGISTER_PRIVATE_EXPEDITED_RSEQ
    | GET_REGISTRATIONS;

const EPERM: i64 = 1;
const EINVAL: i64 = 22;

/// CPU ごとの頼み
#[repr(align(64))]
struct Ask {
    need: AtomicU64,
    done: AtomicU64,
    /// 命令も読みなおす (SYNC_CORE)
    sync: AtomicBool,
    /// rseq のひと続きの命令をやりなおす
    rseq: AtomicBool,
}

static ASK: [Ask; crate::smp::MAXCPU] = [const { Ask { need: AtomicU64::new(0), done: AtomicU64::new(0), sync: AtomicBool::new(false), rseq: AtomicBool::new(false) } }; crate::smp::MAXCPU];
static EPOCH: AtomicU64 = AtomicU64::new(0);

/// ほかの CPU を止めている (stopped) CPU の番号 + 1 (0 なら止めていない)
static STOP: AtomicUsize = AtomicUsize::new(0);

/// 大きなロックの中で: ほかの CPU がみな、ユーザーから割り込みで入ったところか、大きなロックを待つところで止まっているあいだに
/// f をする (Linux の stop_machine)。大きなロックなしの道 (statc、fastdir、file の fast_*、vm の fast_*) は割り込みを止めたまま
/// 終わりまで走るので、f のあいだはどこにも途中のものがいない: その道が門を通らずに読むもの (ほかのプロセスの cwd、OpenFile の
/// パス) を書きかえてよい。眠っている CPU は飛ばす (起きても、ユーザーへ行く前に大きなロックを待つ)。
/// f は眠らず、ext4 のロックを取らない (待っている相手が持っていることはないが、f のまえに取って持っていると、それを待つ
/// 相手が止まりに来ない)。1 回に割り込みの行き来の時間がかかるので、まれなことにだけ
pub fn stopped<R>(f: impl FnOnce() -> R) -> R {
    debug_assert!(crate::smp::holding(), "stopped without the big kernel lock");
    if online() < 2 {
        return f();
    }
    crate::smp::fs_check_released();
    STOP.store_mb(id() + 1);
    everywhere(0, With::Barrier, None);
    let r = f();
    STOP.store(0, Ordering::Release);
    r
}

/// この CPU への頼みがあれば答える
#[inline]
// [lockless]
pub fn serve() {
    let me = id();
    let a = &ASK[me];
    if a.need.load(Ordering::Acquire) == a.done.load(Ordering::Relaxed) {
        return;
    }
    let mut w = crate::lastwords::Wait::new();
    loop {
        let n = a.need.load(Ordering::Acquire);
        if n != a.done.load(Ordering::Relaxed) {
            fence(Ordering::SeqCst);
            if a.sync.swap(false, Ordering::SeqCst) {
                crate::arch::sync_core();
            }
            if a.rseq.swap(false, Ordering::SeqCst) {
                crate::rseq::preempted();
            }
            a.done.store(n, Ordering::Release);
        }
        // 止めている人 (stopped) がいれば、終わるまでここにいる (頼みは STOP を立てたあとに来るので、答えたあとに見える)。
        // そのあいだに来た頼み (次に止める人のものも) にも答える
        let stop = STOP.load(Ordering::Acquire);
        if stop == 0 || stop == me + 1 {
            return;
        }
        w.spin();
    }
}

/// バリアといっしょにすること
#[derive(Clone, Copy, PartialEq)]
enum With {
    Barrier,
    SyncCore,
    Rseq,
}

/// root (0 ならどれでも) を載せているほかの CPU (only があれば、その 1 つだけ) がみなバリアを通るまで待つ
// [lockless]
fn everywhere(root: usize, with: With, only: Option<usize>) {
    let sync = with == With::SyncCore;
    // ここまでの読み書きは、下で「載せていない」「眠っている」と見るより前に見える
    fence(Ordering::SeqCst);
    let me = id();
    let there = |c: usize| root == 0 || may_be_loaded(c, root);
    let mut wait = 0u64;
    // 眠っている CPU は、起きるときにバリアを通る (smp::set_idle)
    for c in (0..online()).filter(|&c| c != me && only.is_none_or(|o| o == c) && there(c) && (sync || !idle(c))) {
        if sync {
            ASK[c].sync.store_mb(true);
        }
        if with == With::Rseq {
            ASK[c].rseq.store_mb(true);
        }
        wait |= 1 << c;
    }
    // 番号は、相手みなに印を書いたあとで取る: 相手は need を読んでから印を見るので、e より後の番号に答えた相手は、この印も見ている。
    // 先に番号を取ると、印を書くまえに、同時に頼んだほかの CPU の後の番号に相手が答えて done がこちらを追いこし、印を見ないまま
    // 済んだことになる (x86_64 の TLB の頼み (arch の smpboot.rs の add) と同じ順)
    let e = EPOCH.fetch_add(1, Ordering::SeqCst) + 1;
    for c in (0..online()).filter(|&c| wait >> c & 1 != 0) {
        ASK[c].need.fetch_max(e, Ordering::SeqCst);
        // lockless-ok: 割り込みの装置に 1 つ書くだけ (だれのロックもいらない)
        crate::irq::send_ipi(target(c));
    }
    if wait != 0 {
        // 大きなロックを wfe で待っているものも起こす
        crate::arch::send_event();
    }
    let mut w = crate::lastwords::Wait::new();
    while wait != 0 {
        // 互いに頼みあっても止まらないように
        serve();
        for c in 0..online() {
            if wait >> c & 1 != 0 && (ASK[c].done.load(Ordering::Acquire) >= e || !there(c)) {
                wait &= !(1 << c);
            }
        }
        w.spin();
    }
    if sync {
        crate::arch::sync_core();
    }
    fence(Ordering::SeqCst);
}

/// reg は mm の REGISTER_* の印、root はそのページ表
// [lockless]
pub fn sys(reg: &AtomicU32, root: usize, cmd: i32, flags: u32, cpu: i32) -> Result<i64, i64> {
    if flags != 0 && (cmd != PRIVATE_EXPEDITED_RSEQ || flags != FLAG_CPU) {
        return Err(-EINVAL);
    }
    let private = |ready: i32, with: With, only: Option<usize>| {
        if reg.load(Ordering::Acquire) & ready as u32 == 0 {
            return Err(-EPERM);
        }
        everywhere(root, with, only);
        Ok(0)
    };
    match cmd {
        0 => Ok(ALL as i64),
        GLOBAL | GLOBAL_EXPEDITED => {
            everywhere(0, With::Barrier, None);
            Ok(0)
        }
        PRIVATE_EXPEDITED => private(REGISTER_PRIVATE_EXPEDITED, With::Barrier, None),
        PRIVATE_EXPEDITED_SYNC_CORE => private(REGISTER_PRIVATE_EXPEDITED_SYNC_CORE, With::SyncCore, None),
        // 負の番号は、どの CPU にも
        PRIVATE_EXPEDITED_RSEQ => private(REGISTER_PRIVATE_EXPEDITED_RSEQ, With::Rseq, (flags != 0 && cpu >= 0).then_some(cpu as usize)),
        REGISTER_GLOBAL_EXPEDITED | REGISTER_PRIVATE_EXPEDITED | REGISTER_PRIVATE_EXPEDITED_SYNC_CORE | REGISTER_PRIVATE_EXPEDITED_RSEQ => {
            reg.fetch_or(cmd as u32, Ordering::SeqCst);
            Ok(0)
        }
        // Linux は SYNC_CORE か RSEQ だけを頼んでも、PRIVATE_EXPEDITED も頼んだと答える (使うと EPERM のまま)
        GET_REGISTRATIONS => Ok(match reg.load(Ordering::Acquire) as i32 {
            r if r & (REGISTER_PRIVATE_EXPEDITED_SYNC_CORE | REGISTER_PRIVATE_EXPEDITED_RSEQ) != 0 => r | REGISTER_PRIVATE_EXPEDITED,
            r => r,
        } as i64),
        _ => Err(-EINVAL),
    }
}
