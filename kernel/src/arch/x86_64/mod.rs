// x86_64
pub mod abi;
pub mod boot;
pub mod cpu;
pub mod cpufeat;
pub mod cpuvuln;
pub mod efientry;
pub mod hardlockup;
pub mod hwdebug;
pub mod intelvuln;
pub mod irq;
pub mod legacy;
pub mod memlayout;
pub mod microcode;
pub mod mmio;
pub mod paging;
pub mod pmu;
pub mod power;
pub mod pstate;
pub mod pti;
pub mod regs;
pub mod rtc;
pub mod serial;
pub mod sigframe;
pub mod smpboot;
pub mod switch;
pub mod sysno;
pub mod tables;
pub mod trap;
pub mod vdso;
#[cfg(aios_nvidia)]
pub mod vmap;

pub use cpu::*;
pub use cpuvuln::guest;
pub use hardlockup::hard_beat;
