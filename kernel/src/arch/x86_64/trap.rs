// 例外と割り込みの入口 (IDT)、システムコールの入口 (SYSCALL)、ユーザーへの帰り道。CPU ごとの GDT と TSS もここ
//
// GS: ユーザーのあいだはユーザーのもの、カーネルのあいだは PerCpu を指す (入口と出口で swapgs)
use super::cpuvuln::{self, Site};
use super::cpu::{MSR_CSTAR, MSR_FMASK, MSR_GS_BASE, MSR_KERNEL_GS_BASE, MSR_LSTAR, MSR_STAR, cpuid, has_leaf, wrmsr};
use crate::entry::Event;
use crate::smp::MAXCPU;
use crate::{proc, signal};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// セグメントのセレクタ (Linux と同じ番号: ユーザーの CS と SS は見える)
const KERNEL_CS: u64 = 0x10;
pub const USER_DS: u64 = 0x2b;
pub const USER_CS: u64 = 0x33;
const TSS_SEL: u16 = 0x40;

/// ユーザーが変えてよい RFLAGS: CF PF AF ZF SF TF DF OF RF AC (Linux の FIX_EFLAGS)
pub const FLAGS_USER: u64 = 0x50dd5;
/// いつもの RFLAGS: 1 ビットめ (いつも 1) と IF
const FLAGS_FIXED: u64 = 0x202;

/// システムコールで入った印 (vec。例外と割り込みは 0〜255)
const VEC_SYSCALL: u64 = 0x100;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct TrapFrame {
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub rbp: u64,
    pub rbx: u64,
    pub r11: u64,
    pub r10: u64,
    pub r9: u64,
    pub r8: u64,
    pub rax: u64,
    pub rcx: u64,
    pub rdx: u64,
    pub rsi: u64,
    pub rdi: u64,
    /// 来たもの (ベクタか VEC_SYSCALL)
    pub vec: u64,
    /// システムコールの番号 (orig_rax)。例外ではエラーコード
    pub orig: u64,
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
    pub rsp: u64,
    pub ss: u64,
}

const FRAME: usize = core::mem::size_of::<TrapFrame>();

impl TrapFrame {
    pub const fn zeroed() -> Self {
        Self {
            r15: 0,
            r14: 0,
            r13: 0,
            r12: 0,
            rbp: 0,
            rbx: 0,
            r11: 0,
            r10: 0,
            r9: 0,
            r8: 0,
            rax: 0,
            rcx: 0,
            rdx: 0,
            rsi: 0,
            rdi: 0,
            vec: 0,
            orig: 0,
            rip: 0,
            cs: USER_CS,
            rflags: FLAGS_FIXED,
            rsp: 0,
            ss: USER_DS,
        }
    }

    /// exec のあと: ほかのレジスタは 0 で、entry からユーザーで走る。システムコールの番号はのこす (tracer が PTRACE_EVENT_EXEC と
    /// 出口の止まりで、execve だと見わける: Linux の start_thread も orig_ax はそのまま)
    pub fn start_user(&mut self, entry: u64, sp: u64) {
        let (vec, orig) = (self.vec, self.orig);
        *self = Self::zeroed();
        (self.vec, self.orig) = (vec, orig);
        (self.rip, self.rsp) = (entry, sp);
    }

    /// もどったら、割り込みを止めたままにする (RFLAGS の IF)
    pub fn mask_irqs(&mut self) {
        self.rflags &= !(1 << 9);
    }

    /// システムコールの番号 (入ったときの rax)
    #[inline(always)]
    // [lockless]
    pub fn sysno(&self) -> u64 {
        self.orig
    }

    /// システムコールで入ったか (orig は番号。でなければエラーコード)
    pub fn from_syscall(&self) -> bool {
        self.vec == VEC_SYSCALL
    }

    /// システムコールの i 番めの引数 (rdi、rsi、rdx、r10、r8、r9)
    #[inline(always)]
    pub fn arg(&self, i: usize) -> u64 {
        self.args()[i]
    }

    /// システムコールの 6 つの引数
    #[inline(always)]
    // [lockless]
    pub fn args(&self) -> [u64; 6] {
        [self.rdi, self.rsi, self.rdx, self.r10, self.r8, self.r9]
    }

    /// 引数を変える (ptrace の SET_SYSCALL_INFO)
    pub fn set_args(&mut self, a: [u64; 6]) {
        [self.rdi, self.rsi, self.rdx, self.r10, self.r8, self.r9] = a;
    }

    /// システムコールの戻り値 (rax)
    #[inline(always)]
    pub fn ret(&self) -> u64 {
        self.rax
    }

    #[inline(always)]
    // [lockless]
    pub fn set_ret(&mut self, v: u64) {
        self.rax = v;
    }

    /// 番号と 1 つめの引数を置く (lockstat.rs の bench)
    #[inline(always)]
    pub fn set_syscall(&mut self, nr: u64, a0: u64) {
        self.orig = nr;
        self.rdi = a0;
    }

    /// 割りこまれたシステムコールを、もう一度 (syscall の命令 (2 バイト) へ戻る。引数は残っていて、rax だけ番号に)
    pub fn restart_syscall(&mut self, _orig: u64) {
        self.rip -= 2;
        self.rax = self.orig;
    }

    /// ユーザーの pc
    #[inline(always)]
    // [lockless]
    pub fn pc(&self) -> u64 {
        self.rip
    }

    #[inline(always)]
    // [lockless]
    pub fn set_pc(&mut self, v: u64) {
        self.rip = v;
    }

    /// ユーザーの sp
    #[inline(always)]
    pub fn sp(&self) -> u64 {
        self.rsp
    }

    #[inline(always)]
    pub fn set_sp(&mut self, v: u64) {
        self.rsp = v;
    }

    /// フレームポインタ (rbp)。[fp] = 前の fp、[fp + 8] = 戻り先
    pub fn fp(&self) -> u64 {
        self.rbp
    }

    /// 戻り先のレジスタ (x86 はスタックに積む)
    pub fn lr(&self) -> Option<u64> {
        None
    }
}

core::arch::global_asm!(
    r#"
// ぜい弱性の手当てで書きかえるところ (cpuvuln.rs の patch)。はじめは何もしない命令で、(番地、種類) を .patch に
.macro PATCH_AT kind
    .pushsection .patch, "a"
    .balign 8
    .quad   772b
    .quad   \kind
    .popsection
.endm
.macro FENCE_SWAPGS
772:.byte   0x0f, 0x1f, 0x00
    PATCH_AT {p_fence}
.endm
// ユーザーから入ったら、はじめの ret より前に (スタックが要る)
.macro UNTRAIN_RET
772:.byte   0x0f, 0x1f, 0x44, 0x00, 0x00
    PATCH_AT {p_untrain}
.endm
// ZF がかわる
.macro CLEAR_CPU_BUFFERS
772:.byte   0x0f, 0x1f, 0x80, 0x00, 0x00, 0x00, 0x00
    PATCH_AT {p_verw}
.endm
// KPTI (pti.rs) のときだけのところと、そうでないときだけのところ。要らないほうは、起動のときに跳びこす形に書きかえる
.macro PTI_ONLY
776:
.endm
.macro PTI_END kind={p_pti}
777:.pushsection .patch, "a"
    .balign 8
    .quad   776b
    .long   \kind
    .long   777b - 776b
    .popsection
.endm
// この先、ユーザーの表で走る。rsp を使う (頼みがあれば、ユーザーの TLB を消して。つぎは消さない)
.macro USER_CR3
    mov     rsp, gs:[{next}]
    mov     cr3, rsp
    mov     rsp, gs:[{ucr3}]
    mov     gs:[{next}], rsp
.endm

// KPTI のときは、ここだけがユーザーの表にも写っている (kernel.ld が、ページにそろえて 1 つに置く): カーネルの表にするまでと、ユーザーの
// 表にしてからは、この中と PerCpu と IST のスタックだけを使う
.section .entry.text, "ax"
// 例外と割り込み: ベクタごとの 16 バイト。CPU がエラーコードを積まないものは 0 を積んで形をそろえる
.balign 16
.global trap_stubs
trap_stubs:
.set vec, 0
.rept 256
    .balign 16
    .if vec == 8 || (vec >= 10 && vec <= 14) || vec == 17 || vec == 21 || vec == 29 || vec == 30
    .else
    push    0
    .endif
    push    vec
    .if vec == 2 || vec == 8 || vec == 18
    jmp     trap_ist
    .elseif vec == 1
    jmp     trap_db
    .else
    jmp     trap_common
    .endif
    .set vec, vec + 1
.endr

.macro PUSH_REGS
    push    rdi
    push    rsi
    push    rdx
    push    rcx
    push    rax
    push    r8
    push    r9
    push    r10
    push    r11
    push    rbx
    push    rbp
    push    r12
    push    r13
    push    r14
    push    r15
.endm

// 積んだあとは、ユーザーの値を投機にも使わせない (Linux の PUSH_AND_CLEAR_REGS)。rbp は、カーネルの中から来たときは
// バックトレースがたどるので残す
.macro CLEAR_REGS
    xor     esi, esi
    xor     edx, edx
    xor     ecx, ecx
    xor     eax, eax
    xor     r8d, r8d
    xor     r9d, r9d
    xor     r10d, r10d
    xor     r11d, r11d
    xor     ebx, ebx
    xor     r12d, r12d
    xor     r13d, r13d
    xor     r14d, r14d
    xor     r15d, r15d
.endm

.macro POP_REGS
    pop     r15
    pop     r14
    pop     r13
    pop     r12
    pop     rbp
    pop     rbx
    pop     r11
    pop     r10
    pop     r9
    pop     r8
    pop     rax
    pop     rcx
    pop     rdx
    pop     rsi
    pop     rdi
.endm

.balign 16
trap_common:
    cld
    test    byte ptr [rsp + 24], 3
    jz      1f
    swapgs
    FENCE_SWAPGS
    mov     qword ptr gs:[{user}], 0
    PTI_ONLY
    // 積まれたのは PerCpu の中の入口のスタック。カーネルの表にして、プロセスのスタックへ写す
    mov     gs:[{scratch}], rdi
    mov     rdi, gs:[{kcr3}]
    mov     cr3, rdi
    mov     rdi, rsp
    mov     rsp, gs:[{kstack}]
    push    [rdi + 48]
    push    [rdi + 40]
    push    [rdi + 32]
    push    [rdi + 24]
    push    [rdi + 16]
    push    [rdi + 8]
    push    [rdi]
    mov     rdi, gs:[{scratch}]
    PTI_END
    PUSH_REGS
    CLEAR_REGS
    xor     ebp, ebp
    UNTRAIN_RET
    jmp     2f
1:  FENCE_SWAPGS
    PUSH_REGS
    CLEAR_REGS
2:  mov     rdi, rsp
    call    trap_handler
    jmp     trap_ret

// 別のスタック (IST) で来るもの (NMI、ダブルフォルト、マシンチェック): どこで来たかわからず GS も信じられないので、
// スタックの天辺に置いてある PerCpu の番地を使う。もどらない
trap_ist:
    cld
    PUSH_REGS
    mov     rax, rsp
    or      rax, {ist_mask}
    mov     rax, [rax - 15]
    mov     rdx, rax
    shr     rdx, 32
    mov     ecx, {gs_base}
    wrmsr
    PTI_ONLY
    mov     rax, gs:[{kcr3}]
    mov     cr3, rax
    PTI_END
    mov     rdi, rsp
    call    trap_fatal
2:  hlt
    jmp     2b

// #DB も別のスタック (IST) で来る。カーネルの中で来るのは、ユーザーが mov ss で見張っている番地を読んだすぐあとに syscall や int3 を
// したとき (#DB は次の命令のあとまで待つので、入口の 1 命令めで来る。GS も rsp もまだユーザーのもの: CVE-2018-8897)。そのとき
// は GS もメモリも使わず、DR6 をはじめの値に、TF を落として、なかったことにして戻る。ユーザーからなら、プロセスのスタックへ写して
// ほかの例外と同じに。#DB の入口の 1 命令めでまた #DB が来たら (QEMU の TCG は、1 命令ずつと見張りの番地がいっしょに当たるとこう
// なる)、同じスタックの天辺に上書きされて、ユーザーの rip と rsp はもうない: 戻ると永遠にくりかえすので、そのプロセスを終わらせる
// (エラーコードを 1 に: exception)
trap_db:
    test    byte ptr [rsp + 24], 3
    jnz     1f
    push    rax
    mov     eax, 0xffff0ff0
    mov     dr6, rax
    lea     rax, [rip + trap_stubs + 16]
    neg     rax
    add     rax, [rsp + 24]
    cmp     rax, 16
    pop     rax
    jb      2f
    and     qword ptr [rsp + 32], -0x101
    add     rsp, 16
    iretq
2:  mov     qword ptr [rsp + 8], 1
    mov     qword ptr [rsp + 16], 0
    mov     qword ptr [rsp + 24], {user_cs}
    mov     qword ptr [rsp + 32], 0x202
    mov     qword ptr [rsp + 40], 0
    mov     qword ptr [rsp + 48], {user_ds}
1:  cld
    swapgs
    FENCE_SWAPGS
    mov     qword ptr gs:[{user}], 0
    mov     gs:[{scratch}], rdi
    PTI_ONLY
    mov     rdi, gs:[{kcr3}]
    mov     cr3, rdi
    PTI_END
    mov     rdi, rsp
    mov     rsp, gs:[{kstack}]
    push    [rdi + 48]
    push    [rdi + 40]
    push    [rdi + 32]
    push    [rdi + 24]
    push    [rdi + 16]
    push    [rdi + 8]
    push    [rdi]
    mov     rdi, gs:[{scratch}]
    PUSH_REGS
    CLEAR_REGS
    xor     ebp, ebp
    UNTRAIN_RET
    mov     rdi, rsp
    call    trap_handler
    jmp     trap_ret

// システムコール: rcx = 戻り先、r11 = RFLAGS。割り込みは FMASK が止めている
.balign 16
syscall_entry:
    swapgs
    mov     qword ptr gs:[{user}], 0
    mov     gs:[{scratch}], rsp
    PTI_ONLY
    mov     rsp, gs:[{kcr3}]
    mov     cr3, rsp
    PTI_END
    mov     rsp, gs:[{kstack}]
    push    {user_ds}
    push    gs:[{scratch}]
    push    r11
    push    {user_cs}
    push    rcx
    push    rax
    push    {vec_syscall}
    PUSH_REGS
    CLEAR_REGS
    xor     ebp, ebp
    UNTRAIN_RET
    mov     rdi, rsp
    call    trap_syscall
    // そのまま trap_ret へ

// TrapFrame を戻して帰る (rsp = TrapFrame)。ユーザーへ帰るときは、次に入ってくるスタックをここ (TrapFrame の上) に
.global trap_ret
trap_ret:
    test    byte ptr [rsp + {cs}], 3
    jz      3f
    lea     rax, [rsp + {frame}]
    mov     gs:[{kstack}], rax
    PTI_ONLY
    mov     gs:[{rsp0}], rax
    PTI_END {p_nopti}
    // ここからユーザーにいることにして、TLB を消す頼みがたまっていれば、消してから (smpboot.rs の shootdown)
    mov     ecx, 1
    xchg    gs:[{user}], rcx
    mov     rcx, gs:[{need}]
    cmp     rcx, gs:[{done}]
    je      4f
    // 頼みが少しのページだけなら、それだけを。0 は、だれかが先に取った (そのあとの頼みかもしれない): みな消す
    xor     eax, eax
    xchg    gs:[{pages}], rax
    test    rax, rax
    jle     5f
    movzx   edx, al
    shr     rax, 8
    shl     rax, 12
6:  invlpg  [rax]
    add     rax, 4096
    dec     edx
    jnz     6b
    jmp     7f
5:  mov     rdx, cr3
    mov     cr3, rdx
    PTI_ONLY
    mov     rdx, gs:[{ucr3}]
    btr     rdx, 63
    mov     gs:[{next}], rdx
    PTI_END
7:  mov     gs:[{done}], rcx
4:  // 48 ビットの決まりから外れた戻り先 (sigreturn や tracer が書ける) は、カーネルの中で落ちる (sysret も iretq も)。
    // ユーザーの番地の上限のページ (なにも写らない) にして、ユーザーのフォルトにする
    mov     rcx, [rsp + {rip}]
    mov     rdx, rcx
    shr     rdx, 47
    jz      1f
    mov     rcx, {maxva}
    mov     [rsp + {rip}], rcx
1:  // システムコールから変わっていなければ sysret で
    cmp     rcx, [rsp + {rcx}]
    jne     2f
    mov     r11, [rsp + {rflags}]
    cmp     r11, [rsp + {r11}]
    jne     2f
    test    r11, 0x10100
    jnz     2f
    cmp     qword ptr [rsp + {vec}], {vec_syscall}
    jne     2f
    POP_REGS
    mov     rsp, [rsp + 40]
    PTI_ONLY
    mov     gs:[{scratch}], rsp
    USER_CR3
    mov     rsp, gs:[{scratch}]
    PTI_END
    swapgs
    CLEAR_CPU_BUFFERS
    sysretq
2:  PTI_ONLY
    // iretq の読む 5 つを、入口のスタックへ
    mov     rdx, gs:[{estack}]
    mov     rax, [rsp + {rip}]
    mov     [rdx - 40], rax
    mov     rax, [rsp + {cs}]
    mov     [rdx - 32], rax
    mov     rax, [rsp + {rflags}]
    mov     [rdx - 24], rax
    mov     rax, [rsp + {rsp}]
    mov     [rdx - 16], rax
    mov     rax, [rsp + {ss}]
    mov     [rdx - 8], rax
    PTI_END
    POP_REGS
    add     rsp, 16
    PTI_ONLY
    USER_CR3
    mov     rsp, gs:[{estack}]
    sub     rsp, 40
    PTI_END
    swapgs
    CLEAR_CPU_BUFFERS
    iretq
3:  POP_REGS
    add     rsp, 16
    iretq

// VERW の読むセレクタ (ユーザーの表にしてからも読む)
.balign 8
.global verw_sel
verw_sel:
    .short  0x18
"#,
    kcr3 = const core::mem::offset_of!(PerCpu, kcr3),
    ucr3 = const core::mem::offset_of!(PerCpu, ucr3),
    next = const core::mem::offset_of!(PerCpu, next),
    estack = const core::mem::offset_of!(PerCpu, estack),
    rsp = const core::mem::offset_of!(TrapFrame, rsp),
    ss = const core::mem::offset_of!(TrapFrame, ss),
    p_pti = const Site::Pti as u32,
    p_nopti = const Site::NoPti as u32,
    user = const core::mem::offset_of!(PerCpu, tlb) + core::mem::offset_of!(Tlb, user),
    need = const core::mem::offset_of!(PerCpu, tlb) + core::mem::offset_of!(Tlb, need),
    done = const core::mem::offset_of!(PerCpu, tlb) + core::mem::offset_of!(Tlb, done),
    pages = const core::mem::offset_of!(PerCpu, tlb) + core::mem::offset_of!(Tlb, pages),
    ist_mask = const IST_SIZE - 1,
    gs_base = const MSR_GS_BASE,
    scratch = const core::mem::offset_of!(PerCpu, scratch),
    kstack = const core::mem::offset_of!(PerCpu, kstack),
    rsp0 = const core::mem::offset_of!(PerCpu, tss) + 4,
    user_ds = const USER_DS,
    user_cs = const USER_CS,
    vec_syscall = const VEC_SYSCALL,
    frame = const FRAME,
    cs = const core::mem::offset_of!(TrapFrame, cs),
    rip = const core::mem::offset_of!(TrapFrame, rip),
    rcx = const core::mem::offset_of!(TrapFrame, rcx),
    r11 = const core::mem::offset_of!(TrapFrame, r11),
    rflags = const core::mem::offset_of!(TrapFrame, rflags),
    vec = const core::mem::offset_of!(TrapFrame, vec),
    maxva = const super::paging::MAXVA,
    p_fence = const Site::Fence as u64,
    p_untrain = const Site::Untrain as u64,
    p_verw = const Site::Verw as u64,
);

/// CPU ごとのもの。カーネルのあいだの GS が指す (asm が offset_of! で読む)。KPTI のときはユーザーの表にも写すので、ページを分ける
/// (秘密は置かない)
#[repr(C, align(4096))]
struct PerCpu {
    /// CPU の番号 (cpu.rs の cpu_id が gs:[0] で読む)
    id: usize,
    /// ユーザーから入ったときのスタック (いまのプロセスの TrapFrame のすぐ上)
    kstack: usize,
    /// システムコールの入口で、ユーザーの rsp を置くところ
    scratch: usize,
    /// いま来ている割り込みのベクタ (irq.rs の claim)
    vec: usize,
    tlb: Tlb,
    /// TSS (rsp0 は 4 バイトめ、ist1 は 36 バイトめから)
    tss: Tss,
    gdt: [u64; 10],
    /// KPTI (pti.rs): カーネルの表の CR3、ユーザーの表の CR3 (TLB を消さない形)、つぎにユーザーへ戻るときの CR3 (消すなら、その形)
    kcr3: AtomicU64,
    ucr3: AtomicU64,
    next: AtomicU64,
    /// 入口のスタックと、その天辺の番地
    estack: usize,
    stack: EntryStack,
}

/// KPTI のとき、ユーザーから来た例外と割り込みを CPU が積むところ (7 語) と、iretq の読むところ (5 語)
#[repr(C, align(16))]
struct EntryStack([u64; 16]);

/// TLB を消す頼み (smpboot.rs の shootdown)
#[repr(C)]
pub struct Tlb {
    /// ユーザーで走っているか (入口と出口で)
    pub user: AtomicU64,
    /// 頼まれた番号と、消し終わった番号。ちがえば、ユーザーへ戻る前に消す
    pub need: AtomicU64,
    pub done: AtomicU64,
    /// たまっている頼みのページ (smpboot::pages の値)。need を増やす前に書き、need を読んだあとで取る
    pub pages: AtomicU64,
}

#[repr(C, packed(4))]
struct Tss {
    _r0: u32,
    rsp: [u64; 3],
    _r1: u64,
    ist: [u64; 7],
    _r2: u64,
    _r3: u16,
    iomap: u16,
}

static PERCPU: crate::cell::Raw<[PerCpu; MAXCPU]> = crate::cell::Raw::new(
    [const { PerCpu { id: 0, kstack: 0, scratch: 0, vec: 0, tlb: Tlb { user: AtomicU64::new(0), need: AtomicU64::new(0), done: AtomicU64::new(0), pages: AtomicU64::new(0) }, tss: Tss { _r0: 0, rsp: [0; 3], _r1: 0, ist: [0; 7], _r2: 0, _r3: 0, iomap: 104 }, gdt: [0; 10], kcr3: AtomicU64::new(0), ucr3: AtomicU64::new(0), next: AtomicU64::new(0), estack: 0, stack: EntryStack([0; 16]) } }; MAXCPU],
);

/// 別のスタック (IST): CPU ごとに、ダブルフォルト (カーネルのスタックのあふれ)、NMI、マシンチェック、#DB
const IST_SIZE: usize = 8 * 1024;
const ISTS: usize = 4;
#[repr(C, align(8192))]
struct IstStacks([[[u8; IST_SIZE]; ISTS]; MAXCPU]);
static IST_STACKS: crate::cell::Raw<IstStacks> = crate::cell::Raw::new(IstStacks([[[0; IST_SIZE]; ISTS]; MAXCPU]));

#[repr(C, align(4096))]
struct Idt([[u64; 2]; 256]);
static IDT: crate::cell::Raw<Idt> = crate::cell::Raw::new(Idt([[0; 2]; 256]));

/// SMAP を使っているか (入るたびに AC を落とす)
static SMAP: AtomicBool = AtomicBool::new(false);

unsafe extern "C" {
    static trap_stubs: u8;
    #[link_name = "syscall_entry"]
    fn entry_asm();
}

/// cpu 番めの CPU の、TLB を消す頼み
// [lockless]
pub fn tlb(cpu: usize) -> &'static Tlb {
    unsafe { &(*PERCPU.ptr())[cpu].tlb }
}

/// cpu 番めの CPU の、KPTI の CR3 (カーネル、ユーザー、つぎにユーザーへ戻るとき)
// [lockless]
pub fn cr3s(cpu: usize) -> (&'static AtomicU64, &'static AtomicU64, &'static AtomicU64) {
    let p = unsafe { &(*PERCPU.ptr())[cpu] };
    (&p.kcr3, &p.ucr3, &p.next)
}

/// KPTI: ユーザーから来た例外と割り込みを、入口のスタックに積ませる (呼んだ CPU に)
pub fn use_entry_stack(cpu: usize) {
    let p = unsafe { &mut (*PERCPU.ptr())[cpu] };
    p.estack = &raw const p.stack as usize + core::mem::size_of::<EntryStack>();
    p.tss.rsp[0] = p.estack as u64;
}

/// KPTI のとき、ユーザーの表にも写すところ: (はじめ、長さ、書けるか。書けないものは、コードの 1 つめのほかは実行しない)
pub fn shared() -> [(usize, usize, bool); 4] {
    unsafe extern "C" {
        static _entry_start: u8;
        static _entry_end: u8;
    }
    let text = &raw const _entry_start as usize;
    [
        (text, &raw const _entry_end as usize - text, false),
        (IDT.ptr() as usize, core::mem::size_of::<Idt>(), false),
        (PERCPU.ptr() as usize, core::mem::size_of::<[PerCpu; MAXCPU]>(), true),
        (IST_STACKS.ptr() as usize, core::mem::size_of::<IstStacks>(), true),
    ]
}

/// cpu 番めの CPU (呼んだ CPU) の GDT、TSS、IDT、GS、SYSCALL
pub fn init_cpu(cpu: usize) {
    let p = unsafe { &mut (*PERCPU.ptr())[cpu] };
    let at = p as *mut PerCpu as u64;
    p.id = cpu;
    // pti.rs が決めるまでに trap_ist が来ても、字を出せるように
    let cr3: u64;
    unsafe { core::arch::asm!("mov {}, cr3", out(reg) cr3, options(nomem, nostack, preserves_flags)) };
    p.kcr3.store(cr3, Ordering::Relaxed);
    let stacks = IST_STACKS.ptr() as u64 + (cpu * ISTS * IST_SIZE) as u64;
    for k in 0..ISTS {
        let top = stacks + ((k + 1) * IST_SIZE) as u64;
        unsafe { *((top - 16) as *mut u64) = at };
        p.tss.ist[k as usize] = top - 16;
    }
    let tss = &raw const p.tss as u64;
    p.gdt = [
        0,
        0x00cf_9b00_0000_ffff, // 0x08: 32 ビットのカーネル (使わない)
        0x00af_9b00_0000_ffff, // 0x10: カーネルのコード
        0x00cf_9300_0000_ffff, // 0x18: カーネルのデータ
        0x00cf_fb00_0000_ffff, // 0x20: 32 ビットのユーザー (使わない。sysret の決まりの並び)
        0x00cf_f300_0000_ffff, // 0x28: ユーザーのデータ
        0x00af_fb00_0000_ffff, // 0x30: ユーザーのコード
        0,
        103 | (tss & 0xff_ffff) << 16 | 0x89 << 40 | (tss >> 24 & 0xff) << 56, // 0x40: TSS
        tss >> 32,
    ];
    if cpu == 0 {
        let idt = unsafe { &mut (*IDT.ptr()).0 };
        for (v, e) in idt.iter_mut().enumerate() {
            let h = &raw const trap_stubs as u64 + v as u64 * 16;
            // int3 と into はユーザーからも。別のスタックは ダブルフォルト 1、NMI 2、マシンチェック 3、#DB 4
            let dpl = if v == 3 || v == 4 { 3 } else { 0 };
            let ist = match v {
                8 => 1,
                2 => 2,
                18 => 3,
                1 => 4,
                _ => 0,
            };
            *e = [h & 0xffff | KERNEL_CS << 16 | ist << 32 | (0x8e | dpl << 5) << 40 | (h >> 16 & 0xffff) << 48, h >> 32];
        }
    }
    #[repr(C, packed)]
    struct Ptr(u16, u64);
    let gdtr = Ptr(79, &raw const p.gdt as u64);
    let idtr = Ptr(4095, IDT.ptr() as u64);
    unsafe {
        core::arch::asm!(
            "lgdt [{g}]",
            "push {cs}",
            "lea {t}, [rip + 2f]",
            "push {t}",
            "retfq",
            "2:",
            "mov ds, {z:e}",
            "mov es, {z:e}",
            "mov fs, {z:e}",
            "mov gs, {z:e}",
            "mov ss, {ds:e}",
            "ltr {tss:x}",
            "lidt [{i}]",
            g = in(reg) &gdtr,
            i = in(reg) &idtr,
            cs = const KERNEL_CS,
            t = out(reg) _,
            z = in(reg) 0u32,
            ds = in(reg) 0x18u32,
            tss = in(reg) TSS_SEL,
        );
    }
    wrmsr(MSR_GS_BASE, at);
    wrmsr(MSR_KERNEL_GS_BASE, 0);
    // SYSCALL は CS 0x10 と SS 0x18、SYSRET は CS 0x33 と SS 0x2b。入るときに落とす RFLAGS は Linux と同じ
    wrmsr(MSR_STAR, KERNEL_CS << 32 | 0x23 << 48);
    wrmsr(MSR_LSTAR, entry_asm as *const () as u64);
    wrmsr(MSR_CSTAR, 0);
    wrmsr(MSR_FMASK, 0x25_7fd5);
    super::hwdebug::init_cpu();
    if has_leaf(7) && cpuid(7, 0)[1] & 1 << 20 != 0 {
        SMAP.store(true, Ordering::Relaxed);
    }
}

/// この CPU の入口 (init_cpu が、CPU の番号を決めるときに置いてある)
pub fn init() {}

/// いま来ている割り込みのベクタ
#[inline(always)]
pub fn vector() -> u32 {
    let v: usize;
    unsafe { core::arch::asm!("mov {}, gs:[{}]", out(reg) v, const core::mem::offset_of!(PerCpu, vec), options(nostack, preserves_flags, readonly)) };
    v as u32
}

pub fn intr_on() {
    unsafe { core::arch::asm!("sti") };
}

pub fn intr_off() {
    unsafe { core::arch::asm!("cli") };
}

fn cr2() -> u64 {
    let v: u64;
    unsafe { core::arch::asm!("mov {}, cr2", out(reg) v, options(nomem, nostack, preserves_flags)) };
    v
}

const PF: u64 = 14;
// #PF のエラーコード: 書こうとした、命令を取ろうとした
const PF_WRITE: u64 = 1 << 1;
const PF_EXEC: u64 = 1 << 4;

/// ユーザーの例外の info (entry.rs にわたして、exception と note_exception にもどってくる): ベクタとエラーコード (#DB は DR6 の
/// 来たもの。ほかの #DB が来る前に読む)
fn info(tf: &TrapFrame) -> u64 {
    tf.vec << 32 | if tf.vec == 1 { super::hwdebug::take_dr6() } else { tf.orig } & 0xffff_ffff
}

/// 例外と割り込み。カーネルの中の割り込みはスケジューラが割り込みを待っているとき (ロックを放している) だけ来る
#[unsafe(no_mangle)]
extern "C" fn trap_handler(tf: &mut TrapFrame) {
    if SMAP.load(Ordering::Relaxed) {
        unsafe { core::arch::asm!("clac", options(nomem, nostack)) };
    }
    let user = tf.cs & 3 != 0;
    if !user {
        cpuvuln::interrupted(tf);
    }
    let ev = match tf.vec {
        PF if user => Event::Fault { addr: cr2(), write: tf.orig & PF_WRITE != 0, exec: tf.orig & PF_EXEC != 0 },
        0..32 if user => Event::Other,
        0..32 => return kernel_exception(tf),
        // TLB を消してほしい: ユーザーへ戻るところで消す
        v if v == super::irq::TLB as u64 => {
            super::irq::count(v as u32);
            return super::irq::complete(v as u32);
        }
        v => {
            unsafe { core::arch::asm!("mov gs:[{}], {}", const core::mem::offset_of!(PerCpu, vec), in(reg) v, options(nostack, preserves_flags)) };
            Event::Irq { user }
        }
    };
    crate::entry::enter(tf, ev, info(tf));
}

#[unsafe(no_mangle)]
extern "C" fn trap_syscall(tf: &mut TrapFrame) {
    crate::entry::enter(tf, Event::Syscall, 0);
}

/// カーネルの中の例外: int3 だけ出してつづける
fn kernel_exception(tf: &mut TrapFrame) {
    if tf.vec == 3 {
        println!("trap: int3 at {:#x}", tf.rip);
        return;
    }
    if tf.vec == 13 && let Some(to) = cpuvuln::wrmsr_fixup(tf.rip) {
        tf.rip = to;
        return;
    }
    if let Some(to) = crate::entry::firmware_fault(tf.rip as usize, cr2() as usize) {
        tf.rip = to as u64;
        return;
    }
    regs(tf);
    panic!("kernel exception {} (error {:#x}) rip={:#x} cr2={:#x}", tf.vec, tf.orig, tf.rip, cr2());
}

fn regs(tf: &TrapFrame) {
    println!("rip {:016x} rsp {:016x} rflags {:08x} cs {:x}", tf.rip, tf.rsp, tf.rflags, tf.cs);
    println!("rax {:016x} rbx {:016x} rcx {:016x} rdx {:016x}", tf.rax, tf.rbx, tf.rcx, tf.rdx);
    println!("rsi {:016x} rdi {:016x} rbp {:016x} r8  {:016x}", tf.rsi, tf.rdi, tf.rbp, tf.r8);
    println!("r9  {:016x} r10 {:016x} r11 {:016x} r12 {:016x}", tf.r9, tf.r10, tf.r11, tf.r12);
    println!("r13 {:016x} r14 {:016x} r15 {:016x}", tf.r13, tf.r14, tf.r15);
}

/// 別のスタックで来たもの: 知らせて止まる
#[unsafe(no_mangle)]
extern "C" fn trap_fatal(tf: &TrapFrame) -> ! {
    use super::memlayout::{KSTACK_SIZE, KSTACK_STRIDE, KSTACK_VA, is_guard};
    if tf.vec == 2 {
        // ほかの CPU が落ちて、止まれと言っている (stop_others)
        crate::lastwords::nmi(tf.rip as usize, tf.rbp as usize);
    }
    let alone = tf.vec == 2 && super::hardlockup::fired();
    crate::lastwords::enter();
    regs(tf);
    if tf.vec == 2 {
        match proc::try_current() {
            Some(p) => println!("CPU: {} PID: {} Comm: {}", crate::smp::id(), p.pid, p.comm()),
            None => println!("CPU: {}", crate::smp::id()),
        }
        // NMI の来たところまでの道 (panic のものは、この別のスタックのものだけ)
        crate::backtrace(tf.rbp as usize);
        if crate::lastwords::asked() {
            panic!("watchdog: BUG: soft lockup at rip={:#x}", tf.rip);
        }
        if alone {
            panic!("Watchdog detected hard LOCKUP on cpu {} at rip={:#x}", crate::smp::id(), tf.rip);
        }
    }
    let a = cr2() as usize;
    if tf.vec == 8 && is_guard(a) {
        // ガード (下の同じ大きさ) は、その上のスタックのもの
        let lo = KSTACK_VA + (a - (KSTACK_VA - KSTACK_SIZE)) / KSTACK_STRIDE * KSTACK_STRIDE;
        println!("Task stack:     [{:#018x}..{:#018x}]", lo, lo + KSTACK_SIZE);
        match proc::try_current() {
            Some(p) => println!("CPU: {} PID: {} Comm: {}", crate::smp::id(), p.pid, p.comm()),
            None => println!("CPU: {}", crate::smp::id()),
        }
        panic!("kernel stack overflow");
    }
    panic!("{} at rip={:#x} cr2={:#x}", match tf.vec { 2 => "NMI", 8 => "double fault", _ => "machine check" }, tf.rip, a);
}

/// ユーザーの例外のうち、システムコールでもページのフォルトでもないもの (entry.rs から): シグナルにするなら
/// (番号、si_code、番地)。片づけたか、自分でシグナルを置いたなら None (Linux の arch/x86/kernel/traps.c)
pub fn exception(tf: &mut TrapFrame, info: u64) -> Option<(i32, i32, u64)> {
    const SI_KERNEL: i32 = 0x80;
    Some(match info >> 32 {
        // 0 で割った、あふれた: FPE_INTDIV
        0 => (signal::SIGFPE, 1, tf.rip),
        1 => {
            if tf.orig == 1 {
                // 記録が上書きされた (trap_db)
                println!("trap: nested #DB: the registers of pid {} ({}) are lost", proc::current().pid, proc::current().comm());
                proc::kill_group(proc::current().tgid, signal::SIGKILL);
                return None;
            }
            if let Some((code, addr)) = crate::hwdebug::exception(tf, info & 0xffff_ffff) {
                signal::force(signal::SIGTRAP, signal::SigInfo { code, addr, ..signal::SigInfo::ZERO });
            }
            return None;
        }
        // int3: SI_KERNEL で、番地はない
        3 => (signal::SIGTRAP, SI_KERNEL, 0),
        // ILL_ILLOPN
        6 => (signal::SIGILL, 2, tf.rip),
        // x87 と SSE の例外 (種類はまだ見ない)
        16 | 19 => (signal::SIGFPE, 0, tf.rip),
        // BUS_ADRALN
        17 => (signal::SIGBUS, 1, 0),
        // SS
        12 => (signal::SIGBUS, SI_KERNEL, 0),
        // #GP ほか: SI_KERNEL で、番地はない
        _ => (signal::SIGSEGV, SI_KERNEL, 0),
    })
}

/// 例外でシグナルになったところを覚える (signal.rs が落ちたときに書く)
pub fn note_exception(p: &mut proc::Proc, tf: &TrapFrame, info: u64, addr: u64) {
    p.last_fault = (tf.rip, addr, info >> 32);
    p.last_esr = info & 0xffff_ffff;
    p.last_lr = 0;
    p.last_regs = [tf.rax, tf.rdi, tf.rbx];
    p.last_sp = tf.rsp;
}

/// note_exception の last_regs の名前
pub const NOTE_REGS: [&str; 3] = ["rax", "rdi", "rbx"];

/// フォールトで何をしようとしたか (vector は note_exception の last_fault の 3 つめ。14 はページのフォルト): crash.rs
pub fn fault_access(vector: u64, e: u64) -> Option<&'static str> {
    (vector == 14).then(|| if e & 16 != 0 { "exec" } else if e & 2 != 0 { "write" } else { "read" })
}

/// ページのフォルトの理由: エラーコード (表にある、書いた、ユーザー、予約、命令)
pub fn fault_text(e: u64) -> Option<alloc::string::String> {
    Some(alloc::format!("error {:#x} (P {} W {} I {})", e, e & 1, e >> 1 & 1, e >> 4 & 1))
}

/// 例外の理由を読む速さを測るもの (lockstat.rs の bench): CR2
pub fn esr() -> u64 {
    cr2()
}

/// ユーザーのシステムコールの入口と同じものを、カーネルの中から呼ぶ (lockstat.rs の bench)
pub fn fake_syscall() -> u64 {
    0
}

#[inline(always)]
pub fn syscall_entry(tf: &mut TrapFrame) {
    trap_syscall(tf);
}

pub fn fake_syscall_end(_old: u64) {}
