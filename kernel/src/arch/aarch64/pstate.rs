// CPU の周波数 (x86_64 の pstate.rs と同じ名前)。aarch64 はまだ: ファームウェアの決めたまま (cpufreq-dt、scmi、cppc はない)
use core::sync::atomic::{AtomicBool, AtomicU32};

pub struct Hw {
    pub min: u32,
    pub max: u32,
    pub turbo: u32,
    pub turbo_disabled: bool,
    pub hwp: bool,
}

pub struct Cpu {
    pub performance: AtomicBool,
    pub lo: AtomicU32,
    pub hi: AtomicU32,
    pub epp: AtomicU32,
}

pub const EPPS: [(&str, u32); 0] = [];

pub static NO_TURBO: AtomicBool = AtomicBool::new(false);
pub static MIN_PCT: AtomicU32 = AtomicU32::new(0);
pub static MAX_PCT: AtomicU32 = AtomicU32::new(100);
pub static CPUS: [Cpu; 0] = [];

pub fn init() {}

pub fn hw() -> Option<Hw> {
    None
}

pub fn of(_: &Cpu) -> Option<Hw> {
    None
}

pub fn base(_: &Hw) -> u32 {
    0
}

pub fn set_epp(_: &Cpu, _: &str) -> Result<(), i64> {
    Err(-95)
}

pub fn range(_: &Hw) -> (u32, u32) {
    (0, 0)
}

pub fn limits(_: &Hw, _: &Cpu) -> (u32, u32) {
    (0, 0)
}

pub fn update() {}

/// この CPU のいちばん速い速さ (ほかの CPU とくらべるだけ。まだ: DTB の capacity-dmips-mhz)
pub fn rank() -> u32 {
    0
}

pub fn high() -> bool {
    false
}

pub fn khz(_: usize) -> u32 {
    0
}
