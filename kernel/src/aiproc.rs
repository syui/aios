// /proc/ai: AI (aish の MCP のツール) が読むための、カーネルの中の様子。どれも 1 行 1 つの JSON。
// 読み書きできるのは root と wheel の人だけ (allowed)。
//   threads   すべてのスレッド: 状態、最後のシステムコール、眠っていれば何を (futex / 見張っている fd / channel)、
//             どれだけ (slept_s) 待っているか (ai_threads)
//   prof      区間 (part:what) ごとの回数と時間と、part (kernel.json の名前) ごとの割合 (prof.rs。ctl に prof on で数える)
//   kernel    kernel/kernel.json: ファイルごとの core (起動して /init が動くのに要るもの) と extra、quirk (ある機械や
//             プログラムのつごうで入れた手当て。cause と until つき) の一覧。だれでも読める
//   heap      カーネルのヒープ: 使っている、いちばん多かった、空きのいちばん大きなかたまり、取れなかった回数 (heap_json)
//   bkl       大きなロックの統計 (lockstat::json)。ctl に bkl reset で 0 から
//   mem       メモリの中: RAM の空き、カーネルのヒープとスタック、ページキャッシュ (ファイルごとも)、MAP_SHARED の
//             ページ、tmpfs、スワップ、ページフォルト、メモリを多く使っているプロセス (mem_json)
//   fs        ファイルシステムの中: マウントごとの様子 (ext4 のブロックキャッシュ、ジャーナル、inode の覚え。tmpfs の
//             ページ)、パスの覚え、開いているファイルの数、区画ごとのディスクの読み書き (fs_json)
//   fw        ファイアウォール (nftables.rs、nfhook.rs、conntrack.rs) の様子: まとめ、基の鎖 (通った数、policy まで
//             来た数)、決まり (当たった数、さいごに当たってからの時間、短い式。counter がなくても数える)、集まりの要素の数、
//             落としたもの (新しい順に 64: フック、口、組、どの決まりか、reject)、conntrack の数とつながり、さいごの trace
//   fail      わざとしくじらせる決まり (fail.rs) のいまの様子: 相手、何を、あと何回、効いた数。ctl の fail で決める
//   parts     切れるところ (parts.rs) のいまの様子: 切ってあるか、動かしたまま変えられるか。だれでも読める
//   trace     カーネルの中の出来事の記録 (trace.rs): システムコールの入りと出、スレッドの切りかえ、眠りと起こし、
//             割り込み、ディスクの読み書き、ページフォルト、exec と exit。ctl の trace on で始める。aish の trace
//   fd/PID    そのプロセスの fd: 何か、読める・書ける・閉じた、読まれずに残っているもの
//   stack/TID スレッドのレジスタ、スタック (sp から 64 KiB まで、16 進)、ファイルを写している地図 (ai_stack)。
//             aish-sys がファイルの .eh_frame でたどる
//   crash/N   落ちた (フォールトや abort で終わった) プロセスの、終わるまぎわのレジスタ、スタック、地図 (crash.rs)。自分の
//             プロセスのものなら、だれでも読める
//   ctl       調べもののスイッチ (書く。読むと書けるものの一覧):
//               kick PID      その PID の futex で眠っているスレッドをみな起こす (起こしが消えたのかを確かめる。
//                             futex はわけもなく起きてよいので、こわれない)
//               raw TID       そのスレッドのレジスタとスタック (32 KiB) を kmsg に (外で .eh_frame でたどる)
//               pcmiss on|off ページキャッシュに無かったものを kmsg に
//               strace NAME   /proc/strace と同じ (+NAME でうまくいったものも、空で止める)
//               bkl reset     /proc/bkl を 0 から
//               bkl selftest  BKL が守るもの (cell::Bkl) の見はりが効いているか (BKL を放して触る。kmsg に bkl: selftest ok)
//               heap trace on|off  /proc/ai/heap に、ヒープをいま多く持っている場所 (呼び出しの番地) も出す
//               heap check    ヒープの空きの管理 (tlsf) の決まりを確かめて kmsg に (heap: check ok / FAILED)
//               heap most     ヒープをいちばん多く持っているプロセスを kmsg に (数えるあいだ、だれもヒープから取れない)
//               heap poison on|off  返したブロックを 0x6b で埋め、置き場から出すときに変わっていれば知らせる
//               heap quarantine SIZE  poison のあいだ、SIZE バイトのブロックをとりおき、大きなロックの出入りで見る (0 で切る)
//               page poison on|off  返したページを 0xa5 で埋め、出すときと、数が 0 のページの put を知らせる
//               heap hog N    N MiB をわざと取って持っておく (足りなくなったときの道: 足す、捨てる、ENOMEM。0 で返す)
//               page cycle    空いている物理ページを (少し残して) みな取ってから返す (RAM をひととおり使ったあとの様子)
//               page check    物理ページの空き (buddy: kalloc.rs) の決まりを確かめて kmsg に (page: check ok / FAILED)
//               prof on|off   カーネルの中の区間 (debug::span と prof::span) ごとの回数と時間を 0 から数える。/proc/ai/prof で読む
//               lockbench     スピンロック、ヒープ、大きなロック、時計、物理ページの 1 回の時間を kmsg に (lockstat.rs)
//               fail pid N|name NAME sys NR|all ERRNO [TIMES]  そのプロセスのシステムコール (番号か名前か、みな) を、
//                             動かさずに -ERRNO に (TIMES 回。既定 1)。fail ... heap [TIMES] はカーネルのヒープの alloc を
//                             耐えるところで (ENOMEM)、fail ... oom [TIMES] は耐えないところで (予備と oom.rs)、
//                             fail ... page [TIMES] は物理ページを、取れないことに。fail off でやめる。/proc/ai/fail で見る
//               part NAME off|on  切れるところ (kernel.json の off) を、動かしたまま切る・入れる (使うたびに見るもの
//                             だけ: システムコールと quirk。装置と aiproc はできない)。/proc/ai/parts で見る
//               trace on [NAME]|off|clear  出来事の記録を始める (NAME があれば、その名前で始まるプロセスのシステム
//                             コールとフォルトだけ)、止める、空にする (/proc/ai/trace)
//               fw trace in|out eth0|lo tcp|udp|icmp SRC[:PORT] DST[:PORT] [FLAGS]  決まりを写したものに作った
//                             パケットを通してみる (counter も conntrack も変えない)。道は /proc/ai/fw の trace の行
//               panic [TEXT]  カーネルを panic させる (root だけ。panic の出力とバックトレースを確かめる。Linux の
//                             sysrq-trigger の c と同じ)
//               stack exhaust  カーネルのスタックをわざとあふれさせる (root だけ。ガードのページで止まって panic するかを
//                             確かめる: kstack.rs。Linux の lkdtm の EXHAUST_STACK と同じ)
use alloc::format;
use alloc::string::String;
use crate::debug::esc;
use crate::proc::{self, State};
use crate::{heap, kalloc};

/// wheel (sudo できる人。aiosd と同じ)。/proc/ai/ctl は root:wheel の 0664
pub const WHEEL: u32 = 10;

/// /proc/ai を読み書きしてよいか: root か wheel の人で、user の namespace の中 (aibox --root) でないこと。
/// すべてのプロセスの中身 (待っているアドレス、fd、レジスタ) が見えるので。wheel の人はもともと sudo で見られる。
/// Claude の aish は aibox の中 (landlock で sudo が効かず、PID の namespace も別) で動くので、
/// wheel なら PID の namespace の中でも読める。番号はいつも本当のもの (はじめの namespace の)。
/// 書く (ctl) のは、aibox なら -w /proc/ai/ctl があるときだけ (landlock)
pub fn allowed() -> bool {
    let c = crate::proc::current_cred_ref();
    (c.euid == 0 || c.in_group(WHEEL)) && c.ns.user.is_none()
}

/// だれのことを書いたものか (しくじったわけ、落ちたプログラムの記録): 実 uid と、いた user と PID の namespace
#[derive(Clone, Copy, PartialEq)]
pub struct Who {
    uid: u32,
    user: u32,
    pid: u32,
}

impl Who {
    pub const NONE: Who = Who { uid: 0, user: 0, pid: 0 };

    pub fn of(p: &proc::Proc) -> Who {
        Who { uid: p.cred.uid, user: p.cred.ns.user_id() as u32, pid: p.pid_ns.as_ref().map_or(0, |n| n.id as u32) }
    }

    /// いま読む人。None は、みな見てよい人 (allowed)
    pub fn reader() -> Option<Who> {
        if allowed() { None } else { proc::try_current().map(|p| Who::of(p)).or(Some(Who::NONE)) }
    }

    /// r が見てよいか: 同じ uid で、r が箱 (user か PID の namespace) の中の人なら、その箱のもの。箱の中のものは、箱を動かした人の uid の
    /// ままなので、uid だけでは、外のその人のものがみな見えてしまう (パス、落ちたプログラムのスタックの中身)
    pub fn seen_by(&self, r: &Who) -> bool {
        self.uid == r.uid && (r.user == crate::ns::INIT_USER as u32 || r.user == self.user) && (r.pid == 0 || r.pid == self.pid)
    }
}

/// /proc/ai/fd/PID
pub fn fds_json(tgid: u32) -> Result<String, i64> {
    let l = crate::proc::find_leader(tgid).ok_or(-2)?;
    let files = l.files.as_ref().ok_or(-2)?;
    let mut out = String::new();
    let t = files.get();
    for i in 0..t.fds.len() {
        let Some((f, _)) = t.get_other(i as u64) else { continue };
        let Ok(of) = f.try_borrow() else {
            out.push_str(&format!("{{\"fd\":{},\"busy\":true}}\n", i));
            continue;
        };
        let (r, w, h) = of.readiness();
        out.push_str(&format!("{{\"fd\":{},\"what\":\"{}\",\"r\":{},\"w\":{},\"hup\":{}", i, esc(&of.describe()), r, w, h));
        // POLLPRI (cgroup.events や /proc/ai/crash/last の、読んでから変わった知らせ) は、いつも読めるファイルでは r と別
        if of.poll_mask().is_some_and(|m| m & crate::file::POLLPRI != 0) {
            out.push_str(",\"pri\":true");
        }
        if let Some(n) = of.pending() {
            out.push_str(&format!(",\"pending\":{}", n));
        }
        out.push_str("}\n");
    }
    Ok(out)
}

/// /proc/ai/mem: 1 行の JSON。数はページ (page = 4096 バイト) か、バイト (ヒープ、vsize、ファイルの大きさ)
pub fn mem_json() -> String {
    use core::sync::atomic::Ordering::Relaxed;
    let pg = crate::memlayout::PGSIZE;
    let (hsize, hused, hpeak, hblocks, hbig, hfree, hfails) = crate::heap::stats();
    let (hgrown, hreclaims, hreserve, hemerg) = crate::heap::stats_more();
    let (swt, swf) = crate::swap::totals();
    let (tmp, tmp_limit) = crate::tmpfs::stats();
    let (shp, shd) = crate::vm::shared_stats();
    // メモリを多く使っているプロセス (rss の多い順に 10。アドレス空間を分けているスレッドは 1 つ)
    let mut procs: alloc::vec::Vec<(u32, String, usize, usize)> = alloc::vec::Vec::new();
    let mut seen: alloc::vec::Vec<usize> = alloc::vec::Vec::new();
    for p in crate::proc::all_leader_procs() {
        let Some(mm) = p.mm.as_ref() else { continue };
        if seen.contains(&mm.id()) {
            continue;
        }
        seen.push(mm.id());
        let m = mm.get();
        let name = core::str::from_utf8(&p.comm).unwrap_or("").trim_end_matches('\0').into();
        let _h = m.pt.hold();
        procs.push((p.tgid, name, m.pt.rss(), m.pt.vsize()));
    }
    procs.sort_by_key(|x| core::cmp::Reverse(x.2));
    procs.truncate(10);
    // 空きページの、大きさ (2^k ページ) ごとのかたまりの数 (buddy: kalloc.rs) と、まだまとめていない 1 枚ずつのもの
    let (blocks, hot) = crate::kalloc::orders();
    let procs: alloc::vec::Vec<String> = procs.iter().map(|(pid, name, rss, vs)| format!("{{\"pid\":{},\"name\":\"{}\",\"rss\":{},\"vsize\":{}}}", pid, esc(name), rss, vs)).collect();
    format!(
        "{{\"page\":{},\"ram\":{{\"total\":{},\"free\":{},\"min_free\":{},\"blocks\":[{}],\"hot\":{}}},\"kernel\":{{\"heap\":{{\"size\":{},\"used\":{},\"peak\":{},\"free\":{},\"free_blocks\":{},\"largest_free\":{},\"fails\":{},\"grown\":{},\"reclaims\":{},\"reserve_used\":{},\"emergencies\":{},\"oom_kills\":{},\"memcg_oom_kills\":{}}},\"stacks\":{}}},\"page_cache\":{},\"shared\":{{\"pages\":{},\"dirty\":{}}},\"tmpfs\":{{\"pages\":{},\"limit\":{},\"inodes\":{}}},\"swap\":{{\"total\":{},\"used\":{},\"in\":{},\"out\":{}}},\"faults\":{{\"all\":{},\"fast\":{}}},\"procs\":[{}]}}\n",
        pg,
        crate::memlayout::ram_size() / pg,
        crate::kalloc::nfree(),
        crate::kalloc::wmark_min(),
        blocks.iter().map(|n| format!("{}", n)).collect::<alloc::vec::Vec<_>>().join(","),
        hot,
        hsize,
        hused,
        hpeak,
        hfree,
        hblocks,
        hbig,
        hfails,
        hgrown,
        hreclaims,
        hreserve,
        hemerg,
        crate::oom::kills()[0],
        crate::oom::kills()[1],
        crate::kstack::mapped_bytes(),
        crate::vm::page_cache_json(),
        shp,
        shd,
        tmp,
        tmp_limit,
        crate::tmpfs::inodes(),
        swt,
        swt - swf,
        crate::swap::PSWPIN.load(Relaxed),
        crate::swap::PSWPOUT.load(Relaxed),
        crate::smp::FAULTS.load(Relaxed),
        crate::smp::FAST_FAULTS.load(Relaxed),
        procs.join(",")
    )
}

/// /proc/ai/fs: 1 行の JSON
pub fn fs_json() -> String {
    // 開いているファイル (fork や dup で分けているものは 1 つ) と、fd の表を持つプロセスの数
    let mut seen: alloc::collections::BTreeSet<usize> = alloc::collections::BTreeSet::new();
    let mut nprocs = 0;
    for p in crate::proc::all_leader_procs() {
        let Some(files) = p.files.as_ref() else { continue };
        nprocs += 1;
        for f in files.get().fds.iter().flatten() {
            seen.insert(alloc::rc::Rc::as_ptr(&f.file) as *const u8 as usize);
        }
    }
    // 区画ごとの読み書き (0 はディスク全体。何もしていない区画は出さない)
    let mut disk = alloc::vec::Vec::new();
    let mut parts = crate::block::parts();
    if !parts.iter().any(|p| p.num == 0) {
        parts.insert(0, crate::block::Part { start: 0, len: 0, num: 0, disk: 0 });
    }
    for p in parts {
        let io = crate::block::io_stats(p.num);
        if p.num != 0 && io.iter().all(|&x| x == 0) {
            continue;
        }
        disk.push(format!(
            "{{\"part\":\"{}\",\"reads\":{},\"read_sectors\":{},\"read_ms\":{},\"writes\":{},\"write_sectors\":{},\"write_ms\":{}}}",
            esc(&crate::block::part_name(&p)),
            io[0],
            io[1],
            io[2],
            io[3],
            io[4],
            io[5]
        ));
    }
    format!(
        "{{\"mounts\":{},\"paths\":{},\"files\":{{\"open\":{},\"procs\":{}}},\"locks\":{{\"held\":{},\"waiting\":{}}},\"disk\":[{}]}}\n",
        crate::vfs::mounts_json(),
        crate::vfs::paths_json(),
        seen.len(),
        nprocs,
        crate::locks::stats().0,
        crate::locks::stats().1,
        disk.join(",")
    )
}

pub const CTL_HELP: &str = "kick PID\nraw TID\npcmiss on|off\nstrace NAME\nbkl reset\nbkl selftest\nheap trace on|off\nheap check\nheap most\nheap poison on|off\nheap quarantine SIZE\nheap hog N\npage cycle\npage check\npage poison on|off\nprof on|off\nlockbench\ntrace on [NAME]|off|clear\npart NAME off|on\nfw trace in|out eth0|lo tcp|udp|icmp SRC[:PORT] DST[:PORT] [syn|ack|synack|fin|rst]\nfail pid N|name NAME sys NR|all ERRNO [TIMES] | heap [TIMES] | oom [TIMES] | page [TIMES]\nfail off\npanic [TEXT]\n";

/// /proc/ai/ctl に書いたもの (root と wheel だけ。呼ぶ側で allowed を確かめる)
pub fn ctl(b: &[u8]) -> Result<(), i64> {
    let s = core::str::from_utf8(b).map_err(|_| crate::why::inval())?.trim();
    let (cmd, arg) = s.split_once(' ').map_or((s, ""), |(c, a)| (c, a.trim()));
    let num = || arg.parse::<u32>().map_err(|_| crate::why::inval());
    match cmd {
        "kick" => {
            let n = crate::futex::kick(num()?);
            crate::println!("futex kick {}: woke {}", arg, n);
        }
        "raw" => raw_dump(num()?),
        "pcmiss" => crate::vm::MISS_LOG.store(arg != "off", core::sync::atomic::Ordering::Relaxed),
        "strace" => crate::trace::strace_set(arg.as_bytes()),
        "bkl" if arg == "reset" || arg == "all" => crate::lockstat::reset(arg == "all"),
        "bkl" if arg == "selftest" => crate::cell::selftest(),
        "heap" if arg == "trace on" || arg == "trace off" => crate::heap::trace(arg == "trace on"),
        "heap" if arg.starts_with("hog ") => {
            heap_hog(arg[4..].trim().parse::<usize>().map_err(|_| crate::why::inval())?);
        }
        "heap" if arg == "check" => crate::heap::check(),
        "heap" if arg == "most" => {
            let h = crate::heap::hoard(|_| true);
            crate::println!("heap: pid {} holds the most, about {} KiB", h.tgid, h.bytes / 1024);
        }
        "heap" if arg == "poison on" || arg == "poison off" => crate::heap::POISON.store(arg == "poison on", core::sync::atomic::Ordering::Relaxed),
        "heap" if arg.starts_with("quarantine ") => {
            crate::heap::quarantine(arg[11..].trim().parse::<usize>().map_err(|_| crate::why::inval())?);
        }
        "page" if arg == "cycle" => {
            let n = page_cycle();
            crate::println!("page cycle: {} pages taken and given back ({} free)", n, crate::kalloc::nfree());
        }
        "page" if arg == "check" => crate::kalloc::check(),
        "page" if arg == "poison on" || arg == "poison off" => crate::kalloc::POISON.store(arg == "poison on", core::sync::atomic::Ordering::Relaxed),
        "prof" if arg == "on" || arg == "off" => crate::prof::set(arg == "on"),
        "lockbench" => crate::lockstat::run(),
        "trace" => crate::trace::ctl(arg)?,
        "fail" => crate::fail::ctl(arg)?,
        "fw" => {
            let (sub, rest) = arg.split_once(' ').map_or((arg, ""), |(a, b)| (a, b.trim()));
            match sub {
                "trace" => crate::nfhook::trace_cmd(rest)?,
                _ => return Err(crate::why::inval()),
            }
        }
        "part" => {
            let (name, how) = arg.split_once(' ').ok_or_else(|| crate::why::inval())?;
            let on = match how.trim() {
                "on" => true,
                "off" => false,
                _ => return Err(crate::why::inval()),
            };
            crate::parts::set(name.trim(), on)?;
        }
        "panic" => {
            const EPERM: i64 = 1;
            if crate::proc::current().cred.euid != 0 {
                return Err(-EPERM);
            }
            panic!("/proc/ai/ctl: {}", if arg.is_empty() { "panic" } else { arg });
        }
        "lockup" => {
            const EPERM: i64 = 1;
            if crate::proc::current().cred.euid != 0 {
                return Err(-EPERM);
            }
            // たしかめ用に止まる (lastwords.rs の 3 つの見張り): 大きなロックを持ったまま、大きなロックなしでほかのロックを待って、
            // 大きなロックも待ちもなしに。all は、見張りごとみな (装置の番犬が起こしなおす)
            match arg {
                "" => spin_forever(),
                "wait" => crate::smp::unlocked(|| {
                    let l = crate::spinlock::SpinLock::new(());
                    let _held = l.lock();
                    drop(l.lock());
                }),
                "silent" => crate::smp::unlocked(|| spin_forever()),
                "all" => {
                    const EOPNOTSUPP: i64 = 95;
                    crate::lastwords::freeze();
                    return Err(-EOPNOTSUPP);
                }
                _ => return Err(crate::why::inval()),
            }
        }
        // たしかめ用: ファームウェアの中で例外を出す (efirt.rs の fault)
        "efi" if arg == "fault" => {
            const EPERM: i64 = 1;
            const ENODEV: i64 = 19;
            if crate::proc::current().cred.euid != 0 {
                return Err(-EPERM);
            }
            if !crate::efirt::available() {
                return Err(-ENODEV);
            }
            crate::efirt::make_fault();
        }
        "stack" if arg == "exhaust" => {
            const EPERM: i64 = 1;
            if crate::proc::current().cred.euid != 0 {
                return Err(-EPERM);
            }
            crate::println!("aiproc: calling a function with a 1024 byte frame to depth 64 ...");
            recursive_loop(64);
            crate::println!("aiproc: FAIL: survived without exhausting stack?!");
        }
        _ => return Err(crate::why::inval()),
    }
    Ok(())
}

fn spin_forever() -> ! {
    loop {
        core::hint::spin_loop();
    }
}

/// stack exhaust: 1 KiB ずつスタックを使って remaining 段まで呼ぶ (Linux の lkdtm の recursive_loop)
#[inline(never)]
fn recursive_loop(remaining: usize) -> usize {
    let mut buf = [0u8; 1024];
    buf.fill(remaining as u8);
    core::hint::black_box(&mut buf);
    let ret = if remaining == 0 { 0 } else { recursive_loop(core::hint::black_box(remaining - 1)) };
    core::hint::black_box(buf.iter().fold(ret, |a, &b| a + b as usize))
}

/// /proc/ai/threads: すべてのスレッドを 1 行 1 つの JSON で (AI が読む。aish-sys の threads と hang)。
/// 眠っていれば何を待っているか: futex (アドレス、待つ値、いまの値)、poll / select / epoll (見張っている fd)、
/// ほか (channel)。slept_s は眠りつづけている秒
pub fn ai_threads() -> alloc::string::String {
    use crate::debug::esc;
    let mut out = alloc::string::String::new();
    let now = crate::timer::ticks();
    let hz = crate::timer::HZ;
    for p in proc::live() {
        if p.state == State::Unused {
            continue;
        }
        let st = match p.state {
            State::Running => "run",
            State::Runnable => "ready",
            State::Sleeping if proc::parked(p) => "zombie",
            State::Sleeping => "sleep",
            State::Zombie => "zombie",
            State::Unused => "unused",
        };
        let n = p.comm.iter().position(|&c| c == 0).unwrap_or(16);
        let sys = crate::syscall::name(p.last_sys.0).map_or(alloc::format!("{}", p.last_sys.0), |x| x.to_ascii_lowercase());
        let mut line = alloc::format!(
            "{{\"tid\":{},\"pid\":{},\"name\":\"{}\",\"state\":\"{}\",\"sys\":\"{}\",\"args\":[{},{}],\"runs\":{},\"utime_s\":{:.2}",
            p.pid,
            p.tgid,
            esc(core::str::from_utf8(&p.comm[..n]).unwrap_or("?")),
            st,
            sys,
            p.last_sys.1,
            p.last_sys.2,
            p.nrun,
            p.utime as f64 / hz as f64
        );
        if p.state == State::Sleeping {
            line.push_str(&alloc::format!(",\"slept_s\":{:.2}", now.saturating_sub(p.slept_at) as f64 / hz as f64));
            if p.wake_ns != 0 {
                line.push_str(&alloc::format!(",\"timeout_s\":{:.2}", p.wake_ns.saturating_sub(crate::timer::uptime_ns()) as f64 / 1e9));
            }
            line.push_str(",\"wait\":");
            line.push_str(&wait_json(p));
        }
        line.push_str("}\n");
        out.push_str(&line);
    }
    out
}

/// /proc/ai/stack/TID: スレッドの EL0 のレジスタ、スタック (sp から 64 KiB まで、写っているところ)、
/// 写しているファイルの地図を 1 行の JSON で。aish-sys がファイルの .eh_frame で呼び出しの並びをたどる
/// (フレームポインタのないプログラムや、CFI のない libc の中で眠っていても)。走っているスレッドの値は、
/// 最後に例外が来たときのもの
pub fn ai_stack(tid: u32) -> Option<alloc::string::String> {
    use crate::debug::esc;
    let p = proc::find_any(tid)?;
    if p.state == State::Unused || p.state == State::Zombie {
        return None;
    }
    let tf = p.tf_ref();
    let (pc, sp) = (tf.pc(), tf.sp());
    let x: alloc::vec::Vec<alloc::string::String> = crate::arch::regs::general(tf).iter().map(|v| alloc::format!("{}", v)).collect();
    let mm = p.mm_get()?;
    let pt = &mut mm.get().pt;
    let _h = pt.hold();
    let hex = crate::crash::hex(&crate::crash::stack_bytes(pt, sp as usize, 64 * 1024));
    let maps = crate::crash::maps_json(pt);
    let n = p.comm.iter().position(|&c| c == 0).unwrap_or(16);
    Some(alloc::format!(
        "{{\"tid\":{},\"pid\":{},\"name\":\"{}\",\"pc\":{},\"sp\":{},\"x\":[{}],\"stack\":\"{}\",\"maps\":[{}]}}\n",
        p.pid,
        p.tgid,
        esc(core::str::from_utf8(&p.comm[..n]).unwrap_or("?")),
        pc,
        sp,
        x.join(","),
        hex,
        maps
    ))
}

/// /proc/ai/stack の中のスレッド (すべて)
pub fn all_tids() -> alloc::vec::Vec<u32> {
    proc::live().filter(|p| p.state != State::Unused && p.state != State::Zombie).map(|p| p.pid).collect()
}

/// 眠っている p が待っているもの (JSON)
fn wait_json(p: &mut proc::Proc) -> alloc::string::String {
    // futex: 1 つめの引数がアドレス、3 つめが待つ値
    if p.last_sys.0 == crate::syscall::nr::FUTEX && p.chan != proc::poll_chan() {
        let tf = p.tf_ref();
        let (addr, val) = (tf.arg(0), tf.arg(2) as u32);
        // いま写っているところだけ (調べもののために眠らない)
        let mut w = [0u8; 4];
        let now = if p.mm.is_some() && p.pt().copy_in_nofault(addr as usize, &mut w) { u32::from_le_bytes(w) as i64 } else { -1 };
        return alloc::format!("{{\"futex\":{},\"val\":{},\"now\":{}}}", addr, val, now);
    }
    if p.chan == proc::poll_chan() && (p.last_sys.0 == 73 || p.last_sys.0 == 72) {
        // ppoll: 渡された struct pollfd (fd、events) をそのまま。pselect6: 読む fd の集まり (書く方は覚えていない)。
        // 何を待っているか (want: POLLIN 1 / POLLOUT 4 ...) がわかるので、aiwatch が「起こしが消えた」を見分けられる
        let (a0, a1) = (p.last_sys.1 as usize, p.last_sys.2 as usize);
        let (mut fds, mut want) = (alloc::vec::Vec::new(), alloc::vec::Vec::new());
        if p.mm.is_none() {
            return "null".into();
        }
        if p.last_sys.0 == 73 && a1 <= 1024 {
            let mut raw = alloc::vec![0u8; a1 * 8];
            if p.pt().copy_in_nofault(a0, &mut raw) {
                for e in raw.chunks_exact(8) {
                    let fd = i32::from_le_bytes(e[0..4].try_into().unwrap());
                    if fd >= 0 {
                        fds.push(alloc::format!("{}", fd));
                        want.push(alloc::format!("{}", i16::from_le_bytes(e[4..6].try_into().unwrap())));
                    }
                }
            }
        } else if p.last_sys.0 == 72 && a0 <= 1024 && a1 != 0 {
            let mut set = alloc::vec![0u8; a0.div_ceil(64) * 8];
            if p.pt().copy_in_nofault(a1, &mut set) {
                for i in 0..a0 {
                    if set[i / 8] & (1 << (i % 8)) != 0 {
                        fds.push(alloc::format!("{}", i));
                        want.push("1".into());
                    }
                }
            }
        }
        return alloc::format!("{{\"poll\":[{}],\"want\":[{}]}}", fds.join(","), want.join(","));
    }
    if p.chan == proc::poll_chan() {
        // epoll など: 印 (poll_keys) を、そのプロセスの fd に戻す (want はわからない。epoll は true)
        let Some(keys) = p.poll_keys.clone().filter(|k| k.keys.is_some()) else { return "{\"poll\":\"any\"}".into() };
        let mut fds = alloc::vec::Vec::new();
        if let Some(files) = p.files.as_ref() {
            let t = files.get();
            for i in 0..t.fds.len() {
                let Some((f, _)) = t.get_other(i as u64) else { continue };
                let Ok(of) = f.try_borrow() else { continue };
                if of.poll_keys().is_some_and(|k| k.iter().any(|&k| keys.has(k))) {
                    fds.push(alloc::format!("{}", i));
                }
            }
        }
        return alloc::format!("{{\"poll\":[{}],\"epoll\":{}}}", fds.join(","), p.last_sys.0 == crate::syscall::nr::EPOLL_PWAIT);
    }
    // 知らせてくれるものだけを見張る epoll
    if p.last_sys.0 == crate::syscall::nr::EPOLL_PWAIT
        && let Some(files) = p.files.as_ref()
    {
        let t = files.get();
        let watched = (0..t.fds.len()).find_map(|i| crate::epoll::watched_by(&*t.get_other(i as u64)?.0.try_borrow().ok()?, p.chan));
        if let Some(v) = watched {
            let v: alloc::vec::Vec<alloc::string::String> = v.iter().map(|fd| alloc::format!("{}", fd)).collect();
            return alloc::format!("{{\"poll\":[{}],\"epoll\":true}}", v.join(","));
        }
    }
    alloc::format!("{{\"chan\":{}}}", p.chan)
}

/// 調べもの用 (/proc/strace に "raw TID"): スレッドの EL0 のレジスタとスタック (sp から 32 KiB) をシリアルに出す。
/// 外で .eh_frame を使って呼び出しの並びをたどるため (フレームポインタのないプログラム)
pub fn raw_dump(tid: u32) {
    let Some(p) = proc::find_any(tid).filter(|p| p.mm.is_some()) else { return };
    let tf = p.tf_ref();
    crate::println!("raw regs pc {:x} sp {:x}", tf.pc(), tf.sp());
    for (i, v) in crate::arch::regs::general(tf).iter().enumerate() {
        crate::println!("raw x{} {:x}", i, v);
    }
    // ほかのプロセスの表を読む (大きなロックなしの mmap / munmap とすれちがう: vm::PageTable::hold)
    let Some(mm) = p.mm_get() else { return };
    let pt = &mut mm.get().pt;
    let _h = pt.hold();
    let sp = tf.sp() as usize;
    let mut b = [0u8; 64];
    for off in (0..32 * 1024).step_by(64) {
        if pt.copy_in(&mut b, sp + off).is_none() {
            break;
        }
        let mut line = alloc::string::String::with_capacity(140);
        for x in b {
            line.push_str(&alloc::format!("{:02x}", x));
        }
        crate::println!("raw m {:x} {}", sp + off, line);
    }
    crate::println!("raw end");
}

/// /proc/ai/heap: 1 行の JSON
pub fn heap_json() -> alloc::string::String {
    let (size, used, peak, n, big, _, fails) = heap::stats();
    let (grown, reclaims, reserve_used, emergencies) = heap::stats_more();
    let aside = heap::aside();
    let mut s = alloc::format!(
        "{{\"size\":{},\"used\":{},\"peak\":{},\"free_blocks\":{},\"largest_free\":{},\"fails\":{},\"grown\":{},\"reclaims\":{},\"reserve_used\":{},\"emergencies\":{},\"oom_kills\":{},\"memcg_oom_kills\":{},\"cached\":{},\"aside\":{{\"size\":{},\"used\":{},\"taken\":{}}}}}\n",
        size,
        used,
        peak,
        n,
        big,
        fails,
        grown,
        reclaims,
        reserve_used,
        emergencies,
        crate::oom::kills()[0],
        crate::oom::kills()[1],
        heap::cached(),
        aside.0,
        aside.1,
        aside.2
    );
    heap::sites_json(&mut s);
    s
}

/// heap hog N (/proc/ai/ctl): N MiB をわざと取って持っておく (足す・捨てる・ENOMEM の道を試すため。0 で返す)。取れた MiB
static HOG: crate::spinlock::SpinLock<alloc::vec::Vec<alloc::vec::Vec<u8>>> = crate::spinlock::SpinLock::new(alloc::vec::Vec::new());

fn heap_hog(mib: usize) -> usize {
    let mut old = core::mem::take(&mut *HOG.lock());
    old.clear();
    let mut v = old;
    while v.len() < mib {
        // 1 MiB ずつ (耐えるところとして: 足して捨ててもなければ ENOMEM で止まる。予備は使わない)
        match heap::try_vec(1 << 20, true) {
            Ok(b) => v.push(b),
            Err(_) => break,
        }
    }
    let got = v.len();
    *HOG.lock() = v;
    crate::println!("heap: hog {} MiB (used {} of {})", got, heap::used(), heap::size());
    got
}


/// page cycle (/proc/ai/ctl): 空いているページを (水位の min だけ残して) みな取ってから、取った順に返す。RAM を
/// ひととおり使ったあとの様子を作る (返ったページから続いたものが作れるか: heap の grow)。回したページの数
fn page_cycle() -> usize {
    let keep = kalloc::wmark_min();
    let mut head: *mut usize = core::ptr::null_mut();
    let mut n = 0;
    while kalloc::nfree() > keep {
        let Some(p) = kalloc::alloc_dirty() else { break };
        unsafe { *(p as *mut usize) = head as usize };
        head = p as *mut usize;
        n += 1;
    }
    while !head.is_null() {
        let next = unsafe { *head } as *mut usize;
        kalloc::put(head as *mut u8);
        head = next;
    }
    n
}

