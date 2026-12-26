// SysRq (Linux の CONFIG_MAGIC_SYSRQ: drivers/tty/sysrq.c)。画面やプログラムが止まっても、カーネルが生きていれば、キーボードから
// 直にカーネルに頼める:
//
//   Alt を押したまま SysRq (PrintScreen) を押し、Alt を押したまま字のキー。固まった機械を安全に起こしなおすのは s、u、b の順
//   /proc/sysrq-trigger に字を書く (root。_ から始めれば、つづく字をみな)
//   シリアルの Ctrl-P (プロセスの一覧) と Ctrl-] (すべてのスレッドの状態)。main.rs が debug::register_sysrq でつなぐ
//
//   0-9 端末のレベル     b すぐ起こしなおす      c 落とす         e、i みなに SIGTERM、SIGKILL (init のほか)
//   f メモリをいちばん持つものを終わらせる       l、m、p、t、w 調べもの (CPU、メモリ、プロセス、スレッド、ディスクなどを待つもの)
//   n 実時間のものをふつうに   o 電源を切る      s 書き出す       u ディスクのものをみな、読むだけに
//
// どれを許すかは /proc/sys/kernel/sysrq (0 なにも、1 みな、ほかは印の組)。/proc/sysrq-trigger はそれを見ない。書き出しと読むだけにするのは、
// 眠って待つので、自分のスレッドで。b は、つぎの起動で /proc/ai/crash/kernel から記録を読めるようにしてから (lastwords.rs)
//
// まだ: d (ロック)、j (止めたファイルシステム)、k (SAK)、q (タイマ)、r (キーボードをもどす)、z (ftrace)、R (記録を端末にもう 1 度)、シリアルの BREAK、
// キーの組をしばらく押して起こしなおすもの (reset_seq)
use crate::cell::Bkl;
use crate::proc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicI32, Ordering::Relaxed};

// どれを許すかの印 (Linux の SYSRQ_ENABLE_*)
const LOG: i32 = 2;
const DUMP: i32 = 8;
const SYNC: i32 = 16;
const REMOUNT: i32 = 32;
const SIGNAL: i32 = 64;
const BOOT: i32 = 128;
const RTNICE: i32 = 256;

/// /proc/sys/kernel/sysrq
static ENABLED: AtomicI32 = AtomicI32::new(1);

pub fn enabled() -> i32 {
    ENABLED.load(Relaxed)
}

pub fn set_enabled(v: i32) {
    ENABLED.store(v, Relaxed);
}

struct Op {
    key: u8,
    help: &'static str,
    say: &'static str,
    mask: i32,
    run: fn(u8),
}

/// Linux の sysrq_key_table の順
static OPS: &[Op] = &[
    Op { key: b'0', help: "loglevel(0-9)", say: "Changing Loglevel", mask: LOG, run: loglevel },
    Op { key: b'b', help: "reboot(b)", say: "Resetting", mask: BOOT, run: |_| restart() },
    Op { key: b'c', help: "crash(c)", say: "Trigger a crash", mask: DUMP, run: |_| panic!("sysrq triggered crash") },
    Op { key: b'e', help: "terminate-all-tasks(e)", say: "Terminate All Tasks", mask: SIGNAL, run: |_| signal_all(crate::signal::SIGTERM) },
    Op { key: b'f', help: "memory-full-oom-kill(f)", say: "Manual OOM execution", mask: SIGNAL, run: later },
    Op { key: b'i', help: "kill-all-tasks(i)", say: "Kill All Tasks", mask: SIGNAL, run: |_| signal_all(crate::signal::SIGKILL) },
    Op { key: b'l', help: "show-backtrace-all-active-cpus(l)", say: "Show backtrace of all active CPUs", mask: DUMP, run: |_| cpus() },
    Op { key: b'm', help: "show-memory-usage(m)", say: "Show Memory", mask: DUMP, run: |_| memory() },
    Op { key: b'n', help: "nice-all-RT-tasks(n)", say: "Nice All RT Tasks", mask: RTNICE, run: |_| crate::syscall::normalize_rt_tasks() },
    Op { key: b'o', help: "poweroff(o)", say: "Power Off", mask: BOOT, run: later },
    Op { key: b'p', help: "show-registers(p)", say: "Show Regs", mask: DUMP, run: |_| dump() },
    Op { key: b's', help: "sync(s)", say: "Emergency Sync", mask: SYNC, run: later },
    Op { key: b't', help: "show-task-states(t)", say: "Show State", mask: DUMP, run: |_| crate::println!("{}", threads_text(|_| true)) },
    Op { key: b'u', help: "unmount(u)", say: "Emergency Remount R/O", mask: REMOUNT, run: later },
    Op { key: b'w', help: "show-blocked-tasks(w)", say: "Show Blocked State", mask: DUMP, run: |_| crate::println!("{}", threads_text(|p| p.nointr && p.state == proc::State::Sleeping)) },
];

/// シリアルの Ctrl-P と Ctrl-] から (debug::sysrq)
pub fn handle(key: u8) {
    match key {
        b'p' => dump(),
        b't' => crate::println!("\n{}", threads_text(|_| true)),
        _ => {}
    }
}

/// key の仕事をする (Linux の __handle_sysrq)。check なら、許されているものだけ。知らない字なら、できることの一覧
fn run(key: u8, check: bool) {
    let on = enabled();
    let Some(op) = OPS.iter().find(|o| o.key == if key.is_ascii_digit() { b'0' } else { key }) else {
        let help: Vec<&str> = OPS.iter().map(|o| o.help).collect();
        return crate::println!("sysrq: HELP : {}", help.join(" "));
    };
    if check && on != 1 && on & op.mask == 0 {
        return crate::println!("sysrq: This sysrq operation is disabled.");
    }
    crate::println!("sysrq: {}", op.say);
    (op.run)(key);
}

/// /proc/sysrq-trigger に書いた (Linux の write_sysrq_trigger)。はじめの字だけ。はじめが _ なら、つづく字をみな
pub fn trigger(b: &[u8]) {
    match b {
        [b'_', rest @ ..] => rest.iter().filter(|&&c| c != b'_').for_each(|&c| run(c, false)),
        [c, ..] => run(*c, false),
        [] => {}
    }
}

const ALT: [u16; 2] = [56, 100];
const SHIFT: [u16; 2] = [42, 54];
const SYSRQ: u16 = 99;

/// SysRq を見るキーボードか (Linux の sysrq_ids: キーがあって、左の Alt があるもの)
pub const LEFT_ALT: usize = ALT[0] as usize;

/// キーの番号の字 (Linux の sysrq_xlate。0 は字がない: 押すと一覧が出る)
fn letter(code: u16) -> u8 {
    const ROWS: &[u8; 58] = b"\0\x1b1234567890-=\x7f\tqwertyuiop[]\r\0asdfghjkl;'`\0\\zxcvbnm,./\0*\0 ";
    const PAD: &[u8; 13] = b"789-456+1230\x7f";
    match code {
        0..=57 => ROWS[code as usize],
        71..=83 => PAD[code as usize - 71],
        96 => b'\r',
        98 => b'/',
        _ => 0,
    }
}

/// キーボードごとの、SysRq のとちゅうのようす (Linux の struct sysrq_state)
#[derive(Default)]
pub struct Keys {
    /// 押しているキー (Alt + SysRq の前から。放したことは、渡す)
    down: Vec<u16>,
    /// 押している Alt と Shift、Alt + SysRq のときのもの (0 はなし)
    alt: u16,
    alt_use: u16,
    shift: u16,
    shift_use: u16,
    /// Alt + SysRq を押している: 字のキーは、ここへの頼み
    active: bool,
    /// SysRq を押したことを、ほかに渡していない (放したことも、渡さない)
    hidden: bool,
    /// ほかのキーを押さずに放したら、Alt + SysRq (画面を写す、など) をやりなおして、ほかに渡す
    again: bool,
}

impl Keys {
    /// キー code が押された (1)、くり返した (2)、放された (0) (Linux の sysrq_handle_keypress)。ほかに渡さないなら true
    fn press(&mut self, code: u16, v: i32) -> bool {
        match code {
            _ if ALT.contains(&code) => {
                if v == 0 {
                    self.active &= code != self.alt_use;
                    self.alt = 0;
                } else if v == 1 {
                    self.alt = code;
                    self.again = false;
                }
            }
            _ if SHIFT.contains(&code) => {
                if v != 2 {
                    self.shift = if v == 0 { 0 } else { code };
                }
                if self.active {
                    self.shift_use = self.shift;
                }
            }
            SYSRQ => {
                if v == 1 && self.alt != 0 {
                    (self.active, self.hidden, self.again) = (true, true, true);
                    (self.alt_use, self.shift_use) = (self.alt, self.shift);
                } else if v == 0 && core::mem::take(&mut self.hidden) {
                    return true;
                }
            }
            _ if self.active && v == 1 => {
                self.again = false;
                let c = letter(code);
                if enabled() != 0 {
                    run(if self.shift_use != 0 { c.to_ascii_uppercase() } else { c }, true);
                }
            }
            _ => {}
        }
        let held = self.down.iter().position(|&c| c == code);
        if self.active {
            // 押したままだったものを放したことは、渡す
            return !(v == 0 && held.map(|i| self.down.swap_remove(i)).is_some());
        }
        match (held, v) {
            (Some(i), 0) => drop(self.down.swap_remove(i)),
            (None, 1..) => self.down.push(code),
            _ => {}
        }
        false
    }

    /// まとまったイベント vals から、SysRq のものを抜く (Linux の sysrq_filter)。抜くものがなければ None。Alt + SysRq だけを押して放したなら、
    /// やりなおして渡す Alt の番号も
    pub fn filter(&mut self, vals: &[(u16, u16, i32)]) -> (Option<Vec<(u16, u16, i32)>>, Option<u16>) {
        if enabled() == 0 {
            return (None, None);
        }
        let (mut rest, mut again): (Option<Vec<_>>, _) = (None, None);
        for (i, &e) in vals.iter().enumerate() {
            let was = self.active;
            let hide = match e.0 {
                0 => false,
                1 => self.press(e.1, e.2),
                _ => self.active,
            };
            if was && !self.active && self.again {
                again = Some(self.alt_use);
            }
            match &mut rest {
                None if hide => rest = Some(vals[..i].to_vec()),
                Some(r) if !hide => r.push(e),
                _ => {}
            }
        }
        (rest, again)
    }
}

/// 眠って待つ仕事 (字の番号のビット)。スレッド (disks と others) が受けとる
static JOBS: Bkl<u128> = Bkl::new(0);

fn chan() -> usize {
    &raw const JOBS as usize
}

/// あとで、スレッドで (Linux の schedule_work)
fn later(key: u8) {
    *JOBS.get() |= 1 << key;
    proc::wakeup(chan());
}

/// 起動のとき、書き出しのスレッドのあとに (main.rs)。はじめから作っておく: 頼まれるのは、メモリもないかもしれないとき。
/// 答えないディスクを s と u が待っていても、f と o はできるように、2 つ
pub fn start() {
    if proc::kthread(b"sysrq/disk", disks).is_none() || proc::kthread(b"sysrq", others).is_none() {
        crate::println!("sysrq: no thread");
    }
}

/// keys のうち頼まれたものを、並んでいる順に 1 つ (なければ来るまで眠る)
fn job(keys: &[u8]) -> u8 {
    loop {
        if let Some(&k) = keys.iter().find(|&&k| *JOBS.get() & 1 << k != 0) {
            *JOBS.get() &= !(1 << k);
            return k;
        }
        let _ = proc::sleep(chan());
    }
}

extern "C" fn disks() -> ! {
    loop {
        if job(b"su") == b's' {
            let _ = crate::vfs::sync_all_wait();
            crate::println!("Emergency Sync complete");
        } else {
            crate::vfs::emergency_remount();
            crate::println!("Emergency Remount complete");
        }
    }
}

extern "C" fn others() -> ! {
    loop {
        if job(b"fo") == b'o' {
            crate::syscall::stop_machine(true);
        }
        if !crate::oom::manual() {
            crate::println!("sysrq: OOM request ignored. No task eligible");
        }
    }
}

fn loglevel(key: u8) {
    crate::kmsg::set_console_loglevel(7);
    crate::println!("sysrq: Loglevel set to {}", key - b'0');
    crate::kmsg::set_console_loglevel(key - b'0');
}

/// すぐに (書き出さない。ドライバにも知らせない: Linux の emergency_restart)
fn restart() {
    crate::lastwords::save();
    crate::arch::power::restart();
}

/// init とカーネルのスレッドのほかみなに (Linux の send_sig_all)
fn signal_all(sig: i32) {
    let mut who = Vec::new();
    proc::each_leader(|p| {
        if !p.kthread && p.tgid != 1 {
            who.push(p.tgid);
        }
    });
    for t in who {
        let _ = crate::signal::send_group(t, sig, crate::signal::SigInfo::from(crate::signal::SI_KERNEL));
    }
    crate::kmsg::set_console_loglevel(10);
}

/// CPU ごとに、走っているもの。ここの CPU は、呼んだところも
fn cpus() {
    for c in 0..crate::smp::online() {
        match proc::on_cpu(c) {
            None => crate::println!("CPU{}: backtrace skipped as idling", c),
            Some(p) => {
                let tf = p.tf_ref();
                crate::println!("CPU{}: PID: {} Comm: {} pc {:#x} last system call {} ({:#x}, {:#x})", c, p.pid, p.comm(), tf.pc(), p.last_sys.0, p.last_sys.1, p.last_sys.2);
            }
        }
    }
}

/// Linux の show_mem にあたるもの
fn memory() {
    let kb = |pages: usize| pages * crate::memlayout::PGSIZE / 1024;
    let (dirty, writing) = crate::vfs::dirty_bytes();
    let (swap, left) = crate::vm::swap_totals();
    crate::println!("Mem-Info: total {} kB, free {} kB (min {} kB), page cache {} kB, shmem {} kB", crate::memlayout::ram_size() / 1024, kb(crate::kalloc::nfree()), kb(crate::kalloc::wmark_min()), kb(crate::vm::cached_pages()), kb(crate::tmpfs::shmem_pages()));
    crate::println!("dirty {} kB, writeback {} kB, kernel heap {} of {} kB, swap {} kB, free swap {} kB", dirty / 1024, writing / 1024, crate::heap::used() / 1024, crate::heap::size() / 1024, kb(swap), kb(left));
    proc::each_leader(|p| {
        if let Some(rss) = p.mm_get().map(|m| m.get().pt.rss()).filter(|&n| n > 0) {
            crate::println!("[{:7}] uid {:5} rss {:9} kB oom_score_adj {:5} {}", p.tgid, p.cred.uid, kb(rss), proc::oom_adj(p).0, p.comm());
        }
    });
}

/// Ctrl-P: プロセスの一覧 (デバッグ用)
fn dump() {
    crate::println!();
    for p in proc::live() {
        let st = match p.state {
            proc::State::Runnable => "runnable",
            proc::State::Running => "running",
            proc::State::Sleeping => "sleeping",
            proc::State::Zombie => "zombie",
            proc::State::Unused => "unused",
        };
        let tf = p.tf_ref();
        crate::println!("[{}] pid {} tgid {} ppid {} {} chan {:#x} wake_ns {} pc {:#x} x8 {} x0 {:#x}", p.slot(), p.pid, p.tgid, p.ppid, st, p.chan, p.wake_ns, tf.pc(), tf.sysno(), tf.arg(0));
    }
    crate::println!("ticks {} current {:?}", crate::timer::ticks(), proc::cur());
}

/// スレッドのうち want のもののようす (/proc/threads も)
pub fn threads_text(want: impl Fn(&proc::Proc) -> bool) -> alloc::string::String {
    let mut out = alloc::format!("ticks {}\n  PID  TGID ST CHAN             SYSCALL ARG0             ARG1                 WAKE     RUNS NAME\n", crate::timer::ticks());
    for p in proc::live() {
        if p.state == proc::State::Unused || !want(p) {
            continue;
        }
        let st = match p.state {
            proc::State::Running | proc::State::Runnable => 'R',
            proc::State::Sleeping if proc::parked(p) => 'Z',
            proc::State::Sleeping if p.nointr => 'D',
            proc::State::Sleeping => 'S',
            proc::State::Zombie => 'Z',
            proc::State::Unused => 'X',
        };
        let n = p.comm.iter().position(|&c| c == 0).unwrap_or(16);
        out.push_str(&alloc::format!(
            "{:5} {:5} {}  {:16x} {:7} {:16x} {:16x} {:8} {:8} {}\n",
            p.pid,
            p.tgid,
            st,
            p.chan,
            p.last_sys.0,
            p.last_sys.1,
            p.last_sys.2,
            p.wake_ns / crate::timer::TICK_NS,
            p.nrun,
            core::str::from_utf8(&p.comm[..n]).unwrap_or("?")
        ));
        // poll / select で眠っているなら、見張っている印 (見張るものの場所の下 24 ビット)。* は何でも
        if p.state == proc::State::Sleeping && p.chan == proc::poll_chan() {
            match p.poll_keys.as_ref().and_then(|k| k.keys.as_ref()) {
                None => out.push_str("      poll *\n"),
                Some(k) => {
                    let ks: alloc::vec::Vec<alloc::string::String> = k.iter().take(16).map(|k| alloc::format!("{}", k & 0xffffff)).collect();
                    out.push_str(&alloc::format!("      poll {}\n", ks.join(" ")));
                }
            }
        }
    }
    out
}
