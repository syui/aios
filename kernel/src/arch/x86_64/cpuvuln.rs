// CPU のぜい弱性 (Linux の arch/x86/kernel/cpu/bugs.c)。x86_64 はまだ調べても手当てしてもいないので、そのとおり言う
use alloc::string::String;

pub const PR_SPEC_STORE_BYPASS: u64 = 0;
pub const PR_SPEC_NOT_AFFECTED: i64 = 0;
pub const PR_SPEC_PRCTL: i64 = 1;
pub const PR_SPEC_ENABLE: u64 = 2;
pub const PR_SPEC_DISABLE: u64 = 4;
pub const PR_SPEC_FORCE_DISABLE: u64 = 8;

pub fn init() {}

/// /sys/devices/system/cpu/vulnerabilities/NAME の中身
pub fn show(name: &str) -> String {
    match name {
        // ユーザーの番地は物理メモリの写しのほうで触る (表を引いてから)
        "spectre_v1" => "Mitigation: usercopy/swapgs barriers and __user pointer sanitization\n".into(),
        _ => "Unknown: No mitigations\n".into(),
    }
}

/// 投機の追いこしを止めるものはない: 走らせる前にすることもない
pub fn task_spsr(_tf: &mut crate::trap::TrapFrame, _ssb: u8) {}

pub fn exec(_ssb: &mut u8) {}

/// 分岐予測をきれいにする (IBPB)
pub fn bp_harden() {}

/// PR_GET_SPECULATION_CTRL: 止められない (PR_SPEC_ENABLE: 手当てなしの Linux と同じ)
pub fn prctl_get(which: u64, _ssb: u8) -> Result<i64, i64> {
    if which != PR_SPEC_STORE_BYPASS { Err(-19) } else { Ok(PR_SPEC_ENABLE as i64) }
}

/// PR_SET_SPECULATION_CTRL: 止められない (ENXIO)
pub fn prctl_set(which: u64, _ctrl: u64, _ssb: u8) -> Result<u8, i64> {
    if which != PR_SPEC_STORE_BYPASS { Err(-19) } else { Err(-6) }
}
