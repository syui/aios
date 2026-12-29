// rseq(2): やりなおせるひと続きの命令 (restartable sequences。Linux の kernel/rseq.c と include/linux/rseq_entry.h、
// 番号 mm_cid は kernel/sched/core.c)
//
// スレッドが置いた struct rseq (ふつう libc が TLS に置く) に、カーネルがユーザーへ戻る前に、いまの CPU の番号と、アドレス空間の
// 中で同時に走っているスレッドどうしで重ならない小さな番号 (mm_cid) を書く。sched_getcpu はシステムコールなしで読め、CPU ごとの
// 表 (tcmalloc、jemalloc、librseq) は atomic なしでさわれる: 途中で切りかえられるか、割り込みのあとにシグナルが来たら、カーネルが
// 決めた場所 (abort_ip) へ飛ばしてやりなおさせる (rseq_cs)
//
// 形は 2 つ (Linux と同じ)。長さ 32 バイトの古い形は、切りかえのたびに番号を書く (tcmalloc が、書かれることをあてにしている)。
// それより長い新しい形 (auxv の AT_RSEQ_FEATURE_SIZE と AT_RSEQ_ALIGN) は、番号が変わったときだけ書き、ひと続きの命令を見るのは
// 割り込みで入ったときだけ。時間を少しのばす頼み (CONFIG_RSEQ_SLICE_EXTENSION) はない
//
// 印 (pending) は、このスレッドを走らせる CPU だけが立てる (スケジューラが選んだとき、membarrier の割り込み、登録したとき)。
// 書くのは leave: 大きなロックを放したあと、ロックなしで。写っていないページなら、大きなロックを取って。
// たしかめは test/rseq.c (Linux 7.4 と同じ答え)
use crate::arch::trap::TrapFrame;
use crate::proc::{self, Proc};
use crate::vm::MAXVA;

const EPERM: i64 = 1;
const EFAULT: i64 = 14;
const EBUSY: i64 = 16;
const EINVAL: i64 = 22;

const UNREGISTER: i32 = 1 << 0;
const SLICE_EXT_DEFAULT_ON: i32 = 1 << 1;

/// はじめの形の長さ
const ORIG_SIZE: u32 = 32;
/// いまの項目の終わり (auxv の AT_RSEQ_FEATURE_SIZE) と、置くところのそろえかた (AT_RSEQ_ALIGN)
pub const FEATURE_SIZE: u64 = 33;
pub const ALIGN: u64 = 64;

/// struct rseq の中の場所: cpu_id_start、cpu_id、rseq_cs、flags、node_id、mm_cid
const CS: usize = 8;
const NODE: usize = 20;
const HEAD: usize = 28;

/// まだ書いていない (RSEQ_CPU_ID_UNINITIALIZED)
const NO_CPU: u32 = u32::MAX;

/// ユーザーに書いてある番号 (NUMA の node はいつも 0)
#[derive(Clone, Copy, PartialEq)]
struct Ids {
    cpu: u32,
    cid: u32,
}

/// スレッドごと。ptr が 0 なら、頼んでいない
#[derive(Clone, Copy)]
pub struct Rseq {
    ptr: usize,
    len: u32,
    sig: u32,
    /// ユーザーへ戻る前に見る
    pending: bool,
    /// いまカーネルに、割り込みかフォルトで入っているか (Linux の rseq_event の user_irq)。システムコールの番号 (Proc の sysno) では
    /// 見ない: tracer が書きかえられる
    irq: bool,
    ids: Ids,
    /// 走っているあいだ持つ mm_cid
    cid: Option<u8>,
}

impl Rseq {
    pub const NONE: Self = Self { ptr: 0, len: 0, sig: 0, pending: false, irq: false, ids: Ids { cpu: NO_CPU, cid: 0 }, cid: None };

    /// fork の子に (CLONE_VM でなければ受けつぐ)。番号は親のものが書いてあるので、同じ CPU で走れば写しのページに書かなくてよい
    pub fn forked(&self) -> Self {
        Self { pending: false, cid: None, ..*self }
    }

    // [lockless]
    fn v2(&self) -> bool {
        self.len > ORIG_SIZE
    }

    /// PTRACE_GET_RSEQ_CONFIGURATION の答え (番地、長さ、印)
    pub fn config(&self) -> (u64, u32, u32) {
        (self.ptr as u64, self.len, self.sig)
    }
}

/// ユーザーのメモリにさわれないか、中身がおかしい
enum Bad {
    Fault,
    Fatal,
}

/// ユーザーからカーネルに入った
#[inline]
pub fn entered(p: &mut Proc, irq: bool) {
    p.rseq.irq = irq;
}

/// スケジューラが p を選んだ (p.cpu で走る)
#[inline]
pub fn switch_in(p: &mut Proc) {
    if p.rseq.ptr != 0 {
        arrive(p);
    }
}

fn arrive(p: &mut Proc) {
    hold_cid(p);
    p.rseq.pending |= !p.rseq.v2() || p.rseq.irq || p.rseq.ids != now(p);
}

/// p が CPU を離れた
#[inline]
pub fn switch_out(p: &mut Proc) {
    if p.rseq.cid.is_some() {
        drop_cid(p);
    }
}

/// いちばん小さい空いた番号を (走っているスレッドの数より大きくならない)
fn hold_cid(p: &mut Proc) {
    if p.rseq.cid.is_none()
        && let Some(m) = p.mm.as_ref()
    {
        let cids = &mut m.get().cids;
        let c = cids.trailing_ones();
        *cids |= 1 << c;
        p.rseq.cid = Some(c as u8);
    }
}

fn drop_cid(p: &mut Proc) {
    if let (Some(c), Some(m)) = (p.rseq.cid.take(), p.mm.as_ref()) {
        m.get().cids &= !(1 << c);
    }
}

/// 終わるときと exec で、アドレス空間を離れる前に
pub fn reset(p: &mut Proc) {
    drop_cid(p);
    p.rseq = Rseq::NONE;
}

/// いまの番号
// [lockless]
fn now(p: &Proc) -> Ids {
    Ids { cpu: p.cpu as u32, cid: p.rseq.cid.map_or(0, |c| c as u32) }
}

/// membarrier の PRIVATE_EXPEDITED_RSEQ がこの CPU に来た: いまのスレッドのひと続きの命令を、ユーザーへ戻る前にやりなおさせる
// [lockless]
pub fn preempted() {
    if let Some(p) = proc::try_current()
        && p.rseq.ptr != 0
        && (!p.rseq.v2() || p.rseq.irq)
    {
        p.rseq.pending = true;
    }
}

/// ユーザーのメモリを読むものと書くもの
trait Access {
    fn read(&mut self, va: usize, b: &mut [u8]) -> bool;
    fn write(&mut self, va: usize, b: &[u8]) -> bool;
}

/// 大きなロックなし (写っているページだけ。まだないか、fork の写しなら、ロックなしのフォルトで作ってから)
struct Fast<'a>(&'a crate::vm::PageTable);

impl Access for Fast<'_> {
    // [lockless]
    fn read(&mut self, va: usize, b: &mut [u8]) -> bool {
        self.0.copy_in_nofault(va, b)
    }

    // [lockless]
    fn write(&mut self, va: usize, b: &[u8]) -> bool {
        self.0.copy_out_nofault(va, b) || (self.0.fast_fault(va, true, false) && self.0.copy_out_nofault(va, b))
    }
}

/// 大きなロックを持って
struct Locked<'a>(&'a mut crate::vm::PageTable);

impl Access for Locked<'_> {
    fn read(&mut self, va: usize, b: &mut [u8]) -> bool {
        self.0.copy_in(b, va).is_some()
    }

    fn write(&mut self, va: usize, b: &[u8]) -> bool {
        self.0.copy_out(va, b).is_some()
    }
}

// [lockless]
fn word(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// 番号を書き、ひと続きの命令の途中ならやりなおさせる (Linux の rseq_update_usr)
// [lockless]
fn update(p: &mut Proc, tf: &mut TrapFrame, a: &mut impl Access) -> Result<(), Bad> {
    let (at, v2, new) = (p.rseq.ptr, p.rseq.v2(), now(p));
    let mut head = [0u8; HEAD];
    if !a.read(at, &mut head) {
        return Err(Bad::Fault);
    }
    if !v2 || p.rseq.ids != new {
        // 新しい形では、読むだけのところを書きかえていれば終わらせる
        let old = p.rseq.ids;
        if v2 && (word(&head, 0) != old.cpu || word(&head, 4) != old.cpu || word(&head, NODE) != 0 || word(&head, NODE + 4) != old.cid) {
            return Err(Bad::Fatal);
        }
        let (cpu, cid) = (new.cpu.to_le_bytes(), new.cid.to_le_bytes());
        let mut ids = [0u8; 8];
        ids[..4].copy_from_slice(&cpu);
        ids[4..].copy_from_slice(&cpu);
        let mut rest = [0u8; 8];
        rest[4..].copy_from_slice(&cid);
        // 書けたものから覚える: 2 つめが書けない (あいだに、ほかのスレッドの fork がページを写しにした) と、大きなロックを取ってやりなおす。
        // 覚えていないと、自分の書いた 1 つめを「書きかえられた」と見て、何もしていないプログラムを落とす。どちらも 1 ページの中なので、
        // 書けなかったのなら何も書いていない
        if !a.write(at, &ids) {
            return Err(Bad::Fault);
        }
        p.rseq.ids.cpu = new.cpu;
        if !a.write(at + NODE, &rest) {
            return Err(Bad::Fault);
        }
        p.rseq.ids.cid = new.cid;
    }
    let cs = u64::from_le_bytes([head[CS], head[CS + 1], head[CS + 2], head[CS + 3], head[CS + 4], head[CS + 5], head[CS + 6], head[CS + 7]]);
    if cs == 0 || (v2 && !p.rseq.irq) {
        return Ok(());
    }
    restart(p, tf, a, cs)
}

/// rseq_cs が指すもの (struct rseq_cs) の中にいれば abort_ip へ。外なら rseq_cs を消すだけ (Linux の rseq_update_user_cs)
// [lockless]
fn restart(p: &mut Proc, tf: &mut TrapFrame, a: &mut impl Access, cs: u64) -> Result<(), Bad> {
    if cs >= MAXVA as u64 {
        return Err(Bad::Fatal);
    }
    // version、flags、start_ip、post_commit_offset、abort_ip
    let mut b = [0u8; 32];
    if !a.read(cs as usize, &mut b) {
        return Err(Bad::Fault);
    }
    let long = |at: usize| word(&b, at) as u64 | (word(&b, at + 4) as u64) << 32;
    let (start, len, abort) = (long(8), long(16), long(24));
    let inside = tf.pc().wrapping_sub(start) < len;
    if inside {
        // 飛ぶ先のすぐ前に、登録したときの印があること (rseq_cs を書きかえられる人に、好きなところへ飛ばさせない)
        if abort >= MAXVA as u64 || abort < 4 {
            return Err(Bad::Fatal);
        }
        let mut sig = [0u8; 4];
        if !a.read(abort as usize - 4, &mut sig) {
            return Err(Bad::Fault);
        }
        if u32::from_le_bytes(sig) != p.rseq.sig {
            return Err(Bad::Fatal);
        }
    }
    if !a.write(p.rseq.ptr + CS, &[0; 8]) {
        return Err(Bad::Fault);
    }
    if inside {
        tf.set_pc(abort);
    }
    Ok(())
}

/// ユーザーへ戻る前に (大きなロックは放してある)
#[inline]
// [lockless]
pub fn leave(p: &mut Proc, tf: &mut TrapFrame) {
    if p.rseq.pending {
        leave_now(p, tf);
    }
}

#[cold]
// [lockless]
fn leave_now(p: &mut Proc, tf: &mut TrapFrame) {
    // さわれないページを待つあいだに切りかわれば、また印がつく
    while p.rseq.pending {
        p.rseq.pending = false;
        let pt = p.pt() as *const crate::vm::PageTable;
        if update(p, tf, &mut Fast(unsafe { &*pt })).is_ok() {
            continue;
        }
        // 速い道 (カーネルの時間を数えていない) から来たのなら、ここだけ数える。中で眠ると、また選ばれたときに kern_at が立つので、
        // おろさないと、そのあとのユーザーの時間までカーネルのものになる
        let count = p.kern_at == 0;
        if count {
            proc::kernel_enter();
        }
        crate::smp::lock();
        // lockless-ok: 大きなロックを取った
        leave_locked(p, tf);
        // lockless-ok: 取ったものを放す
        crate::smp::unlock();
        crate::vm::free_deferred();
        if count {
            proc::kernel_leave();
        }
    }
}

/// 大きなロックを持って、もう 1 度。だめなら SIGSEGV
fn leave_locked(p: &mut Proc, tf: &mut TrapFrame) {
    let pt = p.pt() as *mut crate::vm::PageTable;
    if update(p, tf, &mut Locked(unsafe { &mut *pt })).is_err() {
        crate::signal::force(crate::signal::SIGSEGV, crate::signal::SigInfo::from(crate::signal::SI_KERNEL));
    } else if p.rseq.ids != now(p) {
        // 書くあいだに、ほかの CPU へ移った
        p.rseq.pending = true;
    }
    // 待つあいだに来たものは、ここで受ける
    proc::check_killed();
    crate::signal::deliver(tf, None);
}

/// ハンドラを呼ぶ前に (大きなロックを持って): ひと続きの命令の途中なら、もどる先を abort_ip に (Linux の rseq_signal_deliver)
pub fn signal(p: &mut Proc, tf: &mut TrapFrame) -> Result<(), ()> {
    if p.rseq.ptr == 0 || (p.rseq.v2() && !p.rseq.irq) {
        return Ok(());
    }
    let pt = p.pt() as *mut crate::vm::PageTable;
    let mut a = Locked(unsafe { &mut *pt });
    let mut cs = [0u8; 8];
    if !a.read(p.rseq.ptr + CS, &mut cs) {
        return Err(());
    }
    let cs = u64::from_le_bytes(cs);
    if cs != 0 {
        restart(p, tf, &mut a, cs).map_err(|_| ())?;
    }
    // 古い形は、ハンドラの前にも番号を書く
    p.rseq.pending |= !p.rseq.v2();
    Ok(())
}

/// rseq(2)
pub fn sys(ptr: usize, len: u32, flags: i32, sig: u32) -> Result<i64, i64> {
    let p = proc::current();
    // cpu_id_start、cpu_id、rseq_cs、flags、node_id、mm_cid
    let head = |start: u32| {
        let mut b = [0u8; HEAD];
        b[..4].copy_from_slice(&start.to_le_bytes());
        b[4..8].copy_from_slice(&NO_CPU.to_le_bytes());
        b
    };
    if flags & UNREGISTER != 0 {
        if flags != UNREGISTER || p.rseq.ptr == 0 || p.rseq.ptr != ptr || p.rseq.len != len {
            return Err(crate::why::inval());
        }
        if p.rseq.sig != sig {
            return Err(-EPERM);
        }
        // rseq_cs と flags はそのまま
        let b = head(0);
        if p.pt().copy_out(ptr, &b[..CS]).is_none() || p.pt().copy_out(ptr + NODE, &b[NODE..]).is_none() {
            crate::signal::force(crate::signal::SIGSEGV, crate::signal::SigInfo::from(crate::signal::SI_KERNEL));
            return Err(-EFAULT);
        }
        reset(p);
        return Ok(0);
    }
    if flags & !SLICE_EXT_DEFAULT_ON != 0 {
        return Err(crate::why::inval());
    }
    if p.rseq.ptr != 0 {
        return Err(match (p.rseq.ptr == ptr && p.rseq.len == len, p.rseq.sig == sig) {
            (false, _) => -EINVAL,
            (true, false) => -EPERM,
            (true, true) => -EBUSY,
        });
    }
    let align = if len == ORIG_SIZE { ORIG_SIZE as usize } else { ALIGN as usize };
    if len < ORIG_SIZE || (len > ORIG_SIZE && (len as u64) < FEATURE_SIZE) || ptr % align != 0 {
        return Err(crate::why::inval());
    }
    if ptr.checked_add(len as usize).is_none_or(|e| e > MAXVA) || p.pt().copy_out(ptr, &head(NO_CPU)).is_none() {
        return Err(-EFAULT);
    }
    // 番地 0 (CAP_SYS_RAWIO があれば写せる) は、書くだけで、頼んでいないのと同じ (Linux も usrptr が 0 のまま)。前は、呼ぶたびに
    // mm_cid が 1 つずつもれた
    if ptr == 0 {
        return Ok(0);
    }
    p.rseq = Rseq { ptr, len, sig, pending: true, ..Rseq::NONE };
    hold_cid(p);
    Ok(0)
}
