// trap (POSIX): シグナルとシェルの終わり (EXIT) に動かすもの
//   trap 'CMD' SIG...   SIG が来たら (コマンドのあいだで) CMD を動かす。EXIT (0) はシェルが終わるとき
//   trap '' SIG...      無視する
//   trap - SIG...       もとに戻す (trap N SIG... と最初が数でも)
//   trap                一覧
// シグナルのハンドラは印をつけるだけで、動かすのは run_list のコマンドのあいだ。
// fork したサブシェルは、親の trap を受けつがない (in_child。無視 ('') は受けつぐ。x=$(trap) の一覧だけは、親のものを見せる)
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering, AtomicUsize};

static PENDING: AtomicU64 = AtomicU64::new(0);
static mut TRAPS: BTreeMap<i32, String> = BTreeMap::new();
/// 親のシェルの trap (サブシェルで、まだ trap を変えていないあいだの一覧のため)
static mut PARENT: BTreeMap<i32, String> = BTreeMap::new();
/// Ctrl-C が来た (対話するシェルと、read -s)
pub static INT: AtomicBool = AtomicBool::new(false);
/// EXIT の trap を動かすシェル (exit_shell から呼ぶため)
static mut SHELL: *mut super::Shell = std::ptr::null_mut();

/// シグナルでない trap の番号
const ERR: i32 = -1;
const RETURN: i32 = -2;

const SIGS: &[(&str, i32)] = &[
    ("EXIT", 0),
    // bash: コマンドが失敗したとき (set -e で止まるのと同じところ)
    ("ERR", ERR),
    // bash: 関数 (と . のファイル) が終わったとき
    ("RETURN", RETURN),
    ("HUP", 1),
    ("INT", 2),
    ("QUIT", 3),
    ("ILL", 4),
    ("TRAP", 5),
    ("ABRT", 6),
    ("BUS", 7),
    ("FPE", 8),
    ("KILL", 9),
    ("USR1", 10),
    ("SEGV", 11),
    ("USR2", 12),
    ("PIPE", 13),
    ("ALRM", 14),
    ("TERM", 15),
    ("STKFLT", 16),
    ("CHLD", 17),
    ("CONT", 18),
    ("STOP", 19),
    ("TSTP", 20),
    ("TTIN", 21),
    ("TTOU", 22),
    ("URG", 23),
    ("XCPU", 24),
    ("XFSZ", 25),
    ("VTALRM", 26),
    ("PROF", 27),
    ("WINCH", 28),
    ("IO", 29),
    ("PWR", 30),
    ("SYS", 31),
];

/// trap "" で無視しているシグナル。子に渡すときも無視のまま (exec でも SIG_IGN は残る。POSIX と bash と同じ。
/// 前は子でみな既定に戻し、trap "" TTOU のうしろの stty が SIGTTOU で止まった)
pub fn ignored(sig: i32) -> bool {
    traps().get(&sig).is_some_and(|c| c.is_empty())
}

/// trap で決めたもの (無視もふくむ)
pub fn has(sig: i32) -> bool {
    traps().contains_key(&sig)
}

fn traps() -> &'static mut BTreeMap<i32, String> {
    unsafe { &mut *(&raw mut TRAPS) }
}

/// trap を置いたシェル (EXIT を動かすのに使う)
pub fn set_shell(sh: *mut super::Shell) {
    unsafe { SHELL = sh };
}

fn parent() -> &'static mut BTreeMap<i32, String> {
    unsafe { &mut *(&raw mut PARENT) }
}

/// fork した子 (サブシェル) のはじめに: 置いてある trap をはずす。無視しているものは、そのまま (errtrace なら ERR も)
pub fn in_child(errtrace: bool) {
    PENDING.store(0, Ordering::SeqCst);
    *parent() = traps().clone();
    traps().retain(|&sig, cmd| {
        if !cmd.is_empty() && sig > 0 {
            unsafe { libc::signal(sig, libc::SIG_DFL) };
        }
        cmd.is_empty() || errtrace && sig == ERR
    });
}

/// ほかのスクリプトになるとき (#! のないもの): 一覧も空に
pub fn forget() {
    in_child(false);
    parent().clear();
}

/// trap のあるシグナルが来ていて、まだ動かしていないなら、その番号 (wait をやめるため。SIGCHLD は、のぞく: bash と同じ)。
/// int (対話するシェル) なら Ctrl-C も
pub fn arrived(int: bool) -> Option<i32> {
    if int && INT.swap(false, Ordering::Relaxed) {
        return Some(libc::SIGINT);
    }
    let p = PENDING.load(Ordering::SeqCst) & !(1 << libc::SIGCHLD);
    (p != 0).then(|| p.trailing_zeros() as i32)
}

pub fn number(s: &str) -> Option<i32> {
    if let Ok(n) = s.parse::<i32>() {
        return (0..64).contains(&n).then_some(n);
    }
    let up = s.to_uppercase();
    let name = up.strip_prefix("SIG").unwrap_or(&up);
    SIGS.iter().find(|(n, _)| *n == name).map(|(_, v)| *v)
}

fn name(sig: i32) -> String {
    match SIGS.iter().find(|(_, v)| *v == sig) {
        Some((n, v)) if *v <= 0 => n.to_string(),
        Some((n, _)) => format!("SIG{}", n),
        None => sig.to_string(),
    }
}

extern "C" fn on_signal(sig: libc::c_int) {
    PENDING.fetch_or(1 << sig, Ordering::SeqCst);
}

/// trap の組み込みコマンド
pub fn builtin(a: &[String]) -> i32 {
    let a: Vec<&str> = a.iter().map(|s| s.as_str()).filter(|s| *s != "--").collect();
    if a.is_empty() || a == ["-p"] {
        let mut all = parent().clone();
        all.extend(traps().iter().map(|(k, v)| (*k, v.clone())));
        for (sig, cmd) in &all {
            println!("trap -- {} {}", super::quote(cmd), name(*sig));
        }
        return 0;
    }
    if a == ["-l"] {
        for (n, v) in SIGS.iter().filter(|(_, v)| *v > 0) {
            println!("{}) SIG{}", v, n);
        }
        return 0;
    }
    // 最初が数なら、みなもとに戻す (POSIX)
    let (action, sigs) = if a.len() == 1 || a[0].parse::<u32>().is_ok() { ("-", &a[..]) } else { (a[0], &a[1..]) };
    parent().clear();
    let mut st = 0;
    for s in sigs {
        let Some(sig) = number(s) else {
            eprintln!("trap: {}: invalid signal specification", s);
            st = 1;
            continue;
        };
        if sig == libc::SIGKILL || sig == libc::SIGSTOP {
            eprintln!("trap: {}: cannot be trapped", s);
            st = 1;
            continue;
        }
        match action {
            // 呼んだところの ERR と RETURN の trap は、関数の中からは見えない
            "-" if sig < 0 && !seen(sig) => {}
            "-" => {
                traps().remove(&sig);
                if sig > 0 {
                    unsafe { libc::signal(sig, libc::SIG_DFL) };
                    // 対話するシェルは、Ctrl-C や Ctrl-Z で終わったり止まったりしない
                    super::shell_signals();
                }
            }
            "" => {
                traps().insert(sig, String::new());
                if sig > 0 {
                    unsafe { libc::signal(sig, libc::SIG_IGN) };
                }
            }
            cmd => {
                traps().insert(sig, cmd.to_string());
                if sig < 0 && let Some(sh) = unsafe { SHELL.as_ref() } {
                    DEPTH[usize::from(sig == RETURN)].store(sh.funcstack.len(), Ordering::Relaxed);
                }
                if sig > 0 {
                    unsafe {
                        let mut sa: libc::sigaction = std::mem::zeroed();
                        sa.sa_sigaction = on_signal as *const () as usize;
                        sa.sa_flags = libc::SA_RESTART;
                        libc::sigaction(sig, &sa, std::ptr::null_mut());
                    }
                }
            }
        }
    }
    st
}

/// 来たシグナルの trap (コマンドのあいだで動かすもの)。来ていなければ空
pub fn take_pending() -> Vec<String> {
    let p = PENDING.swap(0, Ordering::SeqCst);
    if p == 0 {
        return vec![];
    }
    (1..64).filter(|s| p & (1 << s) != 0).filter_map(|s| traps().get(&s).filter(|c| !c.is_empty()).cloned()).collect()
}

/// ERR と RETURN の trap を置いた関数の深さ (0 は関数の外)。そこから呼んだ関数の中では、set -E / -T のときだけ動く (bash と同じ)
static DEPTH: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];

/// sig (ERR か RETURN) の trap が、いまいるところで見えるか
fn seen(sig: i32) -> bool {
    let sh = unsafe { SHELL };
    sh.is_null() || unsafe { ((*sh).funcstack.len() <= DEPTH[usize::from(sig == RETURN)].load(Ordering::Relaxed)) || if sig == ERR { (*sh).errtrace } else { (*sh).functrace } }
}

/// いまいるところで効く ERR の trap があるか
pub fn on_err() -> bool {
    has(ERR) && seen(ERR)
}

/// 失敗したコマンドのあと: ERR の trap (trap の中の失敗では動かさない)
pub fn take_err() {
    run_pseudo(ERR);
}

/// 関数が終わったとき: RETURN の trap
pub fn run_return() {
    if seen(RETURN) {
        run_pseudo(RETURN);
    }
}

/// 関数から深さ depth のところに戻った: その中で置いた trap は、呼んだところでも効く
pub fn returned(depth: usize) {
    for d in &DEPTH {
        d.fetch_min(depth, Ordering::Relaxed);
    }
}

fn run_pseudo(sig: i32) -> Option<()> {
    static IN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if IN.load(Ordering::Relaxed) {
        return None;
    }
    let cmd = traps().get(&sig).filter(|c| !c.is_empty()).cloned()?;
    IN.store(true, Ordering::Relaxed);
    let sh = unsafe { SHELL };
    if !sh.is_null() {
        let sh = unsafe { &mut *sh };
        let st = sh.status;
        sh.run_source(&cmd, "trap");
        sh.status = st;
    }
    IN.store(false, Ordering::Relaxed);
    Some(())
}

/// シェルが終わるとき: EXIT の trap を 1 回だけ動かす
pub fn run_exit() {
    let Some(cmd) = traps().remove(&0).filter(|c| !c.is_empty()) else { return };
    let sh = unsafe { SHELL };
    if !sh.is_null() {
        let sh = unsafe { &mut *sh };
        let st = sh.status;
        sh.flow = super::Flow::None;
        sh.run_source(&cmd, "trap");
        sh.status = st;
    }
}
