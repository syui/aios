// ユーザーからカーネルに入ったところ (と、カーネルの中の割り込み): システムコール、ページのフォルト、割り込み、ほかの例外の、
// CPU の種類によらない流れ。入口のアセンブリと、何が来たかを読むのは arch の trap.rs
use crate::trap::{self, TrapFrame};
use crate::vm::FaultErr;
use crate::{irq, proc, signal, syscall, timer};
use core::sync::atomic::Ordering;

/// 何が来たか (arch の trap.rs が読む)
#[derive(Clone, Copy)]
pub enum Event {
    Syscall,
    /// 表にないか、許されていないページに触れた (ユーザーから)
    Fault { addr: u64, write: bool, exec: bool },
    Irq { user: bool },
    /// ほかの例外 (ユーザーから。trap::exception が info から読む)
    Other,
}

/// 大きなロックを取ってから処理し、戻る前に放す (smp.rs)。info は arch の trap.rs のもの (例外の理由)
#[inline(always)]
pub fn enter(tf: &mut TrapFrame, ev: Event, info: u64) {
    let from_user = !matches!(ev, Event::Irq { user: false });
    // いま入っているシステムコールの番号 (ほかの入り方は -1: Linux の regs->syscallno。/proc/PID/syscall)
    if from_user {
        proc::current().sysno = if let Event::Syscall = ev { tf.sysno() as i32 as i64 } else { -1 };
    } else {
        // カーネルが割り込みを受けるところ (proc::open_air) では、1 つ受けたら先へ進む: つぎつぎに来ても、そこから出られる
        // (のこりは、つぎに開けたときか、ユーザーへ戻ったときに)
        tf.mask_irqs();
    }
    // 自分のことを読むだけのシステムコールと、自分だけの無名の領域のページフォルトはロックなしで (smp.rs)。
    // コンソールの送信の割り込み (輪から次の文字を出すだけ) も
    let mut claimed = 0;
    match ev {
        Event::Syscall => {
            let (nr, a0) = (tf.sysno(), tf.arg(0));
            let mut done = syscall::fast(tf);
            // キャッシュにないブロックだけでやめたのなら、読んでから速い道をやりなおす (Linux は、ディレクトリのロックだけを
            // 持って眠る)。前はふつうの道が、大きなロックの中で、1 ブロック読むたびにパスを頭からたどりなおしていた
            for _ in 0..FAST_FETCHES {
                if done || !proc::fast_want_take().is_some_and(|want| fast_fetch(want, nr, a0)) {
                    break;
                }
                done = syscall::fast(tf);
            }
            // 速い道の中で頼んだ「起こす」(smp::defer_wake)。ふつうの道へ行くときも、並ぶまえに
            crate::smp::wake_deferred();
            if done {
                crate::smp::fs_check_released();
                events_due_fast(|| crate::smp::Cause::sys(nr, a0));
                if crate::vfs::throttle_due() {
                    throttled(tf, nr, a0);
                }
                // 読むのを待つあいだに切りかわった
                crate::rseq::leave(proc::current(), tf);
                return;
            }
        }
        // perf のサンプリングがあれば、フォルトは大きなロックの道で (perf に知らせる)
        Event::Fault { addr, write, exec } if proc::PERF_SAMPLING.load(Ordering::Relaxed) == 0 => {
            if proc::current().pt().fast_fault(addr as usize, write, exec) {
                let p = proc::current();
                p.pgfault += 1;
                p.min_flt += 1;
                if p.memcg != 0 {
                    crate::memcg::vm_event(p.memcg, crate::memcg::V_PGFAULT, 1);
                }
                proc::cpu_sw(0);
                proc::cpu_sw(1);
                crate::smp::FAST_FAULTS.fetch_add(1, Ordering::Relaxed);
                crate::smp::FAULTS.fetch_add(1, Ordering::Relaxed);
                events_due_fast(|| crate::smp::Cause::Fault);
                return;
            }
        }
        Event::Irq { .. } => {
            let raw = irq::claim();
            irq::count(raw);
            // membarrier の頼み (大きなロックを待つ前に答える)
            crate::membarrier::serve();
            if irq::id(raw) == crate::uart::irq() && crate::uart::intr_fast() {
                irq::complete(raw);
                // membarrier の頼みも来ていた
                if from_user {
                    crate::rseq::leave(proc::current(), tf);
                }
                return;
            }
            claimed = raw;
        }
        _ => {}
    }
    // ここからカーネルの時間 (proc の sys_ns)。速い道は上でもどっている
    if from_user {
        proc::kernel_enter();
    }
    let t0 = crate::smp::lock();
    // ロックを持っていた時間を、原因ごとに数える (/proc/bkl)。システムコールの番号と引数は、答えを書く前に。
    // 時計を読むのは、測る回 (smp::SAMPLE のくじ) の取ったときと終わりの 2 回だけ (取った時刻と放す時刻にも使う)
    let cause = match ev {
        Event::Syscall => crate::smp::Cause::sys(tf.sysno(), tf.arg(0)),
        Event::Irq { .. } => crate::smp::Cause::Irq,
        _ => crate::smp::Cause::Fault,
    };
    crate::smp::seg_begin(&cause, t0);
    // v1 の memory のしきい値をこえた入れものがあれば、eventfd に知らせる (ユーザーから入ったときだけ: カーネルの
    // 中の割り込みでは、割りこまれたところが知らせの表を触っているかもしれない)
    if from_user {
        crate::memcg::events_due();
    }
    let sw = crate::smp::SWITCHES.load(Ordering::Relaxed);
    if from_user && !matches!(ev, Event::Syscall) {
        crate::futex::fixup_unlock(tf);
    }
    match ev {
        Event::Irq { user } => interrupt(tf, claimed, user),
        _ => {
            // ロックなしの munmap が外したファイルの写しの Rc を捨てる (割り込みではなく、プロセスの中で)
            crate::vm::drop_unmapped();
            // 空きが少なければ、使っていないページをスワップへ
            crate::vm::balance();
            match ev {
                Event::Syscall => system_call(tf),
                Event::Fault { addr, write, exec } => {
                    if let Some(s) = fault(tf, addr, write, exec) {
                        exception(tf, info, s);
                    }
                }
                _ => {
                    if let Some(s) = trap::exception(tf, info) {
                        exception(tf, info, s);
                    }
                }
            }
            if !matches!(ev, Event::Syscall) {
                // 起こしたものにゆずる (システムコールは system_call の、割り込みは interrupt のおしまいで)
                if proc::take_resched() {
                    proc::yield_now();
                }
                proc::check_killed();
                signal::deliver(tf, None);
            }
        }
    }
    crate::proc::drop_prefork();
    crate::smp::fs_check_released();
    let slept = crate::smp::SWITCHES.load(Ordering::Relaxed) != sw;
    let t1 = crate::smp::timed_now();
    crate::smp::account(cause, t1.saturating_sub(t0), slept, t1);
    crate::smp::unlock_at(t1);
    crate::vm::free_deferred();
    if from_user {
        crate::rseq::leave(proc::current(), tf);
        proc::kernel_leave();
    }
}

/// 1 つのシステムコールで、速い道のために読む回数の上限 (深いパスで、段ごとにディレクトリと inode のブロックを 1 つずつ)
const FAST_FETCHES: usize = 128;

/// 速い道がほしがったブロックを、大きなロックを取って読む (眠って待つあいだは放している)。読めたら true
fn fast_fetch(want: (u64, u64), nr: u64, a0: u64) -> bool {
    crate::smp::wake_deferred();
    proc::kernel_enter();
    let cause = crate::smp::Cause::sys(nr, a0);
    let t0 = crate::smp::lock();
    crate::smp::seg_begin(&cause, t0);
    let sw = crate::smp::SWITCHES.load(Ordering::Relaxed);
    let ok = proc::fast_fetch(want);
    crate::smp::fs_check_released();
    let slept = crate::smp::SWITCHES.load(Ordering::Relaxed) != sw;
    let t1 = crate::smp::timed_now();
    crate::smp::account(cause, t1.saturating_sub(t0), slept, t1);
    crate::smp::unlock_at(t1);
    crate::vm::free_deferred();
    proc::kernel_leave();
    ok
}

/// 速い道で、書き出しが追いつかないほど書いた (vfs::throttle_fast): 大きなロックを取って、眠って待つ
#[cold]
fn throttled(tf: &mut TrapFrame, nr: u64, a0: u64) {
    proc::kernel_enter();
    let cause = crate::smp::Cause::sys(nr, a0);
    let t0 = crate::smp::lock();
    crate::smp::seg_begin(&cause, t0);
    let sw = crate::smp::SWITCHES.load(Ordering::Relaxed);
    crate::vfs::balance_dirty();
    proc::check_killed();
    signal::deliver(tf, None);
    crate::smp::fs_check_released();
    let slept = crate::smp::SWITCHES.load(Ordering::Relaxed) != sw;
    let t1 = crate::smp::timed_now();
    crate::smp::account(cause, t1.saturating_sub(t0), slept, t1);
    crate::smp::unlock_at(t1);
    crate::vm::free_deferred();
    proc::kernel_leave();
}

/// ロックなしの道 (速いフォルトとシステムコール) で charge したページが、v1 の memory のしきい値を見る印をつけたら、
/// ユーザーへ戻る前に大きなロックを取って知らせる (Linux は charge のその場で見る。次に大きなロックの道へ入るまで待つと、
/// そのあいだにロックなしで外したページの数で見てしまう)
#[inline]
fn events_due_fast(cause: impl FnOnce() -> crate::smp::Cause) {
    if !crate::memcg::due() {
        return;
    }
    let cause = cause();
    let t0 = crate::smp::lock();
    crate::smp::seg_begin(&cause, t0);
    crate::memcg::events_due();
    let t1 = crate::smp::timed_now();
    crate::smp::account(cause, t1.saturating_sub(t0), false, t1);
    crate::smp::unlock_at(t1);
}

/// 大きなロックの道のシステムコール
fn system_call(tf: &mut TrapFrame) {
    // PTRACE_SYSCALL: 入口と出口で止まる。入口で tracer が番号を変えたら (Proc の sysno: Linux の regs->syscallno と orig_ax) それを、
    // -1 なら呼ばずに (戻り値はそのまま)。PTRACE_SYSEMU: 入口で止まり、呼ばない (User-mode Linux や gVisor が、かわりに答える)
    let p = proc::current();
    p.orig_x0 = tf.arg(0);
    // PR_SET_SYSCALL_USER_DISPATCH: ほかのどれよりも先に (番号も引数も、Linux のものとはかぎらない)。横取りしたら、出口でも見せない
    if p.has_cred_work(proc::CRED_SUD) && crate::sud::dispatch(p, tf) {
        proc::check_killed();
        signal::deliver(tf, None);
        return;
    }
    let (traced, emu) = (p.pt_syscall, p.pt_sysemu);
    if traced || emu {
        signal::ptrace_syscall(tf, true);
    }
    let intr = if emu || traced && proc::current().sysno == -1 { None } else { syscall::dispatch(tf) };
    // fork と exec の知らせ (PTRACE_O_TRACEFORK ほか)
    if let Some((ev, msg)) = proc::current().pt_event.take() {
        signal::ptrace_event(ev, msg);
    }
    // 1 命令ずつのときは、出口の止まりのかわりに疑似のステップ (Linux の report_single_step と
    // user_single_step_report: システムコールの命令で 1 命令の印は消えるので、次の SINGLESTEP は走る前に止まる)。
    // SYSEMU_SINGLESTEP なら知らせない (次の命令で止まる)
    let p = proc::current();
    if p.pt_step && !p.pt_sysemu {
        let (code, addr) = crate::arch::regs::step_report(tf);
        signal::force(signal::SIGTRAP, signal::SigInfo { code, addr, ..signal::SigInfo::ZERO });
    } else if p.pt_syscall {
        signal::ptrace_syscall(tf, false);
    }
    pay();
    // 起こしたものにゆずる (自分で起こしたとき)
    if proc::take_resched() {
        proc::yield_now();
    }
    proc::check_killed();
    signal::deliver(tf, intr);
}

/// ユーザーへ戻る前に、使いすぎた人を待たせる (システムコールからも、フォルトからも: 写したところに書くだけのプログラムにも効く)。
/// 1 回の呼び出しがたくさん使うなら、とちゅうでも (proc::give_way)
fn pay() {
    // 書き出しが追いつかないほど書いた: 待つ
    crate::vfs::balance_dirty();
    // cgroup の memory.high をこえた: 回収して待つ (Linux の mem_cgroup_handle_over_high)
    if proc::current().memcg_high != 0 {
        crate::memcg::handle_high();
    }
    // cgroup の io.max をこえて読み書きした: 出せる時刻まで待つ (Linux の blk-throttle)
    if proc::current().io_until != 0 {
        crate::blkcg::wait();
    }
}

/// フォルトがディスクから読むなら、先に、眠って待って読んでおく (大きなロックを放して。Linux の filemap_fault が mmap_lock を
/// 放して待ち、やりなおすのと同じ)。フォルトの中はページ表を変えている途中なので眠れず、読みおわるまで大きなロックを持ったまま
/// になる: USB メモリの 1 回の読みが 200 ms かかって、そのあいだどの CPU もカーネルに入れず、音が途切れた。
/// スワップへ追い出したページも、同じに。
/// 読めなくても、書かれてやりなおしになっても (読んだものはキャッシュに入っているので、たいてい次で終わる)、あとは
/// フォルトが自分で読む
/// 答えは、メモリになくて読んだか (Linux の VM_FAULT_MAJOR)
fn fault_wait(addr: usize) -> bool {
    if let Some(slot) = proc::current().pt().fault_swaps(addr) {
        crate::vm::swap_load(slot);
        return true;
    }
    for n in 0..16 {
        let Some((ino, foff, ra)) = proc::current().pt().fault_reads(addr) else { return n > 0 };
        match proc::io_sleepable(|| ino.page_frame(foff, false, &ra)) {
            Ok(Some(p)) => crate::kalloc::put(p),
            Err(e) if e == -crate::vfs::ERETRY => continue,
            Err(e) if e == -crate::vfs::ENODEV => ino.ready(crate::vfs::Soon::Read(foff, ra)),
            _ => {}
        }
        break;
    }
    true
}

/// ページがまだない / 共有している (コピーオンライト): 用意して、同じ命令からやりなおす。だめならシグナル
/// (番号、si_code、番地)
fn fault(tf: &mut TrapFrame, addr: u64, write: bool, exec: bool) -> Option<(i32, i32, u64)> {
    crate::smp::FAULTS.fetch_add(1, Ordering::Relaxed);
    proc::current().pgfault += 1;
    if proc::current().memcg != 0 {
        crate::memcg::vm_event(proc::current().memcg, crate::memcg::V_PGFAULT, 1);
    }
    proc::cpu_sw(0);
    let sampling = proc::PERF_SAMPLING.load(Ordering::Relaxed) != 0;
    if sampling && let Some(h) = proc::perf() {
        h.sw_event(2, tf, addr);
    }
    // フォルトの中では、書き出しを待てない: カーネルの使うぶん (水位の min) は、先に空けておく
    if crate::kalloc::below_min() {
        crate::vm::free_room(0);
    }
    let major = fault_wait(addr as usize);
    if major {
        crate::smp::MAJFAULTS.fetch_add(1, Ordering::Relaxed);
        if proc::current().memcg != 0 {
            crate::memcg::vm_event(proc::current().memcg, crate::memcg::V_PGMAJFAULT, 1);
        }
    }
    let mut r = proc::current().pt().fault(addr as usize, write, exec);
    // 足りなければ自分のページも回収して (スワップへも。追い出している途中のものがあれば、それを待って)、空くあいだは何度でも
    // (Linux の should_reclaim_retry。足りているのに NoMem なら、読めなかったのなど: 回収しても同じ)
    while matches!(r, Err(FaultErr::NoMem)) && crate::kalloc::below_min() && (crate::vm::swap_wait() || crate::vm::reclaim(crate::vm::RECLAIM_BATCH, 0) > 0) {
        r = proc::current().pt().fault(addr as usize, write, exec);
    }
    // それでもなければ、いちばん大きいものを殺して空ける (oom::on_fault)。殺したのが自分でなければ、
    // それが終わるのを少し待って、同じ命令からやりなおす (init も殺さずに待つ)
    if matches!(r, Err(FaultErr::NoMem)) && crate::oom::on_fault() {
        return None;
    }
    match r {
        Ok(()) => {
            let p = proc::current();
            *(if major { &mut p.maj_flt } else { &mut p.min_flt }) += 1;
            pay();
            proc::cpu_sw(1);
            if sampling && let Some(h) = proc::perf() {
                h.sw_event(if major { 6 } else { 5 }, tf, addr);
            }
            None
        }
        // cgroup の memory.max で空けられなかった: 殺されたならシグナルの道で終わる。でなければ少し待って
        // 同じ命令から (Linux の pagefault_out_of_memory: memcg の OOM はフォルトをやりなおす)
        Err(FaultErr::Killed) => {
            if !proc::current().killed && !signal::fatal_pending(proc::current()) {
                let _ = proc::sleep_until(0, timer::ticks_after(10_000_000));
            }
            None
        }
        Err(FaultErr::NoMem) => {
            println!("pid {}: out of memory at {:#x}", proc::current().pid, addr);
            Some((signal::SIGKILL, 0, addr))
        }
        Err(FaultErr::Access) => Some((signal::SIGSEGV, signal::SEGV_ACCERR, addr)),
        // 写したファイルの終わりより先 (BUS_ADRERR)
        Err(FaultErr::Bus) => Some((signal::SIGBUS, 2, addr)),
        Err(_) => Some((signal::SIGSEGV, signal::SEGV_MAPERR, addr)),
    }
}

/// 例外をシグナルにして、今のスレッドに必ず届ける
fn exception(tf: &mut TrapFrame, info: u64, (sig, code, addr): (i32, i32, u64)) {
    trap::note_exception(proc::current(), tf, info, addr);
    // SIGILL を自分で受けるもの (OpenSSL が CPU の命令を試すときなど) は、ふつうのことなので書かない
    if sig == signal::SIGILL && signal::action(proc::current(), sig).handler == signal::SIG_DFL {
        // 何の命令で止まったか (調べもの用)
        let mut w = [0u8; 4];
        let insn = proc::current().pt().copy_in(&mut w, tf.pc() as usize).map(|_| u32::from_le_bytes(w));
        let p = proc::current();
        println!("pid {} ({}): SIGILL info {:#x} pc {:#x} insn {:x?}", p.pid, p.comm(), info, tf.pc(), insn);
    }
    signal::force(sig, signal::SigInfo { code, addr, ..signal::SigInfo::ZERO });
}

/// 割り込み raw (claim したもの)。user はユーザーから入ったか
fn interrupt(tf: &mut TrapFrame, raw: u32, user: bool) {
    let nobody = crate::heap::as_tag(0);
    let id = irq::id(raw);
    crate::debug::trace_irq(id);
    // tick (perf の期限だけで鳴ったものでない)
    let mut real_tick = false;
    let mut pmu = false;
    match id {
        timer::IRQ => {
            real_tick = timer::tick();
            // 精しい期限 (timerfd、POSIX タイマー、itimer) と眠り (nanosleep など): tick でも期限だけのものでも
            timer::hr_run();
        }
        // CPU の PMU のあふれ (PPI: pmu.rs が番号を置く)
        id if id != 0 && id == proc::PMU_IRQ.load(Ordering::Relaxed) => pmu = true,
        // ほかの CPU から: ユーザーへ戻る前に、殺されたか、シグナルが来たかを見るだけ
        irq::IPI => {}
        id if id == crate::uart::irq() => crate::uart::intr(),
        irq::SPURIOUS => return,
        // 装置のもの (net、input、sound、virtio-blk ...: それぞれが起こすときに irqact::request で置いた)
        id if crate::irqact::handle(id) => {}
        _ => println!("irq: unexpected {}", id),
    }
    drop(nobody);
    irq::complete(raw);
    if pmu && let Some(h) = proc::perf() {
        h.pmu_irq(tf, user);
    }
    if !user {
        return;
    }
    // perf の task-clock / cpu-clock のサンプル (ユーザーで鳴ったタイマ: Linux の perf_swevent_hrtimer)
    // と、カウンタが足りない PMU のものを回す (multiplex)
    if id == timer::IRQ && (proc::PERF_SAMPLING.load(Ordering::Relaxed) != 0 || proc::PERF_HW.load(Ordering::Relaxed) != 0) {
        if let Some(h) = proc::perf() {
            h.tick(tf, real_tick);
        }
    }
    // ユーザーで走っていて、タイムスライスを使いきったなら順番をゆずる。起こされたものにゆずる印がついていても
    // (ほかの CPU からの IPI か、この CPU の割り込みで起こした)
    if (real_tick && proc::slice_expired()) | proc::take_resched() {
        proc::yield_now();
    }
    proc::check_killed();
    signal::deliver(tf, None);
}
