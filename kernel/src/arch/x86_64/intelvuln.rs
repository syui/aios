// Intel の CPU のぜい弱性: どれに当たるか (Linux の arch/x86/kernel/cpu/common.c の cpu_set_bug_bits と、その表) と、どの手当てをするか
// (bugs.c)。手当てそのものは cpuvuln.rs (retpoline、IBPB、STIBP、SSBD、VERW)、pti.rs (Meltdown)、paging.rs (L1TF)
//
//   meltdown                   ユーザーのあいだ、カーネルを写さない (KPTI)
//   l1tf                       写していないページ表の項目の番地を、裏がえす (paging.rs の absent。いつも)
//   mds、tsx_async_abort、mmio_stale_data、reg_file_data_sampling
//                              ユーザーへ戻る前と眠る前に VERW (マイクロコードが新しければ、CPU の中のバッファを消す)
//   srbds、gather_data_sampling  マイクロコードが手当てする (切らなければ、入っている)
//   spectre_v2                 retpoline と IBPB と STIBP。IBRS をいつも入れておける CPU (eIBRS) では、それも
//   itlb_multihit              VM を動かさないので、当たる道がない
// まだ: 戻るところの予測 (retbleed: Skylake から Comet Lake まで。Linux はカーネルに入るたびに IBRS) と、ITS (Skylake-X の後ろのほうから
// Rocket Lake まで。Linux は thunk の置き場所をえらぶ)。当たる CPU では Vulnerable と書く
use super::cpuvuln::{NOT_AFFECTED, guest, wrmsr_safe};
use super::{cpuid, has_leaf, rdmsr};

const MSR_FEAT_CTL: u32 = 0x3a;
const MSR_ARCH_CAP: u32 = 0x10a;
const MSR_MCU_OPT: u32 = 0x123;

/// ARCH_CAPABILITIES の、CPU が自分で言うこと (Linux の ARCH_CAP_*)
const RDCL_NO: u64 = 1 << 0;
const IBRS_ALL: u64 = 1 << 1;
const RSBA: u64 = 1 << 2;
const SSB_NO: u64 = 1 << 4;
const MDS_NO: u64 = 1 << 5;
const PSCHANGE_MC_NO: u64 = 1 << 6;
const TSX_CTRL: u64 = 1 << 7;
const TAA_NO: u64 = 1 << 8;
/// SBDR_SSDP_NO、FBSDP_NO、PSDP_NO
const MMIO_IMMUNE: u64 = 7 << 13;
const FB_CLEAR: u64 = 1 << 17;
const RRSBA: u64 = 1 << 19;
const PBRSB_NO: u64 = 1 << 24;
const GDS_CTRL: u64 = 1 << 25;
const GDS_NO: u64 = 1 << 26;
const RFDS_NO: u64 = 1 << 27;
const RFDS_CLEAR: u64 = 1 << 28;
const ITS_NO: u64 = 1 << 62;

// 型で決まる、当たらないもの (Linux の cpu_vuln_whitelist)
const NO_SPECULATION: u32 = 1;
const NO_ITLB: u32 = 2;
const NO_SSB: u32 = 4;
const NO_L1TF: u32 = 8;
const NO_MDS: u32 = 16;
/// MDS のうち、ストアのバッファのものだけ
const MSBDS_ONLY: u32 = 32;
const NO_SWAPGS: u32 = 64;
const NO_PBRSB: u32 = 128;

fn spared(model: u32) -> u32 {
    match model {
        // Saltwell、Bonnell
        0x1c | 0x26 | 0x27 | 0x35 | 0x36 => NO_SPECULATION | NO_ITLB,
        // Silvermont、Airmont、Xeon Phi
        0x37 | 0x4a | 0x4c | 0x4d | 0x57 | 0x5a | 0x85 => NO_SSB | NO_L1TF | MSBDS_ONLY | NO_SWAPGS | NO_ITLB,
        0x75 => NO_SSB | NO_L1TF | NO_SWAPGS | NO_ITLB,
        0x0e => NO_SSB,
        // Goldmont、Goldmont Plus
        0x5c | 0x5f => NO_MDS | NO_L1TF | NO_SWAPGS | NO_ITLB,
        0x7a => NO_MDS | NO_L1TF | NO_SWAPGS | NO_ITLB | NO_PBRSB,
        // Tremont
        0x96 | 0x9c => NO_PBRSB,
        0x86 => NO_ITLB | NO_PBRSB,
        _ => 0,
    }
}

// 型で決まる、当たるもの (cpu_vuln_blacklist。vmscape は、VM を動かさないので見ない)
const SRBDS: u32 = 1;
const MMIO: u32 = 2;
const MMIO_SBDS: u32 = 4;
const RETBLEED: u32 = 8;
const GDS: u32 = 16;
const RFDS: u32 = 32;
const ITS: u32 = 64;
const ITS_NATIVE: u32 = 128;

fn hit(model: u32, step: u32) -> u32 {
    match (model, step) {
        // Ivy Bridge、Haswell、Broadwell
        (0x3a | 0x3c | 0x3d | 0x45 | 0x46 | 0x47, _) => SRBDS,
        (0x3f | 0x4f | 0x56, _) => MMIO,
        // Skylake、Kaby Lake
        (0x55, 0..=5) => MMIO | RETBLEED | GDS,
        (0x55, _) => MMIO | RETBLEED | GDS | ITS,
        (0x4e | 0x5e, _) | (0x8e, 0..=0xb) | (0x9e, 0..=0xc) => MMIO | RETBLEED | GDS | SRBDS,
        (0x8e | 0x9e, _) => MMIO | RETBLEED | GDS | SRBDS | ITS,
        (0x66, _) => RETBLEED,
        // Ice Lake、Comet Lake、Tiger Lake、Lakefield、Rocket Lake
        (0x7e, _) => MMIO | MMIO_SBDS | RETBLEED | GDS | ITS | ITS_NATIVE,
        (0x6a | 0x6c, _) => MMIO | GDS | ITS | ITS_NATIVE,
        (0xa6, 0) => MMIO | RETBLEED | ITS,
        (0xa5 | 0xa6, _) => MMIO | MMIO_SBDS | RETBLEED | GDS | ITS,
        (0x8c | 0x8d, _) => GDS | ITS | ITS_NATIVE,
        (0x8a, _) => MMIO | MMIO_SBDS | RETBLEED,
        (0xa7, _) => MMIO | RETBLEED | GDS | ITS | ITS_NATIVE,
        // Alder Lake、Raptor Lake、Gracemont、Goldmont、Tremont
        (0x97 | 0x9a | 0xb7 | 0xba | 0xbf | 0xbe | 0x5c | 0x5f | 0x7a, _) => RFDS,
        (0x96 | 0x9c, _) => MMIO | MMIO_SBDS | RFDS,
        (0x86, _) => MMIO | RFDS,
        _ => 0,
    }
}

/// IBRS と IBPB を使うと止まることのあるマイクロコード (Linux の spectre_bad_microcodes): (model、stepping、この版まで)
const BAD_MICROCODE: &[(u32, u32, u32)] = &[
    (0x9e, 0x0b, 0x80),
    (0x9e, 0x0a, 0x80),
    (0x9e, 0x09, 0x80),
    (0x8e, 0x0a, 0x80),
    (0x8e, 0x09, 0x80),
    (0x55, 0x03, 0x0100_013e),
    (0x55, 0x04, 0x0200_003c),
    (0x3d, 0x04, 0x28),
    (0x47, 0x01, 0x1b),
    (0x56, 0x02, 0x14),
    (0x56, 0x03, 0x0700_0011),
    (0x4f, 0x01, 0x0b00_0025),
    (0x45, 0x01, 0x21),
    (0x46, 0x01, 0x18),
    (0x3c, 0x03, 0x23),
    (0x3f, 0x02, 0x3b),
    (0x3f, 0x04, 0x10),
    (0x3e, 0x04, 0x042a),
    (0x2d, 0x06, 0x061b),
    (0x2d, 0x07, 0x0712),
];

/// 当たるものと、その手当て (/sys に書く字。当たらなければ NOT_AFFECTED)
#[derive(Clone, Copy)]
pub struct Intel {
    pub l1tf: &'static str,
    pub mds: &'static str,
    /// MDS と MMIO と TAA の行のうしろに、SMT のことを書くか
    pub msbds_only: bool,
    pub taa: &'static str,
    pub mmio: &'static str,
    pub rfds: &'static str,
    pub srbds: &'static str,
    pub gds: &'static str,
    pub itlb: &'static str,
    pub retbleed: &'static str,
    pub its: &'static str,
    pub its_native: bool,
    pub bhi: &'static str,
    pub pbrsb: bool,
    pub swapgs: bool,
}

/// 決めたこと (cpuvuln.rs の init へ)
pub struct Plan {
    pub show: Intel,
    /// 投機をしない CPU
    pub none: bool,
    pub meltdown: bool,
    pub verw: bool,
    pub ssb_no: bool,
    pub ssbd: bool,
    /// IBRS と IBPB、STIBP
    pub ibrs: bool,
    pub stibp: bool,
    /// SPEC_CTRL にいつも立てておくもの (IBRS、RRSBA_DIS_S、BHI_DIS_S)
    pub base: u64,
}

pub fn plan(family: u32, model: u32, step: u32, revision: u32, v2: bool, on: impl Fn(&str) -> bool) -> Plan {
    let b7 = if has_leaf(7) { cpuid(7, 0) } else { [0; 4] };
    let c1 = cpuid(1, 0)[2];
    let has = |v: u32, bit: u32| v >> bit & 1 != 0;
    let cap = if has(b7[3], 29) { rdmsr(MSR_ARCH_CAP) } else { 0 };
    let (no, bad) = if family == 6 { (spared(model), hit(model, step)) } else { (0, 0) };
    let none = no & NO_SPECULATION != 0;
    let (rtm, avx) = (has(b7[1], 11), has(c1, 28));
    let (md_clear, flush_l1d) = (has(b7[3], 10), has(b7[3], 28));

    let meltdown = !none && cap & RDCL_NO == 0;
    let mds = !none && no & NO_MDS == 0 && cap & MDS_NO == 0;
    let taa = !none && cap & TAA_NO == 0 && (rtm || cap & TSX_CTRL != 0);
    let mmio = bad & MMIO != 0 && cap & MMIO_IMMUNE != MMIO_IMMUNE;
    // Alder Lake と Raptor Lake の型の 2 つは、小さいコアのあるものだけ
    let atom = has(b7[3], 15) || has_leaf(0x1a) && cpuid(0x1a, 0)[0] >> 24 == 0x20;
    let rfds = cap & RFDS_NO == 0 && (cap & RFDS_CLEAR != 0 || bad & RFDS != 0 && (atom || !matches!(model, 0x97 | 0xb7)));
    let srbds = bad & (SRBDS | MMIO_SBDS) != 0 && (has(c1, 30) || has(b7[1], 18));
    let gds = bad & GDS != 0 && cap & GDS_NO == 0 && avx;

    // VERW: どれか 1 つで選べば、ほかも (Linux の verw_clear_cpu_buf_mitigation_selected)
    let rfds_verw = rfds && cap & RFDS_CLEAR != 0;
    let verw = mds && on("mds") || taa && rtm && on("tsx_async_abort") || mmio && on("mmio_stale_data") && (mds || taa && rtm) || rfds_verw && on("reg_file_data_sampling");
    const CLEAR: &str = "Mitigation: Clear CPU buffers";
    const TRIED: &str = "Vulnerable: Clear CPU buffers attempted, no microcode";
    let state = |affected: bool, ucode: bool| match affected {
        false => NOT_AFFECTED,
        true if !verw => "Vulnerable",
        true if ucode => CLEAR,
        true => TRIED,
    };

    let ctrl = has(b7[3], 26) && !(!guest() && family == 6 && BAD_MICROCODE.iter().any(|&(m, s, r)| (m, s) == (model, step) && revision <= r));
    let ibrs = ctrl && v2;
    let eibrs = ibrs && cap & IBRS_ALL != 0;
    // BHI: retpoline なら、ret が間接の分岐の予測を使わなければ (RRSBA) だいじょうぶ。でなければ CPU の手当て (BHI_DIS_S)
    let c72 = if has_leaf(7) && b7[0] >= 2 { cpuid(7, 2)[3] } else { 0 };
    let (mut base, mut bhi) = (if eibrs { super::cpuvuln::CTRL_IBRS } else { 0 }, NOT_AFFECTED);
    if !none && (cap & IBRS_ALL != 0 || guest()) {
        bhi = match () {
            _ if !v2 => "Vulnerable",
            _ if cap & RRSBA == 0 => "Retpoline",
            _ if ibrs && has(c72, 2) => {
                base |= 1 << 6;
                "Retpoline"
            }
            _ if ibrs && has(c72, 4) => {
                base |= 1 << 10;
                "BHI_DIS_S"
            }
            _ => "Vulnerable",
        };
    }

    let gds = match gds {
        false => NOT_AFFECTED,
        true if guest() => "Unknown: Dependent on hypervisor status",
        true if cap & GDS_CTRL == 0 => "Vulnerable: No microcode",
        true => match rdmsr(MSR_MCU_OPT) {
            // GDS_MITG_LOCKED と GDS_MITG_DIS
            m if m & 1 << 5 != 0 => "Mitigation: Microcode (locked)",
            m if m & 1 << 4 == 0 || wrmsr_safe(MSR_MCU_OPT, m & !(1 << 4)) => "Mitigation: Microcode",
            _ => "Vulnerable",
        },
    };
    let show = Intel {
        l1tf: if meltdown && no & NO_L1TF == 0 { "Mitigation: PTE Inversion" } else { NOT_AFFECTED },
        mds: state(mds, md_clear),
        msbds_only: no & MSBDS_ONLY != 0,
        taa: if taa && !rtm { "Mitigation: TSX disabled" } else { state(taa, md_clear && (cap & MDS_NO == 0 || cap & TSX_CTRL != 0)) },
        mmio: state(mmio, cap & FB_CLEAR != 0 || md_clear && flush_l1d && cap & MDS_NO == 0),
        rfds: match rfds {
            false => NOT_AFFECTED,
            true if !rfds_verw => "Vulnerable: No microcode",
            true if verw => "Mitigation: Clear Register File",
            true => "Vulnerable",
        },
        srbds: match srbds {
            false => NOT_AFFECTED,
            true if cap & MDS_NO != 0 && !rtm && !mmio => "Mitigation: TSX disabled",
            true if guest() => "Unknown: Dependent on hypervisor status",
            true if !has(b7[3], 9) => "Vulnerable: No microcode",
            true => "Mitigation: Microcode",
        },
        gds,
        itlb: match no & NO_ITLB == 0 && cap & PSCHANGE_MC_NO == 0 {
            false => NOT_AFFECTED,
            // VMX (と、ファームウェアが許しているか)。aios は VMX を入れない
            true if has(c1, 5) && (guest() || rdmsr(MSR_FEAT_CTL) & 1 << 2 != 0) => "KVM: Mitigation: VMX disabled",
            true => "KVM: Mitigation: VMX unsupported",
        },
        retbleed: match bad & RETBLEED != 0 || cap & RSBA != 0 {
            false => NOT_AFFECTED,
            true if eibrs => "Mitigation: Enhanced IBRS",
            true => "Vulnerable",
        },
        its: if cap & ITS_NO == 0 && !has(c72, 4) && (guest() || bad & ITS != 0) { "Vulnerable" } else { NOT_AFFECTED },
        its_native: bad & ITS_NATIVE != 0,
        bhi,
        pbrsb: eibrs && no & NO_PBRSB == 0 && cap & PBRSB_NO == 0,
        swapgs: !none && no & NO_SWAPGS == 0,
    };
    Plan {
        show,
        none,
        meltdown,
        verw,
        ssb_no: none || no & NO_SSB != 0 || cap & SSB_NO != 0,
        ssbd: ctrl && has(b7[3], 31) && on("spec_store_bypass_disable"),
        ibrs,
        stibp: ctrl && has(b7[3], 27) && v2,
        base,
    }
}
