// CPU のぜい弱性と手当て (Linux の arch/x86/kernel/cpu/bugs.c、arch/x86/lib/retpoline.S、entry_64.S)。調べて手当てするのは AMD
// (Zen から) と Intel (当たるものの決めかたは intelvuln.rs)。ほかの会社のものは、調べていないことを
// /sys/devices/system/cpu/vulnerabilities にそのまま書く
//
//   spectre_v1         ユーザーの番地は、表を引いてから物理メモリの写しのほうで触る (vm.rs の copy_in / copy_out)。入口の swapgs の
//                      うしろの lfence (AMD には要らない)、入ったときのユーザーのレジスタは 0 に (trap.rs)
//   spectre_v2         間接の呼び出しと跳びを retpoline に (bin/kernel-x86.sh で建てたもの: -Zretpoline-external-thunk)。RSB を
//                      切りかえのたびに埋める (switch.rs)。ユーザーどうしは、STIBP をいつも (使える CPU なら) と、prctl
//                      (PR_SPEC_INDIRECT_BRANCH) で頼んだものとの切りかえに IBPB。ファームウェアを呼ぶあいだは IBRS。Intel の
//                      STIBP は、prctl で頼んだスレッドだけ
//   meltdown           ユーザーで走っているあいだ、カーネルを写さない (pti.rs)
//   spec_rstack_overflow  (SRSO) Zen 3 と 4 の Safe RET: 関数から戻るところはみな __x86_return_thunk を通し
//                      (-Zfunction-return=thunk-extern)、ユーザーから入るたびに、同じ予測の場所に当たる命令でその予測を消す
//   tsa                ユーザーへ戻る前と眠る前に VERW (マイクロコードが新しければ、CPU の中のバッファを消す)
//   spec_store_bypass  prctl (PR_SPEC_STORE_BYPASS) で頼んだスレッドだけ SSBD
//   vmscape            aios は VM を動かさない (KVM がない) ので、当たる道がない
//
// 使わないところは、起動のときまで何もしない命令 (nop) のままにして、要るところだけ書きかえる (Linux の alternatives)。重いので
// (Zen 3 でシステムコール 1 回が 40 ns から 250 ns に。Linux も同じ)、Linux と同じ起動の引数で切れる: mitigations=off、
// spectre_v2=off、spec_rstack_overflow=off、tsa=off、spec_store_bypass_disable=off、mds=off、pti=off (nopti。pti=on なら、当たらない CPU でも)、nopcid
use super::cpu::{cpu_id, cpuid, has_leaf, rdmsr, wrmsr};
use super::{intelvuln, microcode, pti};
use crate::cell::Early;
use crate::smp::MAXCPU;
use alloc::string::String;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};

const MSR_SPEC_CTRL: u32 = 0x48;
const MSR_PRED_CMD: u32 = 0x49;
const MSR_AMD64_DE_CFG: u32 = 0xc001_1029;

pub const CTRL_IBRS: u64 = 1;
const CTRL_STIBP: u64 = 1 << 1;
const CTRL_SSBD: u64 = 1 << 2;
const CMD_IBPB: u64 = 1;
const CMD_SBPB: u64 = 1 << 7;

core::arch::global_asm!(
    r#"
.section .text
// コンパイラの間接の呼び出しと跳び: r11 へ (retpoline)
.balign 64, 0xcc
.global __x86_indirect_thunk_r11
__x86_indirect_thunk_r11:
    call    772f
    int3
772:mov     [rsp], r11
    jmp     __x86_return_thunk
.pushsection .patch, "a"
    .balign 8
    .quad   __x86_indirect_thunk_r11
    .quad   {p_jump}
.popsection
// 関数から戻るところ (コンパイラの ret のかわり)。Zen 3 と 4 では jmp srso_alias_return_thunk に書きかえる
.balign 64, 0xcc
.global __x86_return_thunk
__x86_return_thunk:
    ret
    int3
    .skip   6, 0xcc
.pushsection .patch, "a"
    .balign 8
    .quad   __x86_return_thunk
    .quad   {p_ret}
.popsection

// rdmsr_try(n, p): 読めたら p に書いて 0、#GP なら 1 (wrmsr_fixup)
.global rdmsr_try
rdmsr_try:
    mov     ecx, edi
.global rdmsr_try_at
rdmsr_try_at:
    rdmsr
    shl     rdx, 32
    or      rax, rdx
    mov     [rsi], rax
    xor     eax, eax
    jmp     __x86_return_thunk

// wrmsr_try(n, v): 書けたら 0、#GP なら 1 (wrmsr_fixup)
.global wrmsr_try
wrmsr_try:
    mov     ecx, edi
    mov     eax, esi
    mov     rdx, rsi
    shr     rdx, 32
.global wrmsr_try_at
wrmsr_try_at:
    wrmsr
    xor     eax, eax
    jmp     __x86_return_thunk
.global wrmsr_try_bad
wrmsr_try_bad:
    mov     eax, 1
    jmp     __x86_return_thunk

// Zen 3 と 4 の分岐の予測の表では、番地の 2、8、14、20 ビットめだけがちがう 2 つは同じところに当たる (kernel.ld がそう置く)。
// untrain のほうを走らせると、safe_ret に仕込まれていた予測が消える。safe_ret の ret は、かならず call のつぎ (ud2) と予測される
.section .rethunk.untrain, "ax"
.global srso_alias_untrain_ret
srso_alias_untrain_ret:
    .byte   0x66, 0x90
    lfence
    jmp     srso_alias_return_thunk

.section .rethunk.safe, "ax"
.global srso_alias_safe_ret
srso_alias_safe_ret:
    lea     rsp, [rsp + 8]
    ret
    int3
.global srso_alias_return_thunk
srso_alias_return_thunk:
    call    srso_alias_safe_ret
    ud2
.section .text
"#,
    p_ret = const Site::Ret as u64,
    p_jump = const Site::Jump as u64,
);

unsafe extern "C" {
    static verw_sel: u16;
    static srso_alias_untrain_ret: u8;
    static srso_alias_safe_ret: u8;
    static srso_alias_return_thunk: u8;
    static wrmsr_try_at: u8;
    static wrmsr_try_bad: u8;
    static rdmsr_try_at: u8;
    static _patch_start: [u64; 2];
    static _patch_end: [u64; 2];
    fn wrmsr_try(n: u32, v: u64) -> u32;
    fn rdmsr_try(n: u32, v: *mut u64) -> u32;
}

/// 書きかえるところの種類 (.patch に (番地、種類) で。trap.rs の PATCH_AT)
pub enum Site {
    /// 入口の swapgs のうしろ: lfence
    Fence = 1,
    /// ユーザーから入ったところ: srso_alias_untrain_ret を呼ぶ
    Untrain,
    /// ユーザーへ戻るところ: verw
    Verw,
    /// __x86_return_thunk: srso_alias_return_thunk へ
    Ret,
    /// __x86_indirect_thunk_r11: retpoline を切ったら、ただの jmp r11
    Jump,
    /// KPTI のときだけのところと、でないときだけのところ: 要らなければ、跳びこす (うしろの半分が長さ)
    Pti,
    NoPti,
}

/// 調べたことと、動いている手当て
struct Vuln {
    /// 調べた会社か
    known: bool,
    amd: bool,
    intel: Option<intelvuln::Intel>,
    /// 投機をしない CPU (古い Atom)
    none: bool,
    meltdown: bool,
    /// 間接の分岐の手当て (retpoline、IBPB、STIBP)
    v2: bool,
    /// BTC (retbleed) に当たる: Zen 1 と 2 まで
    btc: bool,
    srso: &'static str,
    tsa: &'static str,
    /// SSBD が使えるか、そもそも当たらないか
    ssbd: bool,
    ssb_no: bool,
    ibpb: bool,
    /// IBPB で RSB が消えない
    ibpb_no_ret: bool,
    /// ファームウェアを呼ぶあいだの IBRS
    ibrs: bool,
    stibp: &'static str,
    /// IBRS をいつも (eIBRS)
    eibrs: bool,
}

impl Vuln {
    const UNKNOWN: Vuln =
        Vuln { known: false, amd: false, intel: None, none: false, meltdown: true, v2: RETPOLINE, btc: false, srso: UNKNOWN, tsa: UNKNOWN, ssbd: false, ssb_no: false, ibpb: false, ibpb_no_ret: false, ibrs: false, stibp: "", eibrs: false };
}

static VULN: Early<Vuln> = Early::new(Vuln::UNKNOWN);
const UNKNOWN: &str = "Unknown: No mitigations";
pub const NOT_AFFECTED: &str = "Not affected";

/// ユーザーへ戻る前の VERW を入れたか (眠る前にも)
static VERW: AtomicBool = AtomicBool::new(false);
/// SPEC_CTRL を書けるか (0 なら書かない) と、いつも立てておくもの
static CTRL_MASK: AtomicU64 = AtomicU64::new(0);
static CTRL_BASE: AtomicU64 = AtomicU64::new(0);
/// prctl で間接の分岐の予測を止めたスレッドに、STIBP も (Intel)
static STIBP_COND: AtomicBool = AtomicBool::new(false);
/// CPU ごとの、いまの SPEC_CTRL
static CTRL: [AtomicU64; MAXCPU] = [const { AtomicU64::new(0) }; MAXCPU];
/// CPU ごとの、アドレス空間をかえたか (bit 0) と、前にいたユーザーのスレッドが IBPB を頼んでいたか (bit 1)
static LAST: [AtomicU32; MAXCPU] = [const { AtomicU32::new(0) }; MAXCPU];

/// 手当てつきで建てたか (build.rs)
const RETPOLINE: bool = cfg!(aios_retpoline);
const RETHUNK: bool = cfg!(aios_rethunk);

/// #GP で落ちたのが wrmsr_try か rdmsr_try なら、つづきを「だめ」のほうへ (trap.rs から)
pub fn wrmsr_fixup(rip: u64) -> Option<u64> {
    let at = [&raw const wrmsr_try_at as u64, &raw const rdmsr_try_at as u64];
    at.contains(&rip).then_some(&raw const wrmsr_try_bad as u64)
}

/// family、model、stepping
fn fms() -> (u32, u32, u32) {
    let v = cpuid(1, 0)[0];
    let f = v >> 8 & 0xf;
    (if f == 0xf { f + (v >> 20 & 0xff) } else { f }, v >> 4 & 0xf | if matches!(f, 6 | 0xf) { v >> 12 & 0xf0 } else { 0 }, v & 0xf)
}

/// wrmsr。CPU がことわれば false
pub fn wrmsr_safe(n: u32, v: u64) -> bool {
    unsafe { wrmsr_try(n, v) == 0 }
}

/// rdmsr。CPU がことわれば None
pub fn rdmsr_safe(n: u32) -> Option<u64> {
    let mut v = 0;
    unsafe { rdmsr_try(n, &mut v) == 0 }.then_some(v)
}

/// ハイパーバイザーの上か
pub fn guest() -> bool {
    cpuid(1, 0)[2] >> 31 != 0
}

/// VERW でバッファを消せるようになった版 (Linux の amd_tsa_microcode): (model、stepping、版)。みな family 0x19
const TSA_MICROCODE: &[(u32, u32, u32)] = &[
    (0x01, 1, 0x0a00_11d7),
    (0x01, 2, 0x0a00_123b),
    (0x08, 2, 0x0a00_820d),
    (0x11, 1, 0x0a10_114c),
    (0x11, 2, 0x0a10_124c),
    (0x18, 1, 0x0a10_8109),
    (0x21, 0, 0x0a20_102e),
    (0x21, 2, 0x0a20_1211),
    (0x44, 1, 0x0a40_4108),
    (0x50, 0, 0x0a50_0012),
    (0x61, 2, 0x0a60_120a),
    (0x74, 1, 0x0a70_4108),
    (0x75, 2, 0x0a70_5208),
    (0x78, 0, 0x0a70_8008),
    (0x7c, 0, 0x0a70_c008),
    (0xa0, 2, 0x0aa0_0216),
];

/// 起動のときに 1 度 (ほかの CPU とユーザーの前に): 調べて、書きかえる
pub fn init() {
    // 新しいマイクロコードで、できることがふえる (IBPB、VERW)
    microcode::load(true);
    microcode::report();
    let [_, b, c, d] = cpuid(0, 0);
    let vendor = [b, d, c].map(u32::to_le_bytes);
    let (family, model, step) = fms();
    let amd = matches!(vendor.as_flattened(), b"AuthenticAMD" | b"HygonGenuine") && family >= 0x0f;
    let all = crate::dtb::arg("mitigations") != Some("off");
    let on = |name: &str| all && crate::dtb::arg(name) != Some("off");
    let v2 = on("spectre_v2");
    // KPTI: 当たる CPU と、調べていない会社のもの。pti=on なら、当たらなくても
    let isolate = |hit: bool| {
        let want = match crate::dtb::arg("pti") {
            Some("on") => true,
            Some("off") => false,
            _ if word("nopti") => false,
            _ => all && hit,
        };
        if want {
            pti::init();
        }
        want
    };
    if vendor.as_flattened() == b"GenuineIntel" {
        return init_intel((family, model, step), v2, all, on, isolate);
    }
    if !amd {
        patch(Want { fence: all, jump: !v2, pti: isolate(true), ..Want::default() });
        pti::init_cpu();
        return;
    }
    // CPUID の 0x8000_0008 の EBX (IBPB 12、IBRS 14、STIBP 15、STIBP はいつも 17、SSBD 24、SSB_NO 26)
    let b8 = if has_leaf(0x8000_0008) { cpuid(0x8000_0008, 0)[1] } else { 0 };
    // 0x8000_0021 の EAX と ECX
    let [a21, _, c21, _] = if has_leaf(0x8000_0021) { cpuid(0x8000_0021, 0) } else { [0; 4] };
    let has = |v: u32, bit: u32| v >> bit & 1 != 0;
    let ibpb = has(b8, 12) && v2;
    let (zen3, zen4) = (matches!((family, model), (0x19, 0..=0x0f | 0x20..=0x5f)), matches!((family, model), (0x19, 0x10..=0x1f | 0x60..=0xaf)));

    // SRSO: IBPB が分岐の種類の予測も消すか (IBPB_BRTYPE)。新しいマイクロコードなら SBPB が書ける (Linux の early_init_amd)
    let brtype = has(a21, 28) || family == 0x17 && ibpb || family >= 0x19 && !guest() && wrmsr_safe(MSR_PRED_CMD, CMD_SBPB);
    let want = on("spec_rstack_overflow");
    let safe_ret = RETHUNK && want && (zen3 || zen4) && !has(a21, 29) && !has(a21, 30);
    let srso = match family {
        0x17..=0x1a if has(a21, 29) => NOT_AFFECTED,
        // VM を動かさないので、ユーザーからカーネルへが当たらなければ、手当てすることはない
        0x17..=0x1a if has(a21, 30) => "Mitigation: IBPB on VMEXIT only",
        0x19 if safe_ret && brtype => "Mitigation: Safe RET",
        0x19 if safe_ret => "Vulnerable: Safe RET, no microcode",
        0x19 if brtype && want => "Vulnerable: Microcode, no safe RET",
        0x17..=0x1a => "Vulnerable",
        _ => NOT_AFFECTED,
    };

    // TSA (Zen 3 と 4)
    let clears = has(a21, 5) || !guest() && TSA_MICROCODE.iter().any(|&(m, s, rev)| (m, s) == (model, step) && microcode::revision() >= rev);
    let (verw, tsa) = match zen3 || zen4 {
        true if has(c21, 1) && has(c21, 2) => (false, NOT_AFFECTED),
        true if !on("tsa") => (false, "Vulnerable"),
        true if clears => (true, "Mitigation: Clear CPU buffers"),
        true => (false, "Vulnerable: No microcode"),
        false => (false, NOT_AFFECTED),
    };
    VERW.store(verw, Relaxed);

    let (ibrs, stibp, ssbd) = (has(b8, 14) && v2, has(b8, 15) && has(b8, 17) && v2, has(b8, 24) && on("spec_store_bypass_disable"));
    CTRL_MASK.store([(ibrs, CTRL_IBRS), (stibp, CTRL_STIBP), (ssbd, CTRL_SSBD)].iter().filter(|x| x.0).map(|x| x.1).sum(), Relaxed);
    CTRL_BASE.store(if stibp { CTRL_STIBP } else { 0 }, Relaxed);
    let stibp = if stibp { "; STIBP: always-on" } else { "; STIBP: disabled" };
    VULN.set(Vuln { known: true, amd, meltdown: false, v2: v2 && RETPOLINE, btc: matches!(family, 0x15..=0x18), srso, tsa, ssbd, ssb_no: has(b8, 26) || family <= 0x12, ibpb, ibpb_no_ret: has(b8, 12) && !has(b8, 30), ibrs, stibp, ..Vuln::UNKNOWN });
    patch(Want { fence: false, safe_ret, verw, jump: !v2, pti: isolate(false) });
    init_cpu();
    report(&["spectre_v2", "spec_rstack_overflow", "tsa", "spec_store_bypass"]);
}

/// コマンドラインに、値のない word があるか
pub fn word(word: &str) -> bool {
    crate::dtb::bootargs().is_some_and(|b| b.split_whitespace().any(|w| w == word))
}

fn report(names: &[&str]) {
    for n in names {
        crate::print!("cpu: {}: {}", n, show(n));
    }
}

/// Intel: 当たるものと手当ては intelvuln.rs が決める
fn init_intel((family, model, step): (u32, u32, u32), v2: bool, all: bool, on: impl Fn(&str) -> bool, isolate: impl Fn(bool) -> bool) {
    let p = intelvuln::plan(family, model, step, microcode::revision(), v2, on);
    VERW.store(p.verw, Relaxed);
    let eibrs = p.base & CTRL_IBRS != 0;
    // eIBRS はとなりのスレッドからも守る。となりのスレッドがなければ、STIBP は要らない (Linux の spectre_v2_user_update_mitigation)
    let cond = p.stibp && !eibrs && smt();
    CTRL_MASK.store(p.base | [(p.ibrs, CTRL_IBRS), (cond, CTRL_STIBP), (p.ssbd, CTRL_SSBD)].iter().filter(|x| x.0).map(|x| x.1).sum::<u64>(), Relaxed);
    CTRL_BASE.store(p.base, Relaxed);
    STIBP_COND.store(cond, Relaxed);
    let stibp = match () {
        _ if eibrs => "",
        _ if cond => "; STIBP: conditional",
        _ => "; STIBP: disabled",
    };
    VULN.set(Vuln { known: true, intel: Some(p.show), none: p.none, meltdown: p.meltdown, v2: v2 && RETPOLINE, srso: NOT_AFFECTED, tsa: NOT_AFFECTED, ssbd: p.ssbd, ssb_no: p.ssb_no, ibpb: p.ibrs, ibrs: p.ibrs && !eibrs, stibp, eibrs, ..Vuln::UNKNOWN });
    patch(Want { fence: all, verw: p.verw, jump: !v2, pti: isolate(p.meltdown), ..Want::default() });
    init_cpu();
    report(&["meltdown", "l1tf", "mds", "spectre_v2", "spec_store_bypass"]);
}

/// 1 つのコアに 2 つのスレッドがあるか (CPUID の葉 0xb の 0 番がスレッドの段)
fn smt() -> bool {
    has_leaf(0xb) && cpuid(0xb, 0)[1] & 0xffff > 1
}

/// CPU ごとの MSR (2 つめからの CPU も)
pub fn init_cpu() {
    pti::init_cpu();
    // LFENCE がいつも前の命令を待つように (DE_CFG の 1 ビットめ)。0x8000_0021 の EAX の 2 ビットめがあれば、もとから
    if VULN.get().amd && !guest() && !(has_leaf(0x8000_0021) && cpuid(0x8000_0021, 0)[0] & 1 << 2 != 0) {
        let v = rdmsr(MSR_AMD64_DE_CFG);
        if v & 1 << 1 == 0 {
            wrmsr_safe(MSR_AMD64_DE_CFG, v | 1 << 1);
        }
    }
    if CTRL_MASK.load(Relaxed) != 0 {
        let v = CTRL_BASE.load(Relaxed);
        wrmsr(MSR_SPEC_CTRL, v);
        CTRL[cpu_id()].store(v, Relaxed);
    }
}

/// 書きかえるもの
#[derive(Default)]
struct Want {
    fence: bool,
    safe_ret: bool,
    verw: bool,
    jump: bool,
    pti: bool,
}

/// 要るところを書きかえる (.patch)。カーネルのコードは、まだ書ける
fn patch(w: Want) {
    let (mut at, end) = (&raw const _patch_start, &raw const _patch_end);
    // at から n バイトの命令 (頭 op、うしろの 4 バイトは to までの差) の差
    let rel = |at: u64, n: u64, to: u64| (to.wrapping_sub(at + n) as u32).to_le_bytes();
    while at < end {
        let [a, kind] = unsafe { *at };
        let (kind, len) = (kind & 0xffff_ffff, kind >> 32);
        at = unsafe { at.add(1) };
        match kind {
            k if k == Site::Pti as u64 && !w.pti || k == Site::NoPti as u64 && w.pti => poke(a, &[0xeb, (len - 2) as u8]),
            k if k == Site::Fence as u64 && w.fence => poke(a, &[0x0f, 0xae, 0xe8]),
            k if k == Site::Untrain as u64 && w.safe_ret => {
                let r = rel(a, 5, &raw const srso_alias_untrain_ret as u64);
                poke(a, &[0xe8, r[0], r[1], r[2], r[3]]);
            }
            k if k == Site::Verw as u64 && w.verw => {
                let r = rel(a, 7, &raw const verw_sel as u64);
                poke(a, &[0x0f, 0x00, 0x2d, r[0], r[1], r[2], r[3]]);
            }
            // この関数の中の呼び出しもここの 2 つを通るので、8 バイトをいちどに
            k if k == Site::Ret as u64 && w.safe_ret => {
                let r = rel(a, 5, &raw const srso_alias_return_thunk as u64);
                unsafe { core::ptr::write_volatile(a as *mut u64, u64::from_le_bytes([0xe9, r[0], r[1], r[2], r[3], 0xcc, 0xcc, 0xcc])) };
            }
            k if k == Site::Jump as u64 && w.jump => unsafe { core::ptr::write_volatile(a as *mut u64, u64::from_le_bytes([0x41, 0xff, 0xe3, 0xcc, 0xcc, 0xcc, 0xcc, 0xcc])) },
            _ => {}
        }
    }
    // 書きかえた命令を取りなおす (cpuid は前の命令がみな終わるのを待つ)
    cpuid(0, 0);
}

fn poke(at: u64, b: &[u8]) {
    for (i, &v) in b.iter().enumerate() {
        unsafe { core::ptr::write_volatile((at + i as u64) as *mut u8, v) };
    }
}

/// Safe RET の途中で割り込まれたなら、ret まで済んだことにする (割り込みの中の call で RSB がずれるので、つづきから走ると
/// 予測がずれる。Linux の handle_interrupted_saferet)
pub fn interrupted(tf: &mut super::trap::TrapFrame) {
    let at = tf.rip.wrapping_sub(&raw const srso_alias_safe_ret as u64);
    if at != 0 && at != 5 {
        return;
    }
    unsafe { core::arch::asm!("lfence", options(nostack, preserves_flags)) };
    if at == 0 {
        tf.rsp += 8;
    }
    tf.rip = unsafe { *(tf.rsp as *const u64) };
    tf.rsp += 8;
}

/// 眠る前に (TSA: 眠っているあいだ、となりのスレッドがバッファを使う)
#[inline(always)]
pub fn before_idle() {
    if VERW.load(Relaxed) {
        unsafe { core::arch::asm!("verw [rip + {}]", sym verw_sel, options(nostack, readonly)) };
    }
}

/// ファームウェア (UEFI のランタイムサービス) は retpoline でないので、呼ぶあいだは IBRS
pub fn firmware(on: bool) {
    if VULN.get().ibrs {
        wrmsr(MSR_SPEC_CTRL, CTRL[cpu_id()].load(Relaxed) | if on { CTRL_IBRS } else { 0 });
    }
}

/// 分岐の予測をみな消す (Linux の write_ibpb)
fn ibpb() {
    let v = VULN.get();
    if !v.ibpb {
        return;
    }
    wrmsr(MSR_PRED_CMD, CMD_IBPB);
    if v.ibpb_no_ret {
        super::switch::fill_rsb();
    }
}

/// ほかのアドレス空間を載せた (vm.rs から)。IBPB がいるかは、つぎに走るスレッドの印を見てから (task_spsr)
pub fn bp_harden() {
    let l = &LAST[cpu_id()];
    l.store(l.load(Relaxed) | 1, Relaxed);
}

/// ユーザーのスレッドを走らせる前と、印がかわったとき: SSBD と、アドレス空間か印がかわっていれば IBPB (どちらかが頼んでいるとき。
/// Linux の __speculation_ctrl_update と cond_mitigation)
pub fn task_spsr(_tf: &mut crate::trap::TrapFrame, spec: u8) {
    let cpu = cpu_id();
    let (last, ib) = (LAST[cpu].load(Relaxed), spec & IB_DISABLE != 0);
    if (last & 1 != 0 || ib != (last & 2 != 0)) && (ib || last & 2 != 0) {
        ibpb();
    }
    if last != (ib as u32) << 1 {
        LAST[cpu].store((ib as u32) << 1, Relaxed);
    }
    let mask = CTRL_MASK.load(Relaxed);
    if mask & (CTRL_SSBD | CTRL_STIBP) != 0 {
        let want = CTRL_BASE.load(Relaxed) | if spec & SSB_DISABLE != 0 { mask & CTRL_SSBD } else { 0 } | if ib && STIBP_COND.load(Relaxed) { CTRL_STIBP } else { 0 };
        if CTRL[cpu].load(Relaxed) != want {
            CTRL[cpu].store(want, Relaxed);
            wrmsr(MSR_SPEC_CTRL, want);
        }
    }
}

/// /sys/devices/system/cpu/vulnerabilities/NAME の中身 (Linux の cpu_show_* と同じ書き方)
pub fn show(name: &str) -> String {
    let v = VULN.get();
    // となりのスレッドのことを、うしろに書くもの (Linux の mds_show_state ほか)
    let smt = |s: &'static str, only: bool| match s {
        NOT_AFFECTED => alloc::format!("{}\n", s),
        _ if guest() => alloc::format!("{}; SMT Host state unknown\n", s),
        _ => alloc::format!("{}; SMT {}\n", s, if !smt() || crate::smp::online() == 1 { "disabled" } else if only { "mitigated" } else { "vulnerable" }),
    };
    let s = match name {
        _ if v.none => NOT_AFFECTED,
        "spectre_v1" => "Mitigation: usercopy/swapgs barriers and __user pointer sanitization",
        "meltdown" if !v.meltdown => NOT_AFFECTED,
        "meltdown" => if pti::on() { "Mitigation: PTI" } else { "Vulnerable" },
        _ if !v.known => UNKNOWN,
        "spectre_v2" => {
            let on = |have: bool, s: &'static str| if have { s } else { "" };
            return alloc::format!(
                "{}{}{}{}; RSB filling; PBRSB-eIBRS: {}; BHI: {}\n",
                match (v.v2, v.eibrs) {
                    (true, true) => "Mitigation: Enhanced / Automatic IBRS + Retpolines",
                    (true, false) => "Mitigation: Retpolines",
                    (false, true) => "Mitigation: Enhanced / Automatic IBRS",
                    (false, false) => "Vulnerable",
                },
                on(v.ibpb, "; IBPB: conditional"),
                on(v.ibrs, "; IBRS_FW"),
                v.stibp,
                // VM を動かさないので、VM から出たところの手当ては要らない
                if v.intel.is_some_and(|i| i.pbrsb) { "SW sequence" } else { NOT_AFFECTED },
                v.intel.map_or(NOT_AFFECTED, |i| i.bhi),
            );
        }
        "retbleed" if v.btc => "Vulnerable",
        "spec_rstack_overflow" => v.srso,
        "tsa" => v.tsa,
        "spec_store_bypass" if v.ssb_no => NOT_AFFECTED,
        "spec_store_bypass" if v.ssbd => "Mitigation: Speculative Store Bypass disabled via prctl",
        "spec_store_bypass" => "Vulnerable",
        _ => match (v.intel, name) {
            (Some(i), "l1tf") => i.l1tf,
            (Some(i), "mds") => return smt(i.mds, i.msbds_only && i.mds != "Vulnerable"),
            (Some(i), "tsx_async_abort") if !matches!(i.taa, "Vulnerable" | "Mitigation: TSX disabled") => return smt(i.taa, false),
            (Some(i), "tsx_async_abort") => i.taa,
            (Some(i), "mmio_stale_data") if i.mmio != "Vulnerable" => return smt(i.mmio, false),
            (Some(i), "mmio_stale_data") => i.mmio,
            (Some(i), "reg_file_data_sampling") => i.rfds,
            (Some(i), "srbds") => i.srbds,
            (Some(i), "gather_data_sampling") => i.gds,
            (Some(i), "itlb_multihit") => i.itlb,
            (Some(i), "retbleed") => i.retbleed,
            (Some(i), "indirect_target_selection") => i.its,
            // Linux は型ごとの版の表を持つ。aios は、initrd にあったものとくらべるだけ
            (Some(_), "old_microcode") => match microcode::newest() {
                0 => UNKNOWN,
                n if microcode::revision() < n && !guest() => "Vulnerable",
                _ => NOT_AFFECTED,
            },
            _ => NOT_AFFECTED,
        },
    };
    alloc::format!("{}\n", s)
}

/// /proc/cpuinfo の bugs (調べたものだけ。Linux と同じ名前と順)
pub fn bugs() -> String {
    let v = VULN.get();
    if let Some(i) = v.intel {
        let hit = |s: &str| s != NOT_AFFECTED;
        let list = [
            (v.meltdown, "cpu_meltdown"),
            (!v.none, "spectre_v1"),
            (!v.none, "spectre_v2"),
            (!v.ssb_no, "spec_store_bypass"),
            (hit(i.l1tf), "l1tf"),
            (hit(i.mds), "mds"),
            (hit(i.mds) && i.msbds_only, "msbds_only"),
            (i.swapgs, "swapgs"),
            (hit(i.taa), "taa"),
            (hit(i.itlb), "itlb_multihit"),
            (hit(i.srbds), "srbds"),
            (hit(i.mmio), "mmio_stale_data"),
            (hit(i.retbleed), "retbleed"),
            (i.pbrsb, "eibrs_pbrsb"),
            (hit(i.gds), "gds"),
            (hit(i.rfds), "rfds"),
            (hit(i.bhi), "bhi"),
            (!v.none, "spectre_v2_user"),
            (hit(i.its), "its"),
            (hit(i.its) && i.its_native, "its_native_only"),
        ];
        return list.iter().filter(|x| x.0).map(|x| x.1).collect::<alloc::vec::Vec<_>>().join(" ");
    }
    let list = [
        (v.amd, "sysret_ss_attrs"),
        (v.meltdown, "cpu_meltdown"),
        (true, "spectre_v1"),
        (true, "spectre_v2"),
        (v.amd && !v.ssb_no, "spec_store_bypass"),
        (v.btc, "retbleed"),
        (v.amd && v.srso != NOT_AFFECTED, "srso"),
        (v.ibpb_no_ret, "ibpb_no_ret"),
        (v.amd, "spectre_v2_user"),
        (v.amd && v.tsa != NOT_AFFECTED, "tsa"),
    ];
    list.iter().filter(|x| x.0).map(|x| x.1).collect::<alloc::vec::Vec<_>>().join(" ")
}

// ---- スレッドの印 (prctl) ----

/// 投機的なストアの追いこしを止めた、戻せない、exec まで
const SSB_DISABLE: u8 = 1;
const SSB_FORCE: u8 = 2;
const SSB_NOEXEC: u8 = 4;
/// 間接の分岐の予測を、ほかのものと分けあわない、戻せない
const IB_DISABLE: u8 = 8;
const IB_FORCE: u8 = 16;

pub const PR_SPEC_STORE_BYPASS: u64 = 0;
pub const PR_SPEC_INDIRECT_BRANCH: u64 = 1;
const PR_SPEC_L1D_FLUSH: u64 = 2;
pub const PR_SPEC_NOT_AFFECTED: i64 = 0;
pub const PR_SPEC_PRCTL: i64 = 1;
pub const PR_SPEC_ENABLE: u64 = 2;
pub const PR_SPEC_DISABLE: u64 = 4;
pub const PR_SPEC_FORCE_DISABLE: u64 = 8;
pub const PR_SPEC_DISABLE_NOEXEC: u64 = 16;

/// exec のとき: PR_SPEC_DISABLE_NOEXEC なら止めるのをやめる
pub fn exec(spec: &mut u8) {
    if *spec & SSB_NOEXEC != 0 {
        *spec &= !(SSB_NOEXEC | SSB_DISABLE);
    }
}

/// PR_GET_SPECULATION_CTRL (ssb_prctl_get、ib_prctl_get、l1d_flush_prctl_get)
pub fn prctl_get(which: u64, spec: u8) -> Result<i64, i64> {
    let v = VULN.get();
    let on = |bits: [(u8, u64); 3]| PR_SPEC_PRCTL | bits.iter().find(|b| spec & b.0 != 0).map_or(PR_SPEC_ENABLE, |b| b.1) as i64;
    Ok(match which {
        PR_SPEC_STORE_BYPASS if v.ssb_no => PR_SPEC_NOT_AFFECTED,
        PR_SPEC_STORE_BYPASS if v.ssbd => on([(SSB_FORCE, PR_SPEC_FORCE_DISABLE), (SSB_NOEXEC, PR_SPEC_DISABLE_NOEXEC), (SSB_DISABLE, PR_SPEC_DISABLE)]),
        PR_SPEC_INDIRECT_BRANCH if v.ibpb => on([(IB_FORCE, PR_SPEC_FORCE_DISABLE), (IB_DISABLE, PR_SPEC_DISABLE), (0, 0)]),
        PR_SPEC_STORE_BYPASS | PR_SPEC_INDIRECT_BRANCH => PR_SPEC_ENABLE as i64,
        // L1TF に当たる CPU だけのもの
        PR_SPEC_L1D_FLUSH => PR_SPEC_FORCE_DISABLE as i64,
        _ => return Err(-19),
    })
}

/// PR_SET_SPECULATION_CTRL。変えた印を返す (呼んだ人が task_spsr へ)
pub fn prctl_set(which: u64, ctrl: u64, spec: u8) -> Result<u8, i64> {
    const EPERM: i64 = -1;
    const ENXIO: i64 = -6;
    const ERANGE: i64 = -34;
    let v = VULN.get();
    match which {
        PR_SPEC_STORE_BYPASS if v.ssb_no || !v.ssbd => Err(ENXIO),
        PR_SPEC_STORE_BYPASS => match ctrl {
            PR_SPEC_ENABLE | PR_SPEC_DISABLE_NOEXEC if spec & SSB_FORCE != 0 => Err(EPERM),
            PR_SPEC_ENABLE => Ok(spec & !(SSB_NOEXEC | SSB_DISABLE)),
            PR_SPEC_DISABLE => Ok(spec & !SSB_NOEXEC | SSB_DISABLE),
            PR_SPEC_FORCE_DISABLE => Ok(spec & !SSB_NOEXEC | SSB_DISABLE | SSB_FORCE),
            PR_SPEC_DISABLE_NOEXEC => Ok(spec | SSB_DISABLE | SSB_NOEXEC),
            _ => Err(ERANGE),
        },
        PR_SPEC_INDIRECT_BRANCH => match ctrl {
            PR_SPEC_ENABLE if !v.ibpb => Ok(spec),
            PR_SPEC_ENABLE if spec & IB_FORCE != 0 => Err(EPERM),
            PR_SPEC_ENABLE => Ok(spec & !IB_DISABLE),
            PR_SPEC_DISABLE | PR_SPEC_FORCE_DISABLE if !v.ibpb => Err(EPERM),
            PR_SPEC_DISABLE => Ok(spec | IB_DISABLE),
            PR_SPEC_FORCE_DISABLE => Ok(spec | IB_DISABLE | IB_FORCE),
            _ => Err(ERANGE),
        },
        PR_SPEC_L1D_FLUSH => Err(EPERM),
        _ => Err(-19),
    }
}
