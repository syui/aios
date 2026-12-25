// CPU のカウンタ (perf のハードウェアの数)。x86_64 のものはまだない: いつも「ない」と答える。1 つめは hardlockup.rs が使う
use alloc::string::String;
use alloc::vec::Vec;

/// perf の種類 (PERF_TYPE_RAW: x86 の "cpu" の PMU の番号)
pub const TYPE: u32 = 4;

pub fn init() {
    super::hardlockup::init();
}

pub fn present() -> bool {
    false
}

pub fn name() -> &'static str {
    "cpu"
}

pub fn cpu_ready() {}

#[derive(Clone, Copy)]
pub struct Hw {
    pub long: bool,
    pub rdpmc: bool,
}

impl Hw {
    pub fn max_period(&self) -> u64 {
        u64::MAX
    }
}

#[allow(clippy::too_many_arguments)]
pub fn map_event(_ty: u32, _config: u64, _config1: u64, _excl_user: bool, _excl_kernel: bool, _excl_hv: bool, _excl_idle: bool, _task: bool) -> Result<Hw, i64> {
    Err(-2)
}

pub fn get_idx(_used: &mut u64, _hw: &Hw) -> Option<u32> {
    None
}

pub fn user_access(_on: bool, _used: u64) {}

pub fn read(_idx: u32, _hw: &Hw) -> u64 {
    0
}

pub fn write(_idx: u32, _hw: &Hw, _v: u64) {}

pub fn enable(_idx: u32, _hw: &Hw) {}

pub fn disable_all() {}

pub fn start() {}

pub fn stop() {}

pub fn take_overflow() -> u64 {
    0
}

pub const FORMAT: [(&str, &str); 1] = [("event", "config:0-7")];
pub const CAPS: [&str; 0] = [];

pub fn cap(_i: usize) -> String {
    String::new()
}

pub fn events() -> Vec<(&'static str, u16)> {
    Vec::new()
}

pub fn cpus() -> String {
    "0".into()
}
