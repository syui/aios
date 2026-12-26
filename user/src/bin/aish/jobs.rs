// ジョブ: パイプラインごとのプロセスグループ、fg / bg / jobs / wait / kill %N
use std::io;

#[derive(Clone, Copy, PartialEq)]
pub enum JobState {
    Running,
    Stopped,
    Done(i32),
}

pub struct Job {
    pub id: usize,
    /// プロセスグループ (ジョブ制御がなければ 0)
    pub pgid: i32,
    /// (pid, 終わっていれば終了ステータス)
    pub pids: Vec<(i32, Option<i32>)>,
    pub cmd: String,
    pub state: JobState,
    /// 状態の変化をもう知らせたか
    pub notified: bool,
    /// 止まったときの端末の設定 (fg で戻す)
    pub tmodes: Option<libc::termios>,
    /// 始めた時刻 (why.rs: pid は使いまわされるので、これよりあとのわけだけ)
    pub start: std::time::Instant,
}

static mut JOBS: Vec<Job> = Vec::new();
pub static mut INTERACTIVE: bool = false;
pub static mut LAST_BG: i32 = 0;
/// シェル自身の端末の設定
pub static mut SHELL_TMODES: Option<libc::termios> = None;

pub fn jobs() -> &'static mut Vec<Job> {
    unsafe { &mut *(&raw mut JOBS) }
}

pub fn interactive() -> bool {
    unsafe { INTERACTIVE }
}

pub fn exit_code(st: i32) -> i32 {
    if libc::WIFSIGNALED(st) { 128 + libc::WTERMSIG(st) } else { libc::WEXITSTATUS(st) }
}

/// set -o pipefail
pub static mut PIPEFAIL: bool = false;
/// 前に前で待ったパイプラインの、コマンドごとのステータス ($PIPESTATUS)
pub static mut PIPESTATUS: Vec<i32> = Vec::new();

pub fn pipestatus() -> Vec<i32> {
    unsafe { (*(&raw const PIPESTATUS)).clone() }
}

/// 回収した子のいちばん多く使ったメモリ (KiB: wait4 の ru_maxrss のいちばん大きなもの。time の %M)
static mut MAXRSS: u64 = 0;

/// いままでの MAXRSS を返して 0 に (time のはじめとおわり)
pub fn take_maxrss() -> u64 {
    unsafe { core::mem::take(&mut *(&raw mut MAXRSS)) }
}

/// waitpid と同じだが、子の rusage の ru_maxrss を MAXRSS に
pub fn wait_child(pid: i32, st: &mut i32, flags: i32) -> i32 {
    let mut ru: libc::rusage = unsafe { std::mem::zeroed() };
    let r = unsafe { libc::wait4(pid, st, flags, &mut ru) };
    if r > 0 {
        unsafe { *(&raw mut MAXRSS) = (*(&raw const MAXRSS)).max(ru.ru_maxrss as u64) };
    }
    r
}

extern "C" fn on_child(_: libc::c_int) {}

/// pids のどれかの様子が変わるまで待つ: (pid、様子)。様子の None は、もう待てない子 (誰かが先に回収した)。
/// trap のあるシグナルが来たら (int なら Ctrl-C でも)、Err(番号) ですぐ戻る (POSIX の wait)
fn wait_change(pids: &[i32], int: bool) -> Result<(i32, Option<i32>), i32> {
    // 見てから眠るまでのあいだに来たものを、のがさないように: ふさいでおき、眠るときだけあける (ppoll)。
    // 子が終わった SIGCHLD でも起きるように、ハンドラを置く
    let mut old: libc::sigset_t = unsafe { std::mem::zeroed() };
    let mut chld: libc::sigaction = unsafe { std::mem::zeroed() };
    unsafe {
        let mut all: libc::sigset_t = std::mem::zeroed();
        libc::sigfillset(&mut all);
        libc::pthread_sigmask(libc::SIG_SETMASK, &all, &mut old);
        libc::sigaction(libc::SIGCHLD, std::ptr::null(), &mut chld);
        if matches!(chld.sa_sigaction, libc::SIG_DFL | libc::SIG_IGN) {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_child as *const () as usize;
            libc::sigaction(libc::SIGCHLD, &sa, std::ptr::null_mut());
        }
    }
    let r = loop {
        let changed = pids.iter().find_map(|&pid| {
            let mut st = 0;
            match wait_child(pid, &mut st, libc::WNOHANG | libc::WUNTRACED) {
                0 => None,
                r => Some((pid, (r > 0).then_some(st))),
            }
        });
        if let Some(c) = changed {
            break Ok(c);
        }
        if let Some(sig) = crate::trap::arrived(int) {
            break Err(sig);
        }
        // aish --mcp にはほかのスレッドもあり、シグナルがそちらへ届くこともあるので、ときどき見なおす
        let tick = libc::timespec { tv_sec: 0, tv_nsec: 100_000_000 };
        let tick = if crate::mcp::main_process() { &tick as *const _ } else { std::ptr::null() };
        unsafe { libc::ppoll(std::ptr::null_mut(), 0, tick, &old) };
        if crate::mcp::stopped() {
            break Err(libc::SIGTERM);
        }
    };
    unsafe {
        if matches!(chld.sa_sigaction, libc::SIG_DFL | libc::SIG_IGN) {
            libc::sigaction(libc::SIGCHLD, &chld, std::ptr::null_mut());
        }
        libc::pthread_sigmask(libc::SIG_SETMASK, &old, std::ptr::null_mut());
    }
    r
}

/// waitpid で分かったことをジョブに書く
pub fn record(pid: i32, st: i32) {
    for j in jobs().iter_mut() {
        let Some(k) = j.pids.iter().position(|(p, _)| *p == pid) else { continue };
        if libc::WIFSTOPPED(st) {
            j.state = JobState::Stopped;
            j.notified = false;
        } else if libc::WIFCONTINUED(st) {
            j.state = JobState::Running;
        } else {
            j.pids[k].1 = Some(exit_code(st));
            if j.pids.iter().all(|(_, s)| s.is_some()) {
                // パイプラインのステータスは最後のコマンドのもの (set -o pipefail なら、しくじった最後のもの)
                let last = j.pids.last().unwrap().1.unwrap();
                let st = if unsafe { PIPEFAIL } { j.pids.iter().rev().filter_map(|(_, s)| *s).find(|&s| s != 0).unwrap_or(0) } else { last };
                j.state = JobState::Done(st);
                j.notified = false;
            }
        }
        return;
    }
}

/// 知らせて消した (終わった) うしろのジョブの、プロセスごとのステータス。あとの wait PID が答えられるように (bash と同じく
/// 覚えておく。新しいものから KEEP まで)
static mut FORGOTTEN: Vec<(i32, i32)> = Vec::new();

fn forget(j: &Job) {
    let f = unsafe { &mut *(&raw mut FORGOTTEN) };
    for &(pid, s) in &j.pids {
        f.retain(|(p, _)| *p != pid);
        f.push((pid, s.unwrap_or(0)));
    }
    let n = f.len().saturating_sub(KEEP);
    f.drain(..n);
}

/// 終わったジョブを覚えておく数
const KEEP: usize = 4096;

/// うしろのジョブの、もう終わった子をひきとる。ステータスはジョブに残すので、あとの wait、wait -n、jobs は同じ答え。ひきとらないと、長く
/// 動くスクリプトが cmd & をくりかえすたびにゾンビが 1 つ残り、箱の pids.max や RLIMIT_NPROC を使いきる。コマンドの切れめごとに
pub fn reap() {
    if jobs().is_empty() {
        return;
    }
    // だれか終わったかを、ひきとらずに見る。ジョブでない子 (コマンド置換など) は、それを待つところのもの
    let mut si: libc::siginfo_t = unsafe { std::mem::zeroed() };
    if unsafe { libc::waitid(libc::P_ALL, 0, &mut si, libc::WEXITED | libc::WNOHANG | libc::WNOWAIT) } != 0 || unsafe { si.si_pid() } == 0 {
        return;
    }
    let left: Vec<i32> = jobs().iter().flat_map(|j| j.pids.iter().filter(|(_, s)| s.is_none()).map(|(p, _)| *p)).collect();
    for pid in left {
        let mut st = 0;
        if unsafe { libc::waitpid(pid, &mut st, libc::WNOHANG) } != pid {
            continue;
        }
        record(pid, st);
        if libc::WIFSIGNALED(st) && !interactive() && let Some(j) = jobs().iter().find(|j| j.pids.iter().any(|(p, _)| *p == pid)) {
            crate::why::killed(pid, libc::WTERMSIG(st), &j.cmd);
        }
    }
    let done = |j: &Job| matches!(j.state, JobState::Done(_));
    for _ in KEEP..jobs().iter().filter(|j| done(j)).count() {
        let old = jobs().iter().position(done).unwrap();
        forget(&jobs().remove(old));
    }
}

/// wait PID: その pid のジョブを待って、そのプロセスのステータス (パイプラインの途中のものでも)。もう知らせて消したもの
/// なら覚えていたステータス、このシェルの子でなければ 127
fn wait_pid(pid: i32, int: bool) -> Result<i32, i32> {
    let found = jobs().iter().enumerate().find_map(|(i, j)| j.pids.iter().position(|(p, _)| *p == pid).map(|k| (i, k)));
    if let Some((idx, k)) = found {
        let s = wait_job(idx, int)?;
        // 終わっていれば foreground が $PIPESTATUS にプロセスごとのステータスを置いている (止まったならジョブは残る)
        let done = jobs().get(idx).is_none_or(|j| !j.pids.iter().any(|(p, _)| *p == pid));
        return Ok(if done { pipestatus().get(k).copied().unwrap_or(s) } else { s });
    }
    if let Some(&(_, s)) = unsafe { &*(&raw const FORGOTTEN) }.iter().rev().find(|(p, _)| *p == pid) {
        return Ok(s);
    }
    eprintln!("wait: pid {} is not a child of this shell", pid);
    Ok(127)
}

pub fn set_tmodes(t: &Option<libc::termios>) {
    if let Some(t) = t {
        unsafe { libc::tcsetattr(0, libc::TCSADRAIN, t) };
    }
}

/// 前のジョブが終わるか止まるまで待つ
pub fn foreground(idx: usize) -> i32 {
    until_done(idx, None).unwrap_or_else(|sig| 128 + sig)
}

/// wait Some(int): wait の組み込み (trap のあるシグナルや、int なら Ctrl-C で、Err(番号) で戻る)
fn until_done(idx: usize, wait: Option<bool>) -> Result<i32, i32> {
    // 前で動いていたものがシグナルで終わり、端末のモードをまだ消していない (出力の先が先に終わっただけの PIPE はのぞく)
    let mut died = false;
    let status = loop {
        let j = &mut jobs()[idx];
        match j.state {
            JobState::Done(s) => {
                let all: Vec<i32> = j.pids.iter().map(|(_, s)| s.unwrap_or(0)).collect();
                unsafe { *(&raw mut PIPESTATUS) = all };
                let (pids, start, cmd): (Vec<i32>, _, String) = (j.pids.iter().map(|(p, _)| *p).collect(), j.start, j.cmd.clone());
                jobs().remove(idx);
                crate::why::after_job(&pids, start, s, &cmd);
                break s;
            }
            JobState::Stopped => {
                j.notified = true;
                if interactive() {
                    let mut t: libc::termios = unsafe { std::mem::zeroed() };
                    if unsafe { libc::tcgetattr(0, &mut t) } == 0 {
                        j.tmodes = Some(t);
                    }
                    eprintln!("\n[{}]+  {:<24}{}", j.id, state_text(j.state), j.cmd);
                }
                break 128 + libc::SIGTSTP;
            }
            JobState::Running => {}
        }
        let Some(&(pid, _)) = j.pids.iter().find(|(_, s)| s.is_none()) else {
            j.state = JobState::Done(0);
            continue;
        };
        let mut st = 0;
        let r = match wait {
            Some(int) => {
                let left: Vec<i32> = j.pids.iter().filter(|(_, s)| s.is_none()).map(|(p, _)| *p).collect();
                match wait_change(&left, int)? {
                    (p, Some(s)) => {
                        st = s;
                        p
                    }
                    (p, None) => {
                        lost(p);
                        continue;
                    }
                }
            }
            None => wait_child(pid, &mut st, libc::WUNTRACED),
        };
        if r > 0 {
            if libc::WIFSIGNALED(st) {
                died |= interactive() && wait.is_none() && libc::WTERMSIG(st) != libc::SIGPIPE;
                // 知らせる字が代わりの画面といっしょに消えないように、知らせる前に。パイプラインのほかのものがまだ端末を使っていれば、あとで
                if died && jobs()[idx].pids.iter().all(|&(p, s)| p == pid || s.is_some()) {
                    crate::edit::reset_terminal();
                    died = false;
                }
                crate::why::killed(pid, libc::WTERMSIG(st), &jobs()[idx].cmd);
            }
            record(r, st);
        } else if io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
            lost(pid);
        }
        // Ctrl-C でシェルのハンドラが動くと EINTR で戻るので、待ちなおす
    };
    if interactive() {
        if died {
            crate::edit::reset_terminal();
        }
        // 端末をシェルに戻し、設定も戻す
        unsafe { libc::tcsetpgrp(0, libc::getpgrp()) };
        set_tmodes(unsafe { &*(&raw const SHELL_TMODES) });
    }
    Ok(status)
}

/// もう待てない子 (誰かが先に回収した): 0 で終わったことに
fn lost(pid: i32) {
    record(pid, 0);
}

/// うしろのジョブの様子を集めて、変わったものを知らせる (プロンプトの前に)
pub fn report_jobs() {
    loop {
        let mut st = 0;
        let r = wait_child(-1, &mut st, libc::WNOHANG | libc::WUNTRACED | libc::WCONTINUED);
        if r <= 0 {
            break;
        }
        record(r, st);
    }
    jobs().retain_mut(|j| {
        if j.notified {
            return true;
        }
        j.notified = true;
        if j.state != JobState::Running {
            eprintln!("[{}]+  {:<24}{}", j.id, state_text(j.state), j.cmd);
        }
        let done = matches!(j.state, JobState::Done(_));
        if done {
            forget(j);
        }
        !done
    });
}

/// jobs などに出す状態
pub fn state_text(s: JobState) -> String {
    match s {
        JobState::Running => "Running".into(),
        JobState::Stopped => "Stopped".into(),
        JobState::Done(0) => "Done".into(),
        JobState::Done(s) if s > 128 => match s - 128 {
            libc::SIGHUP => "Hangup".into(),
            libc::SIGINT => "Interrupt".into(),
            libc::SIGQUIT => "Quit".into(),
            libc::SIGKILL => "Killed".into(),
            libc::SIGABRT => "Aborted".into(),
            libc::SIGBUS => "Bus error".into(),
            libc::SIGILL => "Illegal instruction".into(),
            libc::SIGFPE => "Floating point exception".into(),
            libc::SIGTRAP => "Trace/breakpoint trap".into(),
            libc::SIGSYS => "Bad system call".into(),
            libc::SIGSEGV => "Segmentation fault".into(),
            libc::SIGPIPE => "Broken pipe".into(),
            libc::SIGTERM => "Terminated".into(),
            n => format!("Signal {}", n),
        },
        JobState::Done(s) => format!("Exit {}", s),
    }
}

/// %N / %% / 省略 (いちばん新しいジョブ) からジョブの添字
pub fn find_job(arg: Option<&String>) -> Result<usize, String> {
    let js = jobs();
    let spec = arg.map(|s| s.as_str()).unwrap_or("%%");
    let idx = match spec {
        "%%" | "%+" | "%" => js.len().checked_sub(1),
        s => s.strip_prefix('%').and_then(|n| n.parse::<usize>().ok()).and_then(|n| js.iter().position(|j| j.id == n)),
    };
    idx.ok_or_else(|| format!("{}: no such job", spec))
}

pub fn job_builtin(args: &[String]) -> Option<i32> {
    let name = args[0].as_str();
    let res = match name {
        "jobs" => {
            report_jobs_quiet();
            for j in jobs().iter() {
                println!("[{}]   {:<24}{}", j.id, state_text(j.state), j.cmd);
            }
            // 終わったものは一度見せたら消す
            jobs().retain(|j| {
                let done = matches!(j.state, JobState::Done(_));
                if done {
                    forget(j);
                }
                !done
            });
            Ok(0)
        }
        "fg" | "bg" => find_job(args.get(1)).and_then(|idx| if matches!(jobs()[idx].state, JobState::Done(_)) { Err("job has terminated".into()) } else { Ok(idx) }).map(|idx| {
            let j = &mut jobs()[idx];
            let target = if j.pgid > 0 { -j.pgid } else { j.pids[0].0 };
            if name == "fg" {
                println!("{}", j.cmd);
                if interactive() && j.pgid > 0 {
                    unsafe { libc::tcsetpgrp(0, j.pgid) };
                    set_tmodes(&j.tmodes.take());
                }
                j.state = JobState::Running;
                unsafe { libc::kill(target, libc::SIGCONT) };
                foreground(idx)
            } else {
                println!("[{}]+ {} &", j.id, j.cmd);
                j.state = JobState::Running;
                unsafe { libc::kill(target, libc::SIGCONT) };
                0
            }
        }),
        // wait PID... / wait %N...: それだけを待って、最後のもののステータス (POSIX。前はいつもみなを待ち、最後に終わった
        // ジョブのステータスを返していた)。引数がなければ、うしろのジョブをみな待って 0
        "wait" => Ok(wait(&args[1..]).unwrap_or_else(|sig| 128 + sig)),
        // kill %N はジョブのグループへ。それ以外は /bin/kill に任せる
        "kill" if args.iter().any(|a| a.starts_with('%')) => {
            // -SIG、-s SIG、-n 番号
            let (name, to) = match args.get(1).map(|a| a.as_str()) {
                Some("-s" | "-n") => (args.get(2).map(|a| a.as_str()), &args[3.min(args.len())..]),
                Some(a) if a.starts_with('-') && a != "--" => (Some(&a[1..]), &args[2..]),
                _ => (Some("TERM"), &args[1..]),
            };
            let Some(sig) = name.and_then(crate::trap::number) else {
                eprintln!("kill: {}: invalid signal specification", name.unwrap_or(""));
                return Some(1);
            };
            let mut st = 0;
            for a in to.iter().filter(|a| *a != "--") {
                if let Ok(pid) = a.parse::<i32>() {
                    if unsafe { libc::kill(pid, sig) } != 0 {
                        eprintln!("kill: ({}) - {}", pid, crate::last_err());
                        st = 1;
                    }
                    continue;
                }
                match find_job(Some(a)) {
                    // (もうひきとった番号は、ほかのプロセスのものかもしれない)
                    Ok(idx) if matches!(jobs()[idx].state, JobState::Done(_)) => {
                        eprintln!("kill: {}: no such process", a);
                        st = 1;
                    }
                    Ok(idx) => {
                        let j = &jobs()[idx];
                        let target = if j.pgid > 0 { -j.pgid } else { j.pids[0].0 };
                        unsafe { libc::kill(target, sig) };
                        if sig != libc::SIGCONT && j.state == JobState::Stopped {
                            unsafe { libc::kill(target, libc::SIGCONT) };
                        }
                    }
                    Err(e) => {
                        eprintln!("kill: {}", e);
                        st = 1;
                    }
                }
            }
            Ok(st)
        }
        _ => return None,
    };
    Some(res.unwrap_or_else(|e| {
        eprintln!("{}: {}", name, e);
        1
    }))
}

/// wait [-n] [PID か %N ...]: それだけを待って、最後のもののステータス (POSIX)。なければ、うしろのジョブをみな待って 0。
/// -n は、どれか 1 つが終わるまで。待つものがなければ 127
fn wait(args: &[String]) -> Result<i32, i32> {
    let int = interactive();
    crate::trap::INT.store(false, std::sync::atomic::Ordering::Relaxed);
    let n = args.iter().take_while(|a| a.starts_with('-') && a.len() > 1).count();
    let (flags, ids) = (args[..n].concat(), &args[n..]);
    let want = |j: &Job| ids.is_empty() || ids.iter().any(|a| j.pids.iter().any(|(p, _)| *a == p.to_string()) || *a == format!("%{}", j.id));
    if flags.contains('n') {
        loop {
            if let Some(idx) = jobs().iter().position(|j| want(j) && matches!(j.state, JobState::Done(_))) {
                return wait_job(idx, int);
            }
            let left: Vec<i32> = jobs().iter().filter(|j| want(j)).flat_map(|j| j.pids.iter().filter(|(_, s)| s.is_none()).map(|(p, _)| *p)).collect();
            if left.is_empty() {
                return Ok(127);
            }
            match wait_change(&left, int)? {
                (p, Some(st)) => record(p, st),
                (p, None) => lost(p),
            }
        }
    }
    let mut s = 0;
    if ids.is_empty() {
        while let Some(idx) = jobs().iter().position(|j| j.state == JobState::Running) {
            wait_job(idx, int)?;
        }
        jobs().retain(|j| {
            let done = matches!(j.state, JobState::Done(_));
            if done {
                forget(j);
            }
            !done
        });
    }
    for a in ids {
        s = if a.starts_with('%') {
            match find_job(Some(a)) {
                Ok(idx) => wait_job(idx, int)?,
                Err(e) => {
                    eprintln!("wait: {}", e);
                    127
                }
            }
        } else if let Ok(pid) = a.parse::<i32>() {
            wait_pid(pid, int)?
        } else {
            eprintln!("wait: `{}': not a pid or valid job spec", a);
            2
        };
    }
    Ok(s)
}

/// jobs の前に、終わったものの状態だけ集める (知らせは jobs の表示で)
pub fn report_jobs_quiet() {
    loop {
        let mut st = 0;
        let r = wait_child(-1, &mut st, libc::WNOHANG | libc::WUNTRACED | libc::WCONTINUED);
        if r <= 0 {
            break;
        }
        record(r, st);
    }
    for j in jobs().iter_mut() {
        j.notified = true;
    }
}

/// wait 用: 端末は動かさずに待つ (int: 対話するシェルなので、Ctrl-C でやめる)
fn wait_job(idx: usize, int: bool) -> Result<i32, i32> {
    let was = unsafe { INTERACTIVE };
    unsafe { INTERACTIVE = false };
    let s = until_done(idx, Some(int));
    unsafe { INTERACTIVE = was };
    s
}

pub fn last_bg() -> i32 {
    unsafe { LAST_BG }
}

/// 作ったプロセスをジョブにする。前で動くなら終わるか止まるまで待つ
pub fn add_job(pgid: i32, pids: Vec<i32>, text: &str, bg: bool) -> i32 {
    if pids.is_empty() {
        return 1;
    }
    let id = jobs().iter().map(|j| j.id).max().unwrap_or(0) + 1;
    let last_pid = *pids.last().unwrap();
    jobs().push(Job { id, pgid, pids: pids.into_iter().map(|p| (p, None)).collect(), cmd: text.to_string(), state: JobState::Running, notified: true, tmodes: None, start: std::time::Instant::now() });
    if bg {
        unsafe { LAST_BG = last_pid };
        if interactive() {
            eprintln!("[{}] {}", id, last_pid);
        }
        reap();
        return 0;
    }
    let s = foreground(jobs().len() - 1);
    reap();
    s
}
