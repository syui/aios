// 例外ベクタ (VBAR_EL1) とトラップ処理
use crate::entry::Event;
use crate::{proc, signal};

#[repr(C)]
pub struct TrapFrame {
    pub x: [u64; 31],
    pub elr: u64,
    pub spsr: u64,
    pub sp_el0: u64,
}

impl TrapFrame {
    pub const fn zeroed() -> Self {
        Self { x: [0; 31], elr: 0, spsr: 0, sp_el0: 0 }
    }

    /// exec のあと: ほかのレジスタは 0 で、entry からユーザーで走る (EL0t、割り込み許可)
    pub fn start_user(&mut self, entry: u64, sp: u64) {
        *self = Self::zeroed();
        self.elr = entry;
        self.sp_el0 = sp;
    }

    /// もどったら、割り込みを止めたままにする
    pub fn mask_irqs(&mut self) {
        self.spsr |= 1 << 7;
    }

    /// システムコールの番号 (x8)
    #[inline(always)]
    // [lockless]
    pub fn sysno(&self) -> u64 {
        self.x[8]
    }

    /// システムコールの i 番めの引数 (x0〜x5)
    #[inline(always)]
    pub fn arg(&self, i: usize) -> u64 {
        self.x[i]
    }

    /// システムコールの 6 つの引数
    #[inline(always)]
    // [lockless]
    pub fn args(&self) -> [u64; 6] {
        [self.x[0], self.x[1], self.x[2], self.x[3], self.x[4], self.x[5]]
    }

    /// 引数を変える (ptrace の SET_SYSCALL_INFO)
    pub fn set_args(&mut self, a: [u64; 6]) {
        self.x[..6].copy_from_slice(&a);
    }

    /// システムコールの戻り値 (x0)
    #[inline(always)]
    pub fn ret(&self) -> u64 {
        self.x[0]
    }

    #[inline(always)]
    // [lockless]
    pub fn set_ret(&mut self, v: u64) {
        self.x[0] = v;
    }

    /// 番号と 1 つめの引数を置く (lockstat.rs の bench)
    #[inline(always)]
    pub fn set_syscall(&mut self, nr: u64, a0: u64) {
        self.x[8] = nr;
        self.x[0] = a0;
    }

    /// 割りこまれたシステムコールを、はじめの引数でもう一度 (svc の命令へ戻る。x0 は戻り値で上書きされているので orig)
    pub fn restart_syscall(&mut self, orig: u64) {
        self.elr -= 4;
        self.x[0] = orig;
    }

    /// ユーザーの pc
    #[inline(always)]
    // [lockless]
    pub fn pc(&self) -> u64 {
        self.elr
    }

    #[inline(always)]
    // [lockless]
    pub fn set_pc(&mut self, v: u64) {
        self.elr = v;
    }

    /// ユーザーの sp
    #[inline(always)]
    pub fn sp(&self) -> u64 {
        self.sp_el0
    }

    #[inline(always)]
    pub fn set_sp(&mut self, v: u64) {
        self.sp_el0 = v;
    }

    /// フレームポインタ (x29)。[fp] = 前の fp、[fp + 8] = 戻り先
    pub fn fp(&self) -> u64 {
        self.x[29]
    }

    /// 戻り先のレジスタ (x30)
    pub fn lr(&self) -> Option<u64> {
        Some(self.x[30])
    }
}

// ベクタは 5 とおり (cpuvuln.rs が起動のときに選ぶ: Linux の __bp_harden_el1_vectors と同じく、ユーザー (EL0) から
// 入るところにだけ Spectre-BHB の手当てを、最初の間接分岐より前に): 手当てなし、分岐の履歴を消すループ (回数は
// cpuvuln::BHB_K)、CLRBHB の命令、ファームウェアの SMCCC_ARCH_WORKAROUND_3 (hvc / smc)。x0 と x1 は先に置いてあるので
// 使ってよい。ファームウェアは x0〜x3 を変えるので、x2 と x3 も置いてから呼び、あとでもどす
core::arch::global_asm!(
    r#"
.macro VENTRY kind
    .balign 0x80
    sub     sp, sp, #272
    stp     x0, x1, [sp, #0]
    mov     x1, #\kind
    b       trap_common
.endm

// EL1 (SP_EL1) から入るところ: カーネルのスタックのあふれ (Linux の VMAP_STACK の kernel_ventry): 置く前に、sp の
// 14 ビットめを見る (memlayout::KSTACK_VA: 写したスタックの中なら 0、下のガードなら 1)。レジスタをこわさずに見る
// (sp に x0 を足しておき、x0 = sp をつくり、もどす)。1 なら x0 を sp_el0 に置いて (EL1 のあいだ sp_el0 は使っておらず、
// trap_common が置いて trap_ret がもどす)、sp が写したスタックの L1 の中かを見る。CPU ごとのスタック (起動とスケジューラ)
// はそこになく、14 ビットめが 1 でもあふれではない
.macro VENTRY_EL1 kind
    .balign 0x80
    sub     sp, sp, #272
    add     sp, sp, x0
    sub     x0, sp, x0
    tbnz    x0, #14, 1f
    sub     x0, sp, x0
    sub     sp, sp, x0
2:
    stp     x0, x1, [sp, #0]
    mov     x1, #\kind
    b       trap_common
1:
    sub     x0, sp, x0
    sub     sp, sp, x0
    msr     sp_el0, x0
    mov     x0, sp
    ubfx    x0, x0, #30, #9
    cmp     x0, #{kstack_l1}
    mrs     x0, sp_el0
    b.ne    2b
    b       kstack_overflow
.endm

.macro VENTRY_BHB kind, how
    .balign 0x80
    sub     sp, sp, #272
    stp     x0, x1, [sp, #0]
    .if \how == 1
    adrp    x0, {bhb_k}
    ldr     w0, [x0, :lo12:{bhb_k}]
1:
    b       . + 4
    subs    w0, w0, #1
    b.ne    1b
    dsb     nsh
    isb
    .elseif \how == 2
    hint    #22
    isb
    .else
    stp     x2, x3, [sp, #16]
    movz    w0, #0x3fff
    movk    w0, #0x8000, lsl #16
    .if \how == 3
    hvc     #0
    .else
    smc     #0
    .endif
    ldp     x2, x3, [sp, #16]
    .endif
    mov     x1, #\kind
    b       trap_common
.endm

.macro VTABLE name, how
.balign 0x800
.global \name
\name:
    VENTRY 0
    VENTRY 1
    VENTRY 2
    VENTRY 3
    VENTRY_EL1 4
    VENTRY_EL1 5
    VENTRY_EL1 6
    VENTRY_EL1 7
    .if \how == 0
    VENTRY 8
    VENTRY 9
    VENTRY 10
    VENTRY 11
    VENTRY 12
    VENTRY 13
    VENTRY 14
    VENTRY 15
    .else
    VENTRY_BHB 8, \how
    VENTRY_BHB 9, \how
    VENTRY_BHB 10, \how
    VENTRY_BHB 11, \how
    VENTRY_BHB 12, \how
    VENTRY_BHB 13, \how
    VENTRY_BHB 14, \how
    VENTRY_BHB 15, \how
    .endif
.endm

.section .text
    VTABLE vectors, 0
    VTABLE vectors_bhb_loop, 1
    VTABLE vectors_bhb_insn, 2
    VTABLE vectors_bhb_hvc, 3
    VTABLE vectors_bhb_smc, 4

// カーネルのスタックがあふれた (Linux の __bad_stack と handle_bad_stack): sp はガードの中。CPU ごとのあふれ用の
// スタックに移り、TrapFrame を置いて kstack_overflow_handler へ (もどらない)。x0 は sp_el0 に、あふれた sp は
// tpidrro_el0 に (EL1 のあいだは 0。もどらないので、ユーザーに見えることはない)
kstack_overflow:
    mov     x0, sp
    msr     tpidrro_el0, x0
    adrp    x0, {ovf}
    add     x0, x0, :lo12:{ovf}
    mov     sp, x0
    mrs     x0, tpidr_el1
    add     x0, x0, #1
    lsl     x0, x0, #{ovf_shift}
    add     sp, sp, x0
    sub     sp, sp, #272
    stp     x2, x3, [sp, #16]
    stp     x4, x5, [sp, #32]
    stp     x6, x7, [sp, #48]
    stp     x8, x9, [sp, #64]
    stp     x10, x11, [sp, #80]
    stp     x12, x13, [sp, #96]
    stp     x14, x15, [sp, #112]
    stp     x16, x17, [sp, #128]
    stp     x18, x19, [sp, #144]
    stp     x20, x21, [sp, #160]
    stp     x22, x23, [sp, #176]
    stp     x24, x25, [sp, #192]
    stp     x26, x27, [sp, #208]
    stp     x28, x29, [sp, #224]
    mrs     x2, elr_el1
    stp     x30, x2, [sp, #240]
    mrs     x0, sp_el0
    stp     x0, x1, [sp, #0]
    mrs     x2, spsr_el1
    mrs     x3, tpidrro_el0
    msr     tpidrro_el0, xzr
    stp     x2, x3, [sp, #256]
    mov     x0, sp
    bl      kstack_overflow_handler
3:  wfe
    b       3b

trap_common:
    stp     x2, x3, [sp, #16]
    stp     x4, x5, [sp, #32]
    stp     x6, x7, [sp, #48]
    stp     x8, x9, [sp, #64]
    stp     x10, x11, [sp, #80]
    stp     x12, x13, [sp, #96]
    stp     x14, x15, [sp, #112]
    stp     x16, x17, [sp, #128]
    stp     x18, x19, [sp, #144]
    stp     x20, x21, [sp, #160]
    stp     x22, x23, [sp, #176]
    stp     x24, x25, [sp, #192]
    stp     x26, x27, [sp, #208]
    stp     x28, x29, [sp, #224]
    mrs     x2, elr_el1
    stp     x30, x2, [sp, #240]
    mrs     x2, spsr_el1
    mrs     x3, sp_el0
    stp     x2, x3, [sp, #256]
    // KPTI: ユーザーから来たとき、トランポリンが x30 を tpidrro_el0 に置いた (ユーザーが読めるので消す)
    cmp     x1, #8
    b.lo    1f
    adrp    x2, {kpti}
    ldrb    w2, [x2, :lo12:{kpti}]
    cbz     w2, 1f
    mrs     x2, tpidrro_el0
    str     x2, [sp, #240]
    msr     tpidrro_el0, xzr
1:
    mov     x0, sp
    bl      trap_handler

.global trap_ret
trap_ret:
    ldp     x2, x3, [sp, #256]
    msr     spsr_el1, x2
    msr     sp_el0, x3
    // KPTI でユーザー (SPSR の M[3:0] が 0) へ帰るときは、トランポリンをとおって
    tst     x2, #0xf
    b.ne    1f
    adrp    x3, {kpti}
    ldrb    w3, [x3, :lo12:{kpti}]
    cbnz    w3, trap_ret_kpti
1:
    ldp     x30, x2, [sp, #240]
    msr     elr_el1, x2
    ldp     x2, x3, [sp, #16]
    ldp     x4, x5, [sp, #32]
    ldp     x6, x7, [sp, #48]
    ldp     x8, x9, [sp, #64]
    ldp     x10, x11, [sp, #80]
    ldp     x12, x13, [sp, #96]
    ldp     x14, x15, [sp, #112]
    ldp     x16, x17, [sp, #128]
    ldp     x18, x19, [sp, #144]
    ldp     x20, x21, [sp, #160]
    ldp     x22, x23, [sp, #176]
    ldp     x24, x25, [sp, #192]
    ldp     x26, x27, [sp, #208]
    ldp     x28, x29, [sp, #224]
    ldp     x0, x1, [sp, #0]
    add     sp, sp, #272
    eret

// KPTI のユーザーへの帰り道: x29 は far_el1 に置いて、トランポリン (tramp_exit) で使う
trap_ret_kpti:
    ldp     x30, x2, [sp, #240]
    msr     elr_el1, x2
    ldp     x2, x3, [sp, #16]
    ldp     x4, x5, [sp, #32]
    ldp     x6, x7, [sp, #48]
    ldp     x8, x9, [sp, #64]
    ldp     x10, x11, [sp, #80]
    ldp     x12, x13, [sp, #96]
    ldp     x14, x15, [sp, #112]
    ldp     x16, x17, [sp, #128]
    ldp     x18, x19, [sp, #144]
    ldp     x20, x21, [sp, #160]
    ldp     x22, x23, [sp, #176]
    ldp     x24, x25, [sp, #192]
    ldp     x26, x27, [sp, #208]
    ldp     x28, x29, [sp, #224]
    msr     far_el1, x29
    ldp     x0, x1, [sp, #0]
    add     sp, sp, #272
    b       tramp_exit

// ---- KPTI のトランポリン (Linux の tramp_vectors と tramp_exit): ユーザーが動いているあいだの TTBR1 の表
// (memlayout::kpti_tables) はここだけを写す。ベクタは 5 とおり (カーネルのベクタの 5 とおりに 1 つずつ)。
// ユーザーから入ると、x30 を tpidrro_el0 に置き、TTBR1 をカーネルの表 (トランポリンの表の 4096 前、ASID 0) に
// して、VBAR をカーネルのベクタにし、そのベクタの同じ入口へまっすぐ (間接でない分岐で) 跳ぶ。
// Spectre-BHB の手当てはカーネルのベクタの入口で (その前に間接分岐はない)
.macro TRAMP_ENT kvec, off
    .balign 0x80
    msr     tpidrro_el0, x30
    mrs     x30, ttbr1_el1
    sub     x30, x30, #4096
    bic     x30, x30, #(1 << 48)
    msr     ttbr1_el1, x30
    isb
    adrp    x30, \kvec
    add     x30, x30, :lo12:\kvec
    msr     vbar_el1, x30
    isb
    b       \kvec + \off
.endm

.macro TRAMP_TABLE name, kvec
.balign 0x800
.global \name
\name:
    // EL1 から来ることはない (ユーザーのあいだだけ使う)
    .rept 8
    .balign 0x80
    b       .
    .endr
    TRAMP_ENT \kvec, 0x400
    TRAMP_ENT \kvec, 0x480
    TRAMP_ENT \kvec, 0x500
    TRAMP_ENT \kvec, 0x580
    TRAMP_ENT \kvec, 0x600
    TRAMP_ENT \kvec, 0x680
    TRAMP_ENT \kvec, 0x700
    TRAMP_ENT \kvec, 0x780
.endm

.section .text.tramp, "ax"
.balign 0x4000
.global tramp_start
tramp_start:
    TRAMP_TABLE tramp_vectors, vectors
    TRAMP_TABLE tramp_vectors_bhb_loop, vectors_bhb_loop
    TRAMP_TABLE tramp_vectors_bhb_insn, vectors_bhb_insn
    TRAMP_TABLE tramp_vectors_bhb_hvc, vectors_bhb_hvc
    TRAMP_TABLE tramp_vectors_bhb_smc, vectors_bhb_smc

// ユーザーへ帰る: VBAR をトランポリンのベクタに、TTBR1 をトランポリンの表 (ASID 1) にして eret。
// x0〜x28 と x30 はユーザーのもの、x29 は far_el1 に。TTBR1 を変えたあとの命令はここ (どちらの表にも同じ所に写る)
tramp_exit:
    adrp    x29, {tramp_vbar}
    ldr     x29, [x29, :lo12:{tramp_vbar}]
    msr     vbar_el1, x29
    mrs     x29, ttbr1_el1
    add     x29, x29, #4096
    orr     x29, x29, #(1 << 48)
    msr     ttbr1_el1, x29
    mrs     x29, far_el1
    eret
    dsb     nsh
    isb

// KPTI のたしかめ (起動のときに 1 度、割り込みを止めて): トランポリンの表 (ASID 1) に切りかえて x0 の仮想アドレスを
// AT S1E1R で引き、PAR_EL1 を返す (カーネルの表にもどしてから)
.global tramp_probe
tramp_probe:
    mrs     x2, ttbr1_el1
    add     x1, x2, #4096
    orr     x1, x1, #(1 << 48)
    msr     ttbr1_el1, x1
    isb
    at      s1e1r, x0
    isb
    mrs     x0, par_el1
    msr     ttbr1_el1, x2
    isb
    ret
.balign 0x4000
.global tramp_end
tramp_end:
.section .text
"#,
    bhb_k = sym crate::cpuvuln::BHB_K,
    kpti = sym KPTI,
    tramp_vbar = sym TRAMP_VBAR,
    kstack_l1 = const crate::memlayout::KSTACK_L1,
    ovf = sym OVERFLOW_STACKS,
    ovf_shift = const OVERFLOW_STACK_SIZE.trailing_zeros(),
);

/// CPU ごとの、カーネルのスタックがあふれたときに移るスタック (Linux の overflow_stack)
const OVERFLOW_STACK_SIZE: usize = 16 * 1024;
#[repr(C, align(16))]
struct OverflowStacks([[u8; OVERFLOW_STACK_SIZE]; crate::smp::MAXCPU]);
static OVERFLOW_STACKS: crate::cell::Raw<OverflowStacks> = crate::cell::Raw::new(OverflowStacks([[0; OVERFLOW_STACK_SIZE]; crate::smp::MAXCPU]));

/// カーネルのスタックがあふれた (Linux の handle_bad_stack): あふれ用のスタックの上で、知らせて止まる。tf の sp_el0 の
/// ところは、あふれた sp (例外の入口で TrapFrame の分をひいたもの)
#[unsafe(no_mangle)]
extern "C" fn kstack_overflow_handler(tf: &TrapFrame) -> ! {
    let (esr, far) = (esr(), far());
    let sp = tf.sp_el0 as usize + 272;
    crate::println!("Insufficient stack space to handle exception!");
    crate::println!("ESR: {:#018x} -- EC {:#x}", esr, esr >> 26);
    crate::println!("FAR: {:#018x}", far);
    // ガード (下の 16 KiB) は、その上のスタックのもの
    let k = (sp.wrapping_sub(crate::memlayout::KSTACK_VA) + crate::memlayout::KSTACK_SIZE) / crate::memlayout::KSTACK_STRIDE;
    let lo = crate::memlayout::KSTACK_VA + k * crate::memlayout::KSTACK_STRIDE;
    crate::println!("Task stack:     [{:#018x}..{:#018x}]", lo, lo + crate::memlayout::KSTACK_SIZE);
    let o = OVERFLOW_STACKS.ptr() as usize + crate::smp::id() * OVERFLOW_STACK_SIZE;
    crate::println!("Overflow stack: [{:#018x}..{:#018x}]", o, o + OVERFLOW_STACK_SIZE);
    match crate::proc::try_current() {
        Some(p) => crate::println!("CPU: {} PID: {} Comm: {}", crate::smp::id(), p.pid, p.comm()),
        None => crate::println!("CPU: {}", crate::smp::id()),
    }
    crate::println!("pc : {:#018x} lr : {:#018x} sp : {:#018x}", tf.elr, tf.x[30], sp);
    panic!("kernel stack overflow");
}

/// KPTI をしているか (trap_common と trap_ret の asm が読む: 0 か 1)
static KPTI: core::sync::atomic::AtomicU8 = core::sync::atomic::AtomicU8::new(0);
/// ユーザーのあいだの VBAR (トランポリンのベクタ: カーネルのものと同じ Spectre-BHB の手当て)
static TRAMP_VBAR: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// KPTI を始める (Linux の kpti_install_ng_mappings と tramp_map_kernel / tramp_unmap_kernel。cpuvuln.rs が、Meltdown に
/// 当たる CPU か kpti=1 のとき、ほかの CPU を起こす前に呼ぶ)。カーネルの写像を nG にし、トランポリンだけの表を作る。
/// これからユーザーへ帰るたびに TTBR1 をその表 (ASID 1) にし、入るたびにカーネルの表 (ASID 0) にもどす。
/// 表をたしかめ (トランポリンは引け、カーネルは引けない)、まちがっていれば入れずに false
pub fn kpti_enable() -> bool {
    unsafe extern "C" {
        static tramp_start: u8;
        static tramp_end: u8;
        static tramp_vectors: u8;
        static tramp_vectors_bhb_loop: u8;
        static tramp_vectors_bhb_insn: u8;
        static tramp_vectors_bhb_hvc: u8;
        static tramp_vectors_bhb_smc: u8;
        fn tramp_probe(va: usize) -> u64;
    }
    let (start, end) = (&raw const tramp_start as usize, &raw const tramp_end as usize);
    crate::memlayout::kpti_tables(start, end - start);
    // PAR_EL1: 0 ビットめが 1 なら引けなかった、12..47 が物理アドレス
    let (tramp, kernel) = unsafe {
        let daif: u64;
        core::arch::asm!("mrs {}, daif", "msr daifset, #0xf", out(reg) daif);
        let r = (tramp_probe(start), tramp_probe(&raw const KPTI as usize));
        core::arch::asm!("msr daif, {}", in(reg) daif);
        r
    };
    if tramp & 1 != 0 || (tramp & 0x0000_ffff_ffff_f000) as usize != crate::memlayout::v2p(start) || kernel & 1 == 0 {
        crate::println!("kpti: the trampoline page table is wrong (PAR {:#x} {:#x}); KPTI is off", tramp, kernel);
        return false;
    }
    let v = match crate::cpuvuln::bhb_how() {
        crate::cpuvuln::BHB_LOOP => &raw const tramp_vectors_bhb_loop,
        crate::cpuvuln::BHB_INSN => &raw const tramp_vectors_bhb_insn,
        crate::cpuvuln::BHB_FW_HVC => &raw const tramp_vectors_bhb_hvc,
        crate::cpuvuln::BHB_FW_SMC => &raw const tramp_vectors_bhb_smc,
        _ => &raw const tramp_vectors,
    };
    TRAMP_VBAR.store(v as usize, core::sync::atomic::Ordering::Relaxed);
    KPTI.store(1, core::sync::atomic::Ordering::Release);
    true
}

// ベクタの並び: [EL1t, EL1h, EL0 64bit, EL0 32bit] x [sync, irq, fiq, serror]
const EL1H_SYNC: u64 = 4;
const EL1H_IRQ: u64 = 5;
const EL0_SYNC: u64 = 8;
const EL0_IRQ: u64 = 9;
const EL0_FIQ: u64 = 10;

const EC_UNKNOWN: u64 = 0x00;
const EC_SYS64: u64 = 0x18;
const EC_SVC64: u64 = 0x15;
const EC_IABT_LOW: u64 = 0x20;
const EC_DABT_LOW: u64 = 0x24;
const EC_BRK64: u64 = 0x3c;
const EC_PC_ALIGN: u64 = 0x22;
const EC_SP_ALIGN: u64 = 0x26;
const EC_FP: u64 = 0x2c;
use crate::hwdebug::{EC_BREAKPT_LOW, EC_SOFTSTP_LOW, EC_WATCHPT_LOW};

/// この CPU のベクタ (VBAR_EL1) を置く。Spectre-BHB の手当てのあるものは cpuvuln.rs が起動のときに選ぶ (選んだあとに
/// もう 1 度呼ぶ。ほかの CPU は起きるときに)
pub fn init() {
    unsafe extern "C" {
        static vectors: u8;
        static vectors_bhb_loop: u8;
        static vectors_bhb_insn: u8;
        static vectors_bhb_hvc: u8;
        static vectors_bhb_smc: u8;
    }
    let v = match crate::cpuvuln::bhb_how() {
        crate::cpuvuln::BHB_LOOP => &raw const vectors_bhb_loop,
        crate::cpuvuln::BHB_INSN => &raw const vectors_bhb_insn,
        crate::cpuvuln::BHB_FW_HVC => &raw const vectors_bhb_hvc,
        crate::cpuvuln::BHB_FW_SMC => &raw const vectors_bhb_smc,
        _ => &raw const vectors,
    };
    unsafe {
        core::arch::asm!(
            "msr vbar_el1, {}",
            "isb",
            in(reg) v,
        );
    }
    // デバッグの仕組み (OS lock を外す、MDSCR)
    crate::hwdebug::init_cpu();
}

/// 例外の理由。1 つの例外で 1 度だけ読んで渡す (QEMU の TCG では ESR_EL1 / FAR_EL1 を読むたびに、HCR_EL2 の
/// TRVM を確かめる関数を呼ぶ: 1 回 20 ns ほど。システムコールで 6 回読んでいた)
pub fn esr() -> u64 {
    let v: u64;
    unsafe { core::arch::asm!("mrs {}, esr_el1", out(reg) v) };
    v
}

/// フォルトした番地 (データと命令のフォルトのときだけ読む)
fn far() -> u64 {
    let v: u64;
    unsafe { core::arch::asm!("mrs {}, far_el1", out(reg) v) };
    v
}

pub fn intr_on() {
    unsafe { core::arch::asm!("msr daifclr, #2") };
}

pub fn intr_off() {
    unsafe { core::arch::asm!("msr daifset, #2") };
}

/// 例外の入口。EL1 の割り込みはスケジューラが割り込みを待っているとき (ロックを放している) だけ来る
#[unsafe(no_mangle)]
pub extern "C" fn trap_handler(tf: &mut TrapFrame, kind: u64) {
    let esr = match kind {
        EL1H_SYNC => return kernel_sync(tf),
        EL0_SYNC => esr(),
        _ => 0,
    };
    let ec = esr >> 26;
    // Spectre v2 のファームウェアの手当て (cpuvuln.rs): ユーザーからカーネルのアドレス (ビット 55) で落ちたとき、
    // 割りこみを開ける前に分岐予測をきれいにする (Linux の el0_ia、el0_pc、el0_breakpt、el0_softstp、el0_interrupt)
    if (kind == EL0_SYNC || kind == EL0_IRQ || kind == EL0_FIQ) && crate::cpuvuln::bp_fw_on() {
        let kernel = |a: u64| a & (1 << 55) != 0;
        let hit = match (kind, ec) {
            (EL0_SYNC, EC_IABT_LOW) => kernel(far()),
            (EL0_SYNC, EC_PC_ALIGN | EC_BREAKPT_LOW | EC_SOFTSTP_LOW) => kernel(tf.elr),
            (EL0_SYNC, _) => false,
            _ => kernel(tf.elr),
        };
        if hit {
            crate::cpuvuln::bp_harden();
        }
    }
    let ev = match kind {
        EL0_SYNC if ec == EC_SVC64 => Event::Syscall,
        // データと命令のフォルト。DFSC/IFSC: 0b0001xx 変換、0b0010xx アクセスフラグ、0b0011xx 権限
        EL0_SYNC if (ec == EC_DABT_LOW || ec == EC_IABT_LOW) && (4..=15).contains(&(esr & 0x3f)) => {
            // WnR (書こうとした)。ただしキャッシュを整える命令 (DC CVAU など。CM = ISS の bit 8) は、
            // 読むだけでも WnR = 1 で来る。JIT (LLVM の __clear_cache) が実行だけの領域のまだないページに
            // DC CVAU すると、書いたと見て SIGSEGV にしてしまうので、読んだものとして扱う
            let write = ec == EC_DABT_LOW && esr & (1 << 6) != 0 && esr & (1 << 8) == 0;
            Event::Fault { addr: far(), write, exec: ec == EC_IABT_LOW }
        }
        EL0_SYNC => Event::Other,
        EL0_IRQ => Event::Irq { user: true },
        EL1H_IRQ => Event::Irq { user: false },
        _ => panic!("unexpected exception kind {} elr={:#x}", kind, tf.elr),
    };
    crate::entry::enter(tf, ev, esr);
}

/// カーネルの中の同期例外: brk だけ出してつづける
fn kernel_sync(tf: &mut TrapFrame) {
    let (esr, far) = (esr(), far());
    let ec = esr >> 26;
    if ec == EC_BRK64 {
        println!("trap: brk #{} at {:#x}", esr & 0xffff, tf.elr);
        tf.elr += 4;
        return;
    }
    if let Some(to) = crate::entry::firmware_fault(tf.elr as usize, far as usize) {
        tf.elr = to as u64;
        return;
    }
    panic!("kernel sync exception: esr={:#x} (ec={:#x}) elr={:#x} far={:#x}", esr, ec, tf.elr, far);
}

/// EL0 の MRS で ID レジスタ (op0 = 3, op1 = 0, CRn = 0) を読んだものに、Linux と同じく答える
/// (Linux はいつも答えるので AT_HWCAP の CPUID を見ずに読むものがある: zig の CPU しらべ)。
/// MIDR はそのまま、MPIDR は Linux と同じ 1 << 31、ほかの ID レジスタはカーネルが使わせているところだけ (SVE、SME、MTE、
/// ポインタ認証などは 0)、名前のないものは 0。AT_HWCAP と AT_HWCAP2 (exec.rs の hwcaps) と同じものを見せる。答えたら次の命令へ
fn emulate_mrs(tf: &mut TrapFrame) -> bool {
    let mut w = [0u8; 4];
    if proc::current().pt().copy_in(&mut w, tf.elr as usize).is_none() {
        return false;
    }
    let insn = u32::from_le_bytes(w);
    // MRS (L = 1)、op0 = 3
    if insn & 0xfff8_0000 != 0xd538_0000 {
        return false;
    }
    let (op1, crn, crm, op2, rt) = ((insn >> 16) & 7, (insn >> 12) & 0xf, (insn >> 8) & 0xf, (insn >> 5) & 7, (insn & 0x1f) as usize);
    if op1 != 0 || crn != 0 {
        return false;
    }
    macro_rules! rd {
        ($r:literal) => {{
            let v: u64;
            unsafe { core::arch::asm!(concat!("mrs {}, ", $r), out(reg) v) };
            v
        }};
    }
    // 4 ビットの欄のうち、shift のものだけ残す
    let keep = |v: u64, shifts: &[u32]| shifts.iter().fold(0, |a, &s| a | (v & (0xf << s)));
    let v = match (crm, op2) {
        (0, 0) => rd!("midr_el1"),
        (0, 5) => 1 << 31,
        // ID_AA64PFR0: EL2 と EL3、FP、AdvSIMD、DIT。EL0 と EL1 は AArch64 だけ (1): aios は AArch32 のプログラムを動かさない
        // (Linux の COMPAT のないものと同じ)
        (4, 0) => keep(rd!("id_aa64pfr0_el1"), &[8, 12, 16, 20, 48]) | 0x11,
        // ID_AA64PFR1: SSBS だけ (Linux も BT と MTE は使わせているときだけ)
        (4, 1) => keep(rd!("id_aa64pfr1_el1"), &[4]),
        (6, 0) => rd!("id_aa64isar0_el1"),
        // ID_AA64ISAR1: ポインタ認証 (APA API GPA GPI) を外す
        (6, 1) => rd!("id_aa64isar1_el1") & !(0xff << 4 | 0xff << 24),
        // ID_AA64ISAR2: RPRES、BC、RPRFM、CSSC だけ (WFxT と MOPS とポインタ認証は外す)
        (6, 2) => keep(rd!("s3_0_c0_c6_2"), &[4, 20, 48, 52]),
        (7, 0) => rd!("id_aa64mmfr0_el1"),
        (7, 1) => rd!("id_aa64mmfr1_el1"),
        (7, 2) => rd!("id_aa64mmfr2_el1"),
        _ => 0,
    };
    if rt != 31 {
        tf.x[rt] = v;
    }
    tf.elr += 4;
    true
}

/// ユーザーの例外のうち、システムコールでもページのフォルトでもないもの (entry.rs から): シグナルにするなら
/// (番号、si_code、番地)。片づけたか、自分でシグナルを置いたなら None
pub fn exception(tf: &mut TrapFrame, esr: u64) -> Option<(i32, i32, u64)> {
    let ec = esr >> 26;
    let far = far();
    Some(match ec {
        // ブレークポイント、1 命令ずつ、ウォッチポイント (hwdebug.rs): SIGTRAP (TRAP_HWBKPT、TRAP_TRACE)
        EC_BREAKPT_LOW | EC_SOFTSTP_LOW | EC_WATCHPT_LOW => {
            if let Some((code, addr)) = crate::hwdebug::exception(tf, ec, esr, far) {
                signal::force(signal::SIGTRAP, signal::SigInfo { code, addr, ..signal::SigInfo::ZERO });
            }
            return None;
        }
        // EL0 から ID レジスタを読んだ (MRS): Linux と同じく見せてよい値で答える (zig cc は CPU を調べるのに読む)
        EC_UNKNOWN | EC_SYS64 if emulate_mrs(tf) => return None,
        // ページのフォルト (変換、アクセスフラグ、権限) のほか (Linux の fault_info): そろっていない番地は BUS_ADRALN、
        // メモリの外からのまちがい (外部アボート、ECC、この番地ではできない排他) は BUS_OBJERR
        EC_IABT_LOW | EC_DABT_LOW => match esr & 0x3f {
            0x21 => (signal::SIGBUS, 1, far),
            0x10 | 0x18 | 0x35 => (signal::SIGBUS, 3, far),
            _ => (signal::SIGSEGV, signal::SEGV_MAPERR, far),
        },
        EC_PC_ALIGN | EC_SP_ALIGN => (signal::SIGBUS, 1, far),
        EC_BRK64 => (signal::SIGTRAP, 1, tf.elr),
        EC_FP => (signal::SIGFPE, 0, tf.elr),
        _ => (signal::SIGILL, 1, tf.elr),
    })
}

/// 例外でシグナルになったところを覚える (signal.rs が落ちたときに書く)
pub fn note_exception(p: &mut proc::Proc, tf: &TrapFrame, esr: u64, addr: u64) {
    p.last_fault = (tf.elr, addr, esr >> 26);
    p.last_esr = esr;
    p.last_lr = tf.x[30];
    p.last_regs = [tf.x[0], tf.x[1], tf.x[19]];
    p.last_sp = tf.sp_el0;
}

/// note_exception の last_regs の名前
pub const NOTE_REGS: [&str; 3] = ["x0", "x1", "x19"];

/// フォールトで何をしようとしたか (ec は note_exception の last_fault の 3 つめ): crash.rs
pub fn fault_access(ec: u64, e: u64) -> Option<&'static str> {
    match ec {
        EC_IABT_LOW => Some("exec"),
        EC_DABT_LOW => Some(if e & (1 << 6) != 0 && e & (1 << 8) == 0 { "write" } else { "read" }),
        _ => None,
    }
}

/// データ / 命令のアボートの理由: ISS の WnR (書いた)、CM (キャッシュの命令)、FSC (なぜ)
pub fn fault_text(e: u64) -> Option<alloc::string::String> {
    matches!(e >> 26, EC_IABT_LOW | EC_DABT_LOW).then(|| alloc::format!("esr {:#x} (WnR {} CM {} FSC {:#x})", e, (e >> 6) & 1, (e >> 8) & 1, e & 0x3f))
}

/// ユーザーのシステムコールの入口と同じものを、カーネルの中から呼ぶ (lockstat.rs の bench)。fake_syscall で trap_handler が
/// 見る ESR を svc のものにしてから。戻り値を fake_syscall_end に
pub fn fake_syscall() -> u64 {
    let old = esr();
    unsafe { core::arch::asm!("msr esr_el1, {}", in(reg) EC_SVC64 << 26 | 1 << 25) };
    old
}

#[inline(always)]
pub fn syscall_entry(tf: &mut TrapFrame) {
    trap_handler(tf, EL0_SYNC);
}

pub fn fake_syscall_end(old: u64) {
    unsafe { core::arch::asm!("msr esr_el1, {}", in(reg) old) };
}
