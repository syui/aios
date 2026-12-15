// 1 命令ずつ (RFLAGS の TF と #DB) と、ハードウェアのブレークポイント (DR0〜DR7)。ブレークポイントはまだなく、スロットの数を
// 0 と言う (ptrace.rs と perf.rs は ENOSPC)。型は aarch64 のものと同じ
use crate::proc::Proc;
use crate::trap::TrapFrame;

pub const MAX: usize = 4;
/// si_code (TRAP_BRKPT、TRAP_TRACE)
const TRAP_TRACE: i32 = 2;

#[derive(Clone, Copy, Default)]
pub struct Ctrl {
    pub len: u8,
    pub ty: u8,
    pub privilege: u8,
    pub enabled: bool,
}

impl Ctrl {
    pub fn encode(&self) -> u32 {
        (self.len as u32) << 5 | (self.ty as u32) << 3 | (self.privilege as u32) << 1 | self.enabled as u32
    }
}

#[derive(Clone, Copy)]
pub struct Attr {
    pub addr: u64,
    pub len: u8,
    pub ty: u8,
    pub disabled: bool,
}

#[derive(Clone, Copy)]
pub struct Ev {
    pub attr: Attr,
    pub addr: u64,
    pub ctrl: Ctrl,
}

#[derive(Clone, Copy)]
pub struct PerfBp {
    pub id: u64,
    pub watch: bool,
    pub ty: u8,
    pub addr: u64,
    pub ctrl: Ctrl,
    pub count: u64,
}

#[derive(Clone, Default)]
pub struct State {
    pub brk: [Option<Ev>; MAX],
    pub wch: [Option<Ev>; MAX],
    pub perf: alloc::vec::Vec<PerfBp>,
}

impl State {
    pub fn used(&self, watch: bool) -> usize {
        (if watch { &self.wch } else { &self.brk }).iter().flatten().count() + self.perf.iter().filter(|b| b.watch == watch).count()
    }
}

/// ブレークポイントの番地と長さの検査 (置けるスロットがないので、いつも EINVAL)
pub fn parse(_a: &Attr) -> Result<(u64, Ctrl), i64> {
    Err(-22)
}

/// exec: ptrace のものは消える
pub fn flush_ptrace(p: &mut Proc) {
    if let Some(st) = p.hwdbg.as_mut() {
        st.brk = Default::default();
        st.wch = Default::default();
        if st.perf.is_empty() {
            p.hwdbg = None;
        }
    }
}

pub fn slots(_watch: bool) -> usize {
    0
}

/// デバッグの版
pub fn arch() -> u32 {
    0
}

/// 切りかえで走らせる前に: TF はそのプロセスの TrapFrame にあるので、なにもない
pub fn switch_in(_p: &Proc) {}

/// 1 命令ずつ進めているなら、次に戻るときも 1 命令走ってから止まるように
pub fn rewind(p: &Proc, tf: &mut TrapFrame) {
    if p.pt_step {
        tf.rflags |= 1 << 8;
    }
}

/// ユーザーからの #DB: SIGTRAP の (si_code、si_addr)
pub fn exception(tf: &mut TrapFrame) -> Option<(i32, u64)> {
    Some((TRAP_TRACE, tf.rip))
}
