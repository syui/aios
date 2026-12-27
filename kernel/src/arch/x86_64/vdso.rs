// vDSO (x86_64): 時計と CPU の番号を、カーネルに入らずに読む。ELF の形と写すところは vdsoelf.rs
//
// 名前は Linux の x86_64 の vDSO と同じ (LINUX_2.6。__vdso_ のつかないものは WEAK)。libc が自分で見つけて呼ぶので、
// プログラムは何も変えなくてよい。時刻は TSC と、すぐ前のページ ([vvar]) の、1 刻みの ns (2^60 倍) と壁の時計との差から。
// 計算は cpu.rs の counter_ns と同じにする: システムコールの答えとまぜて使っても、時計が戻らないように。
// rdtsc の前の lfence は、前の命令が終わるのを待つもの (Linux の rdtsc_ordered。AMD でも待つように cpu.rs の init が決める)。
// 知らない時計は syscall でふつうのシステムコールに。__vdso_getrandom と __vdso_sgx_enter_enclave はない (glibc は getrandom の
// システムコールにする)
use crate::memlayout::PGSIZE;
use crate::vdsoelf::{self, Sym};

core::arch::global_asm!(
    r#"
// r8 = vvar、rax = 起動からの ns。rdx をこわす
.macro VDSO_NOW
    lea     r8, [rip + vdso_code_start - {vvar}]
    lfence
    rdtsc
    shl     rdx, 32
    or      rax, rdx
    mul     qword ptr [r8]
    shrd    rax, rdx, 60
.endm
// 同じく、さいごの tick の時刻 (timer.rs の COARSE)
.macro VDSO_TICK
    lea     r8, [rip + vdso_code_start - {vvar}]
    mov     rax, [r8 + 24]
.endm
// rax の ns を、rdx = 秒 と r9 = のこりの ns に (1e9 = 2^9 * 5^9 で割るかわりの掛け算。どの 64 ビットの数でも正しい)
.macro VDSO_SPLIT
    mov     r9, rax
    shr     rax, 9
    movabs  rdx, 0x44b82fa09b5a53
    mul     rdx
    shr     rdx, 11
    imul    rax, rdx, 1000000000
    sub     r9, rax
.endm
.section .rodata
.balign 64
.global vdso_code_start
vdso_code_start:
// int __vdso_clock_gettime(clockid_t clk, struct timespec *ts)
.global vdso_clock_gettime
vdso_clock_gettime:
    cmp     edi, 7
    ja      9f
    // 0 REALTIME、1 MONOTONIC、4 MONOTONIC_RAW、5 REALTIME_COARSE、6 MONOTONIC_COARSE、7 BOOTTIME (TAI はシステムコールで)
    mov     eax, 0xf3
    bt      eax, edi
    jnc     9f
    // 粗い時計 (5、6): さいごの tick の時刻
    mov     ecx, 0x60
    bt      ecx, edi
    jc      3f
    VDSO_NOW
    jmp     4f
3:  VDSO_TICK
4:  // 壁の時計 (0、5)
    mov     ecx, 0x21
    bt      ecx, edi
    jnc     1f
    add     rax, [r8 + 8]
1:  VDSO_SPLIT
    mov     [rsi], rdx
    mov     [rsi + 8], r9
    xor     eax, eax
    ret
9:  mov     eax, 228            // clock_gettime
    syscall
    ret
// int __vdso_gettimeofday(struct timeval *tv, struct timezone *tz): tz があればシステムコール
.balign 16
.global vdso_gettimeofday
vdso_gettimeofday:
    test    rsi, rsi
    jnz     9f
    test    rdi, rdi
    jz      1f
    VDSO_NOW
    add     rax, [r8 + 8]
    VDSO_SPLIT
    mov     [rdi], rdx
    imul    r9, r9, 274877907   // µs = ns / 1000 (1e9 より小さい数なら正しい)
    shr     r9, 38
    mov     [rdi + 8], r9
1:  xor     eax, eax
    ret
9:  mov     eax, 96             // gettimeofday
    syscall
    ret
// time_t __vdso_time(time_t *t): Linux と同じく粗い時計で。細かい時計で答えると、秒のかわりめに、そのあとつけたファイルの時刻
// (tick の時刻) より先になる
.balign 16
.global vdso_time
vdso_time:
    VDSO_TICK
    add     rax, [r8 + 8]
    VDSO_SPLIT
    mov     rax, rdx
    test    rdi, rdi
    jz      1f
    mov     [rdi], rax
1:  ret
// int __vdso_clock_getres(clockid_t clk, struct timespec *res): いつもシステムコール (答えはカーネルのものと同じ)
.balign 16
.global vdso_getres
vdso_getres:
    mov     eax, 229            // clock_getres
    syscall
    ret
// int __vdso_getcpu(unsigned *cpu, unsigned *node, void *unused): TSC_AUX (cpu.rs の init) の下の 12 ビットが CPU、上が node
.balign 16
.global vdso_getcpu
vdso_getcpu:
    cmp     byte ptr [rip + vdso_code_start - {vvar} + 16], 0
    je      9f
    rdtscp
    mov     eax, ecx
    test    rdi, rdi
    jz      1f
    and     eax, 0xfff
    mov     [rdi], eax
1:  test    rsi, rsi
    jz      2f
    shr     ecx, 12
    mov     [rsi], ecx
2:  xor     eax, eax
    ret
9:  mov     eax, 309            // getcpu
    syscall
    ret
// u32 __vdso_futex_robust_list64_try_unlock(u32 *lock, u32 tid, u64 *pop) (Linux 7.4 から): *lock が tid なら 0 にして
// (待つものがいない robust な futex を放す) *pop も 0 に。返すのは前の *lock (tid でなければ放していない: FUTEX_ROBUST_UNLOCK の
// futex で)。cs から end までのあいだに止められたら、カーネルがかわりに *pop を 0 にする (futex::fixup_unlock)
.balign 16
.global vdso_unlock64
vdso_unlock64:
    mov     eax, esi
    xor     ecx, ecx
    lock cmpxchg [rdi], ecx
.global vdso_unlock64_cs
vdso_unlock64_cs:
    jnz     1f
    mov     [rdx], rcx
.global vdso_unlock64_end
vdso_unlock64_end:
1:  ret
// 同じものの、*pop が 4 バイトのもの (__vdso_futex_robust_list32_try_unlock)
.balign 16
.global vdso_unlock32
vdso_unlock32:
    mov     eax, esi
    xor     ecx, ecx
    lock cmpxchg [rdi], ecx
.global vdso_unlock32_cs
vdso_unlock32_cs:
    jnz     1f
    mov     [rdx], ecx
.global vdso_unlock32_end
vdso_unlock32_end:
1:  ret
.global vdso_code_end
vdso_code_end:
"#,
    vvar = const TEXT + PGSIZE,
);

unsafe extern "C" {
    static vdso_code_start: u8;
    static vdso_code_end: u8;
    static vdso_clock_gettime: u8;
    static vdso_gettimeofday: u8;
    static vdso_time: u8;
    static vdso_getres: u8;
    static vdso_getcpu: u8;
    static vdso_unlock64: u8;
    static vdso_unlock64_cs: u8;
    static vdso_unlock64_end: u8;
    static vdso_unlock32: u8;
    static vdso_unlock32_cs: u8;
    static vdso_unlock32_end: u8;
}

/// コードの場所 (ページの中)
const TEXT: usize = 0x600;
/// 名前の版 (Linux の x86_64 の vDSO のもの)
const VERSION: &[u8] = b"LINUX_2.6";

/// 壁の時計を合わせたとき (timer::set_realtime): vvar の差を書きかえる。1970 年より前なら、カーネルと同じ数になる
pub fn set_real_off(off: u64) {
    vdsoelf::set_word(1, off);
}

/// vDSO (vdso の番地に写したもの) の中で、robust な futex の語を放してから印を消すまでの命令にいれば、その印の番地と、4 バイトか。
/// cmpxchg で放せていれば ZF が立っている
pub fn unlocking(tf: &crate::trap::TrapFrame, vdso: usize) -> Option<(usize, bool)> {
    const ZF: u64 = 1 << 6;
    let at = (tf.pc() as usize).wrapping_sub(vdso + TEXT).wrapping_add(&raw const vdso_code_start as usize);
    let list32 = if (&raw const vdso_unlock64_cs as usize..&raw const vdso_unlock64_end as usize).contains(&at) {
        false
    } else if (&raw const vdso_unlock32_cs as usize..&raw const vdso_unlock32_end as usize).contains(&at) {
        true
    } else {
        return None;
    };
    (tf.rflags & ZF != 0).then_some((tf.rdx as usize, list32))
}

/// 起動のときに 1 回 (timer::init のあと)
pub fn init() {
    let (start, end) = (&raw const vdso_code_start as usize, &raw const vdso_code_end as usize);
    let code = unsafe { core::slice::from_raw_parts(start as *const u8, end - start) };
    let at = [&raw const vdso_clock_gettime, &raw const vdso_gettimeofday, &raw const vdso_time, &raw const vdso_getres, &raw const vdso_getcpu, &raw const vdso_unlock64, &raw const vdso_unlock32, &raw const vdso_code_end].map(|p| p as usize - start);
    const FUNC: u8 = 0x12;
    const WEAK: u8 = 0x22;
    // (名前、at の何番め、種類)
    let names: [(&[u8], usize, u8); 12] = [
        (b"clock_gettime", 0, WEAK),
        (b"__vdso_gettimeofday", 1, FUNC),
        (b"clock_getres", 3, WEAK),
        (b"__vdso_clock_getres", 3, FUNC),
        (b"gettimeofday", 1, WEAK),
        (b"__vdso_time", 2, FUNC),
        (b"time", 2, WEAK),
        (b"__vdso_clock_gettime", 0, FUNC),
        (b"__vdso_getcpu", 4, FUNC),
        (b"getcpu", 4, WEAK),
        (b"__vdso_futex_robust_list64_try_unlock", 5, FUNC),
        (b"__vdso_futex_robust_list32_try_unlock", 6, FUNC),
    ];
    let syms = names.map(|(name, i, info)| Sym { name, off: at[i], size: at[i + 1] - at[i], info });
    let page = vdsoelf::build(62, VERSION, TEXT, code, &syms);
    vdsoelf::start(page, &[super::cpu::ns_mult(), crate::timer::real_off(), super::cpu::has_rdtscp() as u64, crate::timer::coarse_uptime_ns()]);
}

/// ユーザーにカウンタを読ませる (rdtsc は、はじめから読める)
pub fn allow_counter() {}
