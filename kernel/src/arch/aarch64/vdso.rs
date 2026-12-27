// vDSO (arm64): clock_gettime をカーネルに入らずに済ませる。ELF の形と写すところは vdsoelf.rs
//
// musl は静的リンクでもこれを見つけて __kernel_clock_gettime (LINUX_2.6.39) を呼ぶ (Rust の Instant::now も)。
// 中身はタイマのカウンタ (CNTVCT_EL0、CNTKCTL_EL1 で EL0 から読めるようにする) と、
// すぐ前のページ (Linux と同じく読むだけの [vvar]) の周波数と起動したときの UNIX 秒から時刻を計算する。
// 知らない時計は svc でふつうのシステムコールにする。計算は cpu.rs の counter_ns と同じ。
use crate::memlayout::PGSIZE;
use crate::vdsoelf::{self, Sym};

core::arch::global_asm!(
    r#"
.section .rodata
.balign 16
.global vdso_code_start
vdso_code_start:
// 名前は Linux の arm64 の vDSO と同じ並び (clock_getres、rt_sigreturn、gettimeofday、clock_gettime)
// int __kernel_clock_getres(clockid_t clk, struct timespec *res): いつもシステムコール (答えはカーネルのものと同じ)
.global vdso_getres
vdso_getres:
    mov     x8, #114            // clock_getres
    svc     #0
    ret
// __kernel_rt_sigreturn: シグナルのハンドラから戻るところ。SA_RESTORER を渡さないもの (aarch64 の glibc) は
// ハンドラの戻り先 (x30) がここになる (Linux の arm64 の sigtramp と同じ)
.global vdso_sigtramp
vdso_sigtramp:
    mov     x8, #139            // rt_sigreturn
    svc     #0
// ssize_t __kernel_getrandom(void *buf, size_t len, unsigned flags, void *state, size_t state_len) (Linux の
// lib/vdso/getrandom.c): (NULL, 0, 0, params, ~0) なら状態の大きさと mmap の prot と flags を書いて 0。状態がページを
// またげば -EFAULT。ほかは getrandom のシステムコール (Linux は状態の ChaCha20 で作るが、aios はいつもカーネルで:
// 答えは同じく乱数、速さはシステムコールのもの)
.global vdso_getrandom
vdso_getrandom:
    cmn     x4, #1
    b.ne    1f
    cbnz    x0, 1f
    cbnz    x1, 1f
    cbnz    w2, 1f
    mov     w9, #144            // size_of_opaque_state (Linux の struct vgetrandom_state)
    str     w9, [x3]
    mov     w9, #3              // PROT_READ | PROT_WRITE
    str     w9, [x3, #4]
    mov     w9, #0x28           // MAP_DROPPABLE | MAP_ANONYMOUS
    str     w9, [x3, #8]
    mov     x9, #12
2:  str     wzr, [x3, x9]       // reserved[13]
    add     x9, x9, #4
    cmp     x9, #64
    b.lo    2b
    mov     x0, #0
    ret
1:  and     x9, x3, #0xfff
    add     x9, x9, #144
    cmp     x9, #0x1000
    b.hi    3f
    mov     x8, #278            // getrandom
    svc     #0
    ret
3:  mov     x0, #-14            // EFAULT
    ret
// int __kernel_gettimeofday(struct timeval *tv, struct timezone *tz): tz があればシステムコール
.global vdso_gettimeofday
vdso_gettimeofday:
    cbnz    x1, 8f
    cbz     x0, 7f
    mov     x16, x30
    bl      vdso_now
    mov     x30, x16
    tbnz    x12, #63, 8f        // 壁の時計の差が負: システムコールで
    lsr     x15, x12, #30       // 差の秒
    add     x13, x13, x15
    and     x12, x12, #0x3fffffff   // 差の ns
    add     x14, x14, x12
    movz    x15, #0xca00
    movk    x15, #0x3b9a, lsl #16   // 1e9
    cmp     x14, x15
    b.lo    6f
    sub     x14, x14, x15
    add     x13, x13, #1
6:  mov     x15, #1000
    udiv    x14, x14, x15       // µs
    stp     x13, x14, [x0]
7:  mov     x0, #0
    ret
8:  mov     x8, #169            // gettimeofday
    svc     #0
    ret
// int __kernel_clock_gettime(clockid_t clk, struct timespec *ts)
.global vdso_clock_gettime
vdso_clock_gettime:
    cmp     x0, #7
    b.hi    9f
    // 0 REALTIME, 1 MONOTONIC, 4 MONOTONIC_RAW, 5 REALTIME_COARSE, 6 MONOTONIC_COARSE, 7 BOOTTIME
    mov     x2, #1
    lsl     x2, x2, x0
    mov     x3, #0xf3
    tst     x2, x3
    b.eq    9f
    mov     x16, x30
    mov     x3, #0x60
    tst     x2, x3
    b.ne    3f
    bl      vdso_now
    b       4f
3:  bl      vdso_tick
4:  mov     x30, x16
    cmp     x0, #0
    b.eq    1f
    cmp     x0, #5
    b.ne    2f
1:  tbnz    x12, #63, 9f        // 壁の時計の差が負: システムコールで
    lsr     x15, x12, #30       // 差の秒
    add     x13, x13, x15
    and     x12, x12, #0x3fffffff   // 差の ns
    add     x14, x14, x12
    movz    x15, #0xca00
    movk    x15, #0x3b9a, lsl #16   // 1e9
    cmp     x14, x15
    b.lo    2f
    sub     x14, x14, x15
    add     x13, x13, #1
2:  stp     x13, x14, [x1]
    mov     x0, #0
    ret
9:  mov     x8, #113            // clock_gettime
    svc     #0
    ret
// 起動からの秒 (x13) と ns (x14)、壁の時計との差 (x12: 秒 << 30 | ns、負なら最上位のビット)。x9 から x15 だけを使う
.global vdso_now
vdso_now:
    adr     x9, vdso_now
    and     x9, x9, #0xfffffffffffff000
    sub     x9, x9, #0x1000         // vDSO のすぐ前のページ (vvar)
    isb
    mrs     x10, cntvct_el0
    ldr     x11, [x9]           // 周波数
    ldr     x12, [x9, #8]       // 壁の時計との差 (秒 << 30 | ns)
    udiv    x13, x10, x11       // 秒 = cnt / f
    msub    x14, x13, x11, x10  // 余り
    movz    x15, #0xca00
    movk    x15, #0x3b9a, lsl #16   // 1e9
    mul     x14, x14, x15
    udiv    x14, x14, x11       // ns = 余り * 1e9 / f
    ret
// 同じものを、さいごの tick の時刻 (timer.rs の COARSE) で: 粗い時計。ファイルの時刻と同じ細かさ
vdso_tick:
    adr     x9, vdso_tick
    and     x9, x9, #0xfffffffffffff000
    sub     x9, x9, #0x1000
    add     x10, x9, #24
    ldar    x10, [x10]          // (このあとのシステムコールが読む COARSE は、これより古くない)
    ldr     x12, [x9, #8]
    movz    x15, #0xca00
    movk    x15, #0x3b9a, lsl #16   // 1e9
    udiv    x13, x10, x15
    msub    x14, x13, x15, x10
    ret
.global vdso_code_end
vdso_code_end:
"#
);

unsafe extern "C" {
    static vdso_code_start: u8;
    static vdso_code_end: u8;
    static vdso_getres: u8;
    static vdso_sigtramp: u8;
    static vdso_getrandom: u8;
    static vdso_gettimeofday: u8;
    static vdso_clock_gettime: u8;
    static vdso_now: u8;
}

/// vDSO の中での場所 (コードの先頭から)
fn code_off(sym: *const u8) -> usize {
    sym as usize - (&raw const vdso_code_start) as usize
}

/// シグナルのハンドラの戻り先 (SA_RESTORER がないとき): vDSO の __kernel_rt_sigreturn (vDSO がなければ None)
pub fn sigtramp() -> Option<u64> {
    let vdso = crate::proc::current().mm().vdso;
    (vdso != 0).then(|| (vdso + TEXT + code_off(&raw const vdso_sigtramp)) as u64)
}

/// コードの場所 (ページの中)
const TEXT: usize = 0x400;
/// 名前の版 (Linux の arm64 の vDSO のもの)
const VERSION: &[u8] = b"LINUX_2.6.39";

/// vvar の 8 バイト目: 壁の時計と起動からの時計の差を、秒 (上の 34 ビット) と ns (下の 30 ビット) にして 1 語で (読む
/// 途中で変わっても、ちぐはぐにならない)。差が負なら最上位のビットだけ (vDSO はシステムコールへ)
fn pack_real(off: u64) -> u64 {
    if (off as i64) < 0 { 1 << 63 } else { (off / 1_000_000_000) << 30 | off % 1_000_000_000 }
}

/// 壁の時計を合わせたとき (timer::set_realtime): vvar の差を書きかえる
pub fn set_real_off(off: u64) {
    vdsoelf::set_word(1, pack_real(off));
}

/// robust な futex を放すところ (x86_64 の vdso.rs) は、arm64 の vDSO にはない (Linux 7.4 も)
pub fn unlocking(_tf: &crate::trap::TrapFrame, _vdso: usize) -> Option<(usize, bool)> {
    None
}

/// 起動のときに 1 回 (timer::init のあと)
pub fn init() {
    let (start, end) = (&raw const vdso_code_start as usize, &raw const vdso_code_end as usize);
    let code = unsafe { core::slice::from_raw_parts(start as *const u8, end - start) };
    let at = [&raw const vdso_getres, &raw const vdso_sigtramp, &raw const vdso_getrandom, &raw const vdso_gettimeofday, &raw const vdso_clock_gettime, &raw const vdso_now].map(code_off);
    // 並びは Linux の arm64 の vDSO と同じ
    let names: [(&[u8], u8); 5] =
        [(b"__kernel_clock_getres", 0x12), (b"__kernel_rt_sigreturn", 0x10), (b"__kernel_getrandom", 0x12), (b"__kernel_gettimeofday", 0x12), (b"__kernel_clock_gettime", 0x12)];
    let syms: [Sym; 5] = core::array::from_fn(|i| Sym { name: names[i].0, off: at[i], size: at[i + 1] - at[i], info: names[i].1 });
    let page = vdsoelf::build(183, VERSION, TEXT, code, &syms);
    // 命令として読めるように、キャッシュを掃き出す
    let mut a = page as usize;
    while a < page as usize + PGSIZE {
        unsafe { core::arch::asm!("dc cvau, {0}", "ic ivau, {0}", in(reg) a) };
        a += 64;
    }
    unsafe { core::arch::asm!("dsb ish", "isb") };
    vdsoelf::start(page, &[crate::timer::freq(), pack_real(crate::timer::real_off()), 0, crate::timer::coarse_uptime_ns()]);
}

/// EL0 からタイマのカウンタを読めるようにする (CPU ごと)。あわせて、wfe で待つ CPU を 0.1 ms ほどごとに起こす (Linux の
/// arch_timer_configure_evtstream): 起こし忘れがあっても進み、終わらない待ちを数えられる (lastwords::Wait)
pub fn allow_counter() {
    // EL0PCTEN と EL0VCTEN (物理と仮想のカウンタ)、EVNTEN と EVNTI (カウンタのこのビットが変わるたびに)
    let bit = (crate::timer::freq() / 10_000).max(2).ilog2().saturating_sub(1).min(15) as u64;
    unsafe { core::arch::asm!("msr cntkctl_el1, {}", "isb", in(reg) 3 | 1 << 2 | bit << 4) };
}
