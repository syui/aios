// 1 命令ずつ (RFLAGS の TF と #DB) と、スレッドごとのハードウェアのブレークポイント (DR0〜DR7。Linux の arch/x86/kernel/
// hw_breakpoint.c と、ptrace.c の u_debugreg のところ)。型は aarch64 のものと同じ。4 つのスロットを、実行 (命令の前に来る) と
// 書き・読み書き (命令のあとに来る) が分けあう。
// 置けるのはユーザーの番地だけで、カーネルはユーザーのメモリをユーザーの番地では読み書きしないので、#DB はユーザーのあいだに
// 来る。1 つだけ、mov ss の #DB は次の命令のあとに来るので、それが syscall や int3 なら、カーネルの入口の 1 命令めで来る
// (trap.rs の trap_db が別のスタックで受けて、なかったことにする)
use crate::proc::Proc;
use crate::trap::TrapFrame;

pub const MAX: usize = 4;
/// NT_ARM_HW_BREAK と NT_ARM_HW_WATCH はない (x86 は PEEKUSR と POKEUSR の u_debugreg)
pub const REGSETS: bool = false;
/// si_code (TRAP_BRKPT、TRAP_TRACE、TRAP_HWBKPT)
const TRAP_BRKPT: i32 = 1;
const TRAP_TRACE: i32 = 2;
const TRAP_HWBKPT: i32 = 4;
const EINVAL: i64 = 22;
const EIO: i64 = 5;
const ENOSPC: i64 = 28;
/// perf の bp_type (HW_BREAKPOINT_W、RW、X)
const HW_W: u8 = 2;
const HW_RW: u8 = 3;
const HW_X: u8 = 4;
/// DR6 のいつも 1 のビット (反対にして、来たものを 1 に)、当たったスロット、1 命令ずつ
const DR6_RESERVED: u64 = 0xffff_0ff0;
const DR_TRAP_BITS: u64 = 0xf;
const DR_STEP: u64 = 0x4000;
/// DR7: いつも 1 のビット、ptrace が書いても見ないビット、GE
const DR7_FIXED: u64 = 0x400;
const DR7_RESERVED: u64 = 0xffff_ffff_0000_fc00;
const DR7_GE: u64 = 0x200;
/// RFLAGS の RF: 次の命令では、実行のブレークポイントを見ない
const RF: u64 = 1 << 16;

/// len と ty は DR7 の 2 ビットずつ (長さ 0 は 1 バイト、1 は 2、3 は 4、2 は 8。種類 0 は実行、1 は書き、3 は読み書き)
#[derive(Clone, Copy, Default)]
pub struct Ctrl {
    pub len: u8,
    pub ty: u8,
    pub enabled: bool,
}

impl Ctrl {
    pub fn encode(&self) -> u32 {
        (self.len as u32) << 2 | self.ty as u32
    }
}

/// perf の attr: 番地、長さ (1、2、4、8。実行は 8 だけ)、種類、無効か
#[derive(Clone, Copy)]
pub struct Attr {
    pub addr: u64,
    pub len: u8,
    pub ty: u8,
    pub disabled: bool,
}

#[derive(Clone, Copy)]
pub struct Ev {
    pub attr: Attr,
    pub addr: u64,
    pub ctrl: Ctrl,
}

/// perf のブレークポイント 1 つ (perf.rs が作る。watch と ty は aarch64 で見るもの)
#[derive(Clone, Copy)]
#[allow(dead_code)]
pub struct PerfBp {
    pub id: u64,
    pub watch: bool,
    pub ty: u8,
    pub addr: u64,
    pub ctrl: Ctrl,
    pub count: u64,
}

/// スレッドのブレークポイント: ptrace のもの (Linux の thread の ptrace_bps)、perf のもの、tracer の見る DR6 と DR7
/// (virtual_dr6 と ptrace_dr7)
#[derive(Clone, Default)]
pub struct State {
    pt: [Option<Ev>; MAX],
    pub perf: alloc::vec::Vec<PerfBp>,
    dr6: u64,
    dr7: u64,
}

/// CPU の DRn に置いたもの (Linux の bp_per_reg)
#[derive(Clone, Copy)]
enum Who {
    None,
    Ptrace(usize),
    Perf(u64),
}

/// この CPU に載っているもの: DR7 (0 なら何もない) と、DR0〜DR3 がだれのものか
struct Loaded {
    dr7: u64,
    who: [Who; MAX],
}
static LOADED: crate::cell::PerCpu<Loaded> = crate::cell::PerCpu::new([const { Loaded { dr7: 0, who: [Who::None; MAX] } }; crate::smp::MAXCPU]);

impl State {
    /// 使っているスロットの数 (無効なものも。x86 では、実行と読み書きが同じ 4 つを分けあう)
    pub fn used(&self, _watch: bool) -> usize {
        self.pt.iter().flatten().count() + self.perf.len()
    }

    /// ptrace のスロット (aarch64 の NT_ARM_HW_* から。x86 では呼ばれない: REGSETS)
    pub fn pt(&self, _watch: bool) -> &[Option<Ev>; MAX] {
        &self.pt
    }

    pub fn pt_mut(&mut self, _watch: bool) -> &mut [Option<Ev>; MAX] {
        &mut self.pt
    }

    /// ptrace のスロット n (なければ attr で作る: Linux の ptrace_register_breakpoint)。スロットがなければ ENOSPC
    fn set(&mut self, n: usize, attr: Attr) -> Result<(), i64> {
        if self.pt[n].is_none() && self.used(true) >= MAX {
            return Err(-ENOSPC);
        }
        let (addr, ctrl) = parse(&attr)?;
        self.pt[n] = Some(Ev { attr, addr, ctrl });
        Ok(())
    }

    /// DR7 から (ptrace_write_dr7): スロットごとに、有効か、長さ、種類。まちがいがあれば前のものに戻す
    fn write_dr7(&mut self, v: u64) -> Result<(), i64> {
        let v = v & !DR7_RESERVED;
        let old = self.pt;
        for n in 0..MAX {
            let disabled = v >> (n * 2) & 3 == 0;
            let addr = match &self.pt[n] {
                Some(e) => e.attr.addr,
                None if disabled => continue,
                None => 0,
            };
            // arch_bp_generic_fields: 実行は長さの 0 だけ、入出力 (2) はない
            let info = v >> (16 + n * 4);
            let len = [1, 2, 8, 4][(info >> 2 & 3) as usize];
            let set = match info & 3 {
                0 if len == 1 => Ok((8, HW_X)),
                1 => Ok((len, HW_W)),
                3 => Ok((len, HW_RW)),
                _ => Err(-EINVAL),
            };
            if let Err(e) = set.and_then(|(len, ty)| self.set(n, Attr { addr, len, ty, disabled })) {
                self.pt = old;
                return Err(e);
            }
        }
        Ok(())
    }
}

/// attr から CPU の値に (Linux の hw_breakpoint_arch_parse): 種類は書き・読み書き・実行だけ (読みだけはない)、長さは 1、2、4、8
/// (実行は 8 = sizeof(long) と書く)、番地は長さにそろったユーザーの番地だけ。ちがえば EINVAL
pub fn parse(a: &Attr) -> Result<(u64, Ctrl), i64> {
    let (len, ty) = match (a.ty, a.len) {
        (HW_X, 8) => (0, 0),
        (HW_W | HW_RW, 1 | 2 | 4 | 8) => ([0, 0, 1, 0, 3, 0, 0, 0, 2][a.len as usize], if a.ty == HW_W { 1 } else { 3 }),
        _ => return Err(-EINVAL),
    };
    let bytes = if ty == 0 { 1 } else { a.len as u64 };
    if a.addr & (bytes - 1) != 0 || a.addr >= super::paging::MAXVA as u64 || a.addr + bytes > super::paging::MAXVA as u64 {
        return Err(-EINVAL);
    }
    Ok((a.addr, Ctrl { len, ty, enabled: !a.disabled }))
}

/// tracer の読む DRn (Linux の ptrace_get_debugreg)
pub fn debugreg(t: &Proc, n: usize) -> u64 {
    let st = t.hwdbg.as_deref();
    match n {
        0..MAX => st.and_then(|s| s.pt[n]).map_or(0, |e| e.addr),
        6 => st.map_or(0, |s| s.dr6) ^ DR6_RESERVED,
        7 => st.map_or(0, |s| s.dr7),
        _ => 0,
    }
}

/// tracer の書く DRn (ptrace_set_debugreg)。DR4 と DR5 はない (EIO)。番地だけ書いたスロットは、1 バイトの書きで無効
pub fn set_debugreg(t: &mut Proc, n: usize, v: u64) -> Result<(), i64> {
    let st = t.hwdbg.get_or_insert_with(Default::default);
    match n {
        0..MAX => {
            let attr = st.pt[n].map_or(Attr { addr: v, len: 1, ty: HW_W, disabled: true }, |e| Attr { addr: v, ..e.attr });
            st.set(n, attr)
        }
        6 => {
            st.dr6 = v ^ DR6_RESERVED;
            Ok(())
        }
        7 => {
            st.write_dr7(v)?;
            st.dr7 = v;
            Ok(())
        }
        _ => Err(-EIO),
    }
}

/// exec: ptrace のものは消える (Linux の flush_ptrace_hw_breakpoint)。perf のものは残る
pub fn flush_ptrace(p: &mut Proc) {
    if let Some(st) = p.hwdbg.as_mut() {
        st.pt = Default::default();
        (st.dr6, st.dr7) = (0, 0);
        if st.perf.is_empty() {
            p.hwdbg = None;
        }
        switch_in(p);
    }
}

pub fn slots(_watch: bool) -> usize {
    MAX
}

/// デバッグの版 (aarch64 の NT_ARM_HW_* だけが見せる)
pub fn arch() -> u32 {
    0
}

fn write_dr7(v: u64) {
    unsafe { core::arch::asm!("mov dr7, {}", in(reg) v | DR7_FIXED, options(nostack, preserves_flags)) };
}

/// CPU ごとに起動で (Linux の initialize_debug_regs): ファームウェアの残したものを消す
pub fn init_cpu() {
    write_dr7(0);
    unsafe { core::arch::asm!("mov dr6, {}", in(reg) DR6_RESERVED, options(nostack, preserves_flags)) };
}

/// #DB の理由 (来たものが 1)。読んだら DR6 をはじめの値に (Linux の debug_read_reset_dr6)
pub fn take_dr6() -> u64 {
    let v: u64;
    unsafe {
        core::arch::asm!("mov {}, dr6", out(reg) v, options(nostack, preserves_flags));
        core::arch::asm!("mov dr6, {}", in(reg) DR6_RESERVED, options(nostack, preserves_flags));
    }
    v ^ DR6_RESERVED
}

/// 切りかえで走らせる前に: 有効なブレークポイントを前から DR0〜DR3 に。なにもないスレッドが続くあいだは見るだけ
/// (1 命令ずつの TF は、そのプロセスの TrapFrame にある)
pub fn switch_in(p: &Proc) {
    let l = LOADED.get();
    let mut n = 0;
    let mut dr7 = 0;
    if let Some(st) = p.hwdbg.as_deref() {
        let pt = st.pt.iter().enumerate().filter_map(|(i, e)| e.map(|e| (Who::Ptrace(i), e.addr, e.ctrl)));
        let perf = st.perf.iter().map(|b| (Who::Perf(b.id), b.addr, b.ctrl));
        for (who, addr, ctrl) in pt.chain(perf).filter(|(_, _, c)| c.enabled).take(MAX) {
            // 前のものの DR7 のまま、番地だけ新しくしない
            if core::mem::take(&mut l.dr7) != 0 {
                write_dr7(0);
            }
            unsafe {
                match n {
                    0 => core::arch::asm!("mov dr0, {}", in(reg) addr, options(nostack, preserves_flags)),
                    1 => core::arch::asm!("mov dr1, {}", in(reg) addr, options(nostack, preserves_flags)),
                    2 => core::arch::asm!("mov dr2, {}", in(reg) addr, options(nostack, preserves_flags)),
                    _ => core::arch::asm!("mov dr3, {}", in(reg) addr, options(nostack, preserves_flags)),
                }
            }
            l.who[n] = who;
            dr7 |= DR7_GE | 2 << (n * 2) | (ctrl.encode() as u64) << (16 + n * 4);
            n += 1;
        }
    }
    l.who[n..].fill(Who::None);
    if dr7 != l.dr7 {
        write_dr7(dr7);
        l.dr7 = dr7;
    }
}

/// システムコールをやりなおすとき: TF は TrapFrame に残っているので、なにもない
pub fn rewind(_p: &Proc, _tf: &mut TrapFrame) {}

/// ユーザーからの #DB (Linux の exc_debug_user と hw_breakpoint_handler)。dr6 は take_dr6 のもの: SIGTRAP の (si_code、si_addr)。
/// perf のものだけなら数えて None
pub fn exception(tf: &mut TrapFrame, dr6: u64) -> Option<(i32, u64)> {
    let p = crate::proc::current();
    // 理由がなければ int1 (icebp) の命令
    let icebp = dr6 == 0;
    let step = dr6 & DR_STEP;
    let mut left = dr6;
    let mut hits: [Option<(u64, u64)>; MAX] = [None; MAX];
    let mut seen = step;
    let st = p.hwdbg.get_or_insert_with(Default::default);
    if dr6 & DR_TRAP_BITS != 0 {
        let who = LOADED.get().who;
        for n in (0..MAX).filter(|n| dr6 >> n & 1 != 0) {
            // 有効でないスロットの番地に合っても、ビットは立つ
            let ty = match who[n] {
                Who::None => None,
                Who::Ptrace(i) => st.pt[i].map(|e| e.ctrl.ty),
                Who::Perf(id) => st.perf.iter().find(|b| b.id == id).map(|b| b.ctrl.ty),
            };
            let Some(ty) = ty else { continue };
            // 実行のもの (命令の前) と 1 命令ずつ (命令のあと) がいっしょなら、実行のものは次にまた来る
            if ty == 0 && step != 0 {
                continue;
            }
            left &= !(1 << n);
            match who[n] {
                Who::Ptrace(i) => seen |= 1 << i,
                Who::Perf(id) => {
                    if let Some(b) = st.perf.iter_mut().find(|b| b.id == id) {
                        b.count += 1;
                        hits[n] = Some((id, b.addr));
                    }
                }
                Who::None => {}
            }
            // 同じ命令から戻っても、また止まらないように
            if ty == 0 {
                tf.rflags |= RF;
            }
        }
    }
    st.dr6 = seen;
    if hits.iter().any(Option::is_some)
        && let Some(h) = crate::proc::perf()
    {
        for (id, addr) in hits.into_iter().flatten() {
            h.bp_hit(id, tf, addr);
        }
    }
    // 当たっただけで、ptrace のものでも 1 命令ずつでもなければ、おしまい
    if dr6 & DR_TRAP_BITS != 0 && seen & DR_TRAP_BITS == 0 && dr6 & !DR_TRAP_BITS == 0 {
        return None;
    }
    let why = left | seen;
    let code = if why & DR_STEP != 0 {
        TRAP_TRACE
    } else if why & DR_TRAP_BITS != 0 {
        TRAP_HWBKPT
    } else if icebp {
        TRAP_BRKPT
    } else {
        return None;
    };
    Some((code, tf.rip))
}
