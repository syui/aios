// 2 つめからの CPU を起こす: PSCI の CPU_ON か spin-table。起きた CPU は boot.rs と同じページ表で MMU を入れ、自分の
// スタック (smp.rs の secondary_stacks) で smp.rs の secondary_main に入る
use super::memlayout::{p2v, v2p};
use crate::smp::MAXCPU;

/// cpu 番めの CPU (mpidr) を起こす。method と release は DTB の enable-method と cpu-release-addr (なければ PSCI)。
/// しくじれば PSCI の答え
pub fn start(cpu: usize, mpidr: u64, method: Option<&str>, release: Option<u64>) -> Result<(), i64> {
    if let (Some("spin-table"), Some(rel)) = (method, release) {
        spin_table_on(rel, cpu);
        return Ok(());
    }
    match super::psci::cpu_on(mpidr, v2p(secondary_entry as *const () as usize) as u64, cpu as u64) {
        0 => Ok(()),
        r => Err(r),
    }
}

core::arch::global_asm!(
    r#"
.equ S_MAIR, 0xff00
.equ S_TCR, (25 | (1 << 8) | (1 << 10) | (3 << 12) | (25 << 16) | (1 << 22) | (1 << 24) | (1 << 26) | (3 << 28) | (2 << 30) | (2 << 32))

.section .text
// 物理アドレスで、MMU なしで来る。x0 = CPU の番号
.global secondary_entry
secondary_entry:
    msr     daifset, #0xf
    mov     x21, x0
    mrs     x0, CurrentEL
    lsr     x0, x0, #2
    cmp     x0, #2
    b.ne    1f
    // EL2 なら EL1 へ (boot.rs と同じ)
    mov     x0, #(1 << 31)
    msr     hcr_el2, x0
    mov     x0, #3
    msr     cnthctl_el2, x0
    msr     cntvoff_el2, xzr
    mov     x0, #0x33ff
    msr     cptr_el2, x0
    msr     hstr_el2, xzr
    mov     x0, #0x3c5
    msr     spsr_el2, x0
    adr     x0, 1f
    msr     elr_el2, x0
    eret
1:  ldr     x0, =0x30d00800
    msr     sctlr_el1, x0
    isb
    // cpu0 が作ったページ表をそのまま使う
    adrp    x0, boot_l1_lo
    add     x0, x0, :lo12:boot_l1_lo
    msr     ttbr0_el1, x0
    adrp    x0, boot_l1_hi
    add     x0, x0, :lo12:boot_l1_hi
    msr     ttbr1_el1, x0
    ldr     x0, =S_MAIR
    msr     mair_el1, x0
    ldr     x0, =S_TCR
    msr     tcr_el1, x0
    isb
    tlbi    vmalle1
    dsb     nsh
    mrs     x0, sctlr_el1
    orr     x0, x0, #(1 << 0)
    orr     x0, x0, #(1 << 2)
    orr     x0, x0, #(1 << 12)
    // EL0 にも Linux と同じく許す: DC ZVA (14、memset)、CTR_EL0 を読む (15)、
    // キャッシュの掃除 DC CVAU / IC IVAU (26、JIT が書いた命令を流すのに使う)
    orr     x0, x0, #(1 << 14)
    orr     x0, x0, #(1 << 15)
    orr     x0, x0, #(1 << 26)
    // DSSBS (44) は 0: 例外でカーネルに入ると PSTATE.SSBS が落ちる (投機的なストアの追いこしを止める。cpuvuln.rs)
    bic     x0, x0, #(1 << 44)
    msr     sctlr_el1, x0
    isb
    ldr     x0, =2f
    br      x0
2:  // ここから上位アドレス
    ldr     x1, =secondary_stacks
    add     x2, x21, #1
    lsl     x2, x2, #14
    add     x1, x1, x2
    mov     sp, x1
    msr     tpidr_el1, x21
    mov     x0, #(3 << 20)
    msr     cpacr_el1, x0
    isb
    mov     x0, x21
    bl      secondary_main
3:  wfe
    b       3b
"#
);

unsafe extern "C" {
    fn secondary_entry();
}

/// spin-table: release addr に入口の物理アドレスを書いて起こす。x0 には番号が入らないので、
/// 入口を CPU ごとの小さな踏み台にする
fn spin_table_on(release: u64, cpu: usize) {
    let tramp = TRAMPOLINES[cpu] as *const () as usize;
    let va = p2v(release as usize) as *mut u64;
    unsafe {
        core::ptr::write_volatile(va, v2p(tramp) as u64);
        // MMU を入れる前の CPU が読むので、キャッシュから RAM へ
        core::arch::asm!("dc civac, {}", "dsb sy", "sev", in(reg) va);
    }
}

// spin-table の踏み台: x0 に番号を入れて secondary_entry へ
core::arch::global_asm!(
    r#"
.section .text
.global smp_tramp0
smp_tramp0: mov x0, #0
    b secondary_entry
.global smp_tramp1
smp_tramp1: mov x0, #1
    b secondary_entry
.global smp_tramp2
smp_tramp2: mov x0, #2
    b secondary_entry
.global smp_tramp3
smp_tramp3: mov x0, #3
    b secondary_entry
.global smp_tramp4
smp_tramp4: mov x0, #4
    b secondary_entry
.global smp_tramp5
smp_tramp5: mov x0, #5
    b secondary_entry
.global smp_tramp6
smp_tramp6: mov x0, #6
    b secondary_entry
.global smp_tramp7
smp_tramp7: mov x0, #7
    b secondary_entry
"#
);

unsafe extern "C" {
    fn smp_tramp0();
    fn smp_tramp1();
    fn smp_tramp2();
    fn smp_tramp3();
    fn smp_tramp4();
    fn smp_tramp5();
    fn smp_tramp6();
    fn smp_tramp7();
}

static TRAMPOLINES: [unsafe extern "C" fn(); MAXCPU] = [smp_tramp0, smp_tramp1, smp_tramp2, smp_tramp3, smp_tramp4, smp_tramp5, smp_tramp6, smp_tramp7];
