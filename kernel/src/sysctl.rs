// /proc/sys: カーネルの値を読み書きする (Linux の sysctl と同じ場所と形)
//
//   /proc/sys/kernel/hostname                uname の nodename (sethostname と同じ)
//   /proc/sys/kernel/ostype, osrelease       読むだけ
//   /proc/sys/kernel/panic, softlockup_panic 落ちたとき起こしなおすまでの秒数と、止まった CPU で落ちるか (lastwords.rs)
//   /proc/sys/kernel/sysrq                   キーボードの SysRq のどれを許すか (0、1、印の組: sysrq.rs)
//   /proc/sys/kernel/sched_timeslice_ms      ほかに順番をゆずるまで走る長さ
//   /proc/sys/kernel/sched_rr_timeslice_ms   SCHED_RR のものが、同じ優先度のものにゆずるまで走る長さ
//   /proc/sys/kernel/sched_wakeup_preempt    1 なら、起こされたものが CPU を使い続けているものに割りこむ
//   /proc/sys/kernel/random/entropy_avail    乱数のもとのビット (256 なら ready。rand.rs)。poolsize は 256
//   /proc/sys/kernel/random/boot_id, uuid    この起動の UUID (はじめて読んだときに決める) と、読むたびに新しい UUID
//   /proc/sys/fs/inotify/max_queued_events   inotify にためておくできごとの数
//   /proc/sys/fs/inotify/max_user_instances  1 人が作れる inotify の数
//   /proc/sys/fs/inotify/max_user_watches    1 人が置ける inotify の見張りの数
//   /proc/sys/fs/epoll/max_user_watches      1 人が epoll に入れられる fd の数
//   /proc/sys/fs/pipe-max-size               ふつうの人が F_SETPIPE_SZ で広げられる大きさ
//   /proc/sys/fs/pipe-user-pages-soft        1 人のパイプのページがこれをこえると、新しいパイプは 2 ページだけ
//   /proc/sys/fs/pipe-user-pages-hard        こえると、新しいパイプは作れない
//   /proc/sys/fs/fanotify/max_queued_events  fanotify にためておくできごとの数 (fanotify_init のときのもの)
//   /proc/sys/fs/fanotify/max_user_groups    1 人が作れる fanotify の数
//   /proc/sys/fs/fanotify/max_user_marks     1 人が置ける fanotify の印の数
//   /proc/sys/fs/nr_open                     読むだけ (開けるファイルの数の上限)
//   /proc/sys/fs/suid_dumpable               uid や gid を変えたプロセスの dumpable (0、1、2: Linux と同じ)
//   /proc/sys/kernel/randomize_va_space      番地をずらす ASLR (0 なし、1 brk のほか、2 みな: aslr.rs)
//   /proc/sys/vm/overcommit_{memory,ratio,kbytes}  メモリの約束をどこまで受けるか (commit.rs)
//   /proc/sys/vm/max_map_count               1 つのアドレス空間の領域の数の上限 (vm::MAX_MAP_COUNT)
//   /proc/sys/vm/mmap_min_addr               CAP_SYS_RAWIO のない人が写せる番地の下の端 (vm::MMAP_MIN_ADDR)
//   /proc/sys/vm/min_free_kbytes             カーネルのために残す空き (水位の min: kalloc.rs)
//   /proc/sys/vm/dirty_expire_centisecs      書きはじめてからこれをすぎた FUSE の写しのページを書く (vm::DIRTY_EXPIRE)
//   /proc/sys/vm/dirty_writeback_centisecs   その書き出しの間 (0 なら書かない。fuse の writeback)
//   /proc/sys/vm/swappiness                  無名のページをスワップへ出す度合い (0 から 200。cgroup v1 の memory.swappiness)
//   /proc/sys/net/netfilter/nf_conntrack_*   conntrack の数、上限、時間切れ、tcp_loose など (conntrack.rs)
//   /proc/sys/net/ipv6/conf/*/                口ごとの IPv6 の値 (addrconf::CONF)、net/ipv4/ping_group_range
//
// 書けるのは root だけ。値は 1 行 (終わりの改行や空白はなくてよい)。起動のときに init が
// /etc/sysctl.d/*.conf を読んでここに書く (aios apply の sysctl)
use alloc::format;
use alloc::string::{String, ToString};
use core::sync::atomic::{AtomicBool, Ordering};
use crate::spinlock::SpinLock;

/// kernel.sched_rr_timeslice_ms に書かれた値
static RR_MS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(100);

// 値そのものは持ち主のところに (Linux の sysctl の表と同じく、ここは名前とその値の置き場を結ぶだけ)
use crate::aslr::RANDOMIZE;
use crate::exec::SUID_DUMPABLE;
use crate::inotify::INOTIFY_MAX_QUEUED;
use crate::proc::{SCHED_TIMESLICE, SCHED_WAKEUP_PREEMPT};

pub struct Entry {
    /// /proc/sys の下のパス
    pub path: &'static str,
    get: fn() -> String,
    /// None なら読むだけ
    set: Option<fn(&str) -> Result<(), i64>>,
}

/// root でなくても、自分の UTS の namespace (を作った人: CAP_SYS_ADMIN) なら書けるもの (ns::uts_admin)。aios が足した
/// kernel/uname だけ (aibox --image が、中の UTS を linux の形にする)。Linux の /proc/sys は本当の root だけが書ける
const UTS_ADMIN: &[&str] = &["kernel/uname"];

/// だれでも開いて書け、書いてよいかは書くときに見るもの (Linux の 0666: ns_last_pid は CAP_CHECKPOINT_RESTORE を見る)
const ANY_WRITE: &[&str] = &["kernel/ns_last_pid"];

/// 書くだけのもの (Linux の 0200: root も読めない。/proc/sys の許しは mode だけを見る)
const WRITE_ONLY: &[&str] = &["vm/drop_caches"];

/// 文字列のもの (Linux の proc_dostring)。ほかは数
const STRINGS: &[&str] = &["kernel/hostname", "kernel/domainname", "kernel/uname", "net/ipv4/tcp_congestion_control"];

/// NET の namespace ごとの値 (netconf.rs): root でなくても、その NET で CAP_NET_ADMIN を持つ人は書ける (Linux の
/// net_ctl_permissions)
const NET_SCOPED: &[&str] = &[
    "net/core/somaxconn",
    "net/ipv4/ip_local_port_range",
    "net/ipv4/ip_unprivileged_port_start",
    "net/ipv4/tcp_congestion_control",
    "net/ipv4/tcp_keepalive_intvl",
    "net/ipv4/tcp_keepalive_probes",
    "net/ipv4/tcp_keepalive_time",
    "net/ipv6/conf/all/disable_ipv6",
    "net/ipv6/conf/default/disable_ipv6",
    "net/ipv6/conf/lo/disable_ipv6",
    "net/unix/max_dgram_qlen",
];

impl Entry {
    pub fn writable(&self) -> bool {
        self.set.is_some()
    }

    /// UTS の namespace ごとの値で、その namespace を作った人も書けるもの (UTS_ADMIN)
    pub fn uts_scoped(&self) -> bool {
        UTS_ADMIN.contains(&self.path)
    }

    /// NET の namespace ごとの値 (NET_SCOPED)
    pub fn net_scoped(&self) -> bool {
        NET_SCOPED.contains(&self.path)
    }

    /// ユーザーの namespace ごとの値 (user/*): 書けるのは、そこに CAP_SYS_RESOURCE を持つ人だけ (Linux の set_permissions)
    pub fn user_scoped(&self) -> bool {
        self.path.starts_with("user/")
    }

    pub fn any_write(&self) -> bool {
        ANY_WRITE.contains(&self.path)
    }

    pub fn write_only(&self) -> bool {
        WRITE_ONLY.contains(&self.path)
    }

    /// いまのプロセスがこれを書いてよいか (root か、UTS_ADMIN のものを自分の UTS で)
    pub fn may_write(&self) -> bool {
        if self.user_scoped() {
            return crate::cred::current().ns_cap(crate::cred::CAP_SYS_RESOURCE);
        }
        self.writable() && (crate::cred::current().euid == 0 || self.any_write() || self.uts_scoped() && crate::ns::uts_admin() || self.net_scoped() && crate::ns::net_admin())
    }

    pub fn read(&self) -> String {
        let mut s = (self.get)();
        s.push('\n');
        s
    }

    /// off から書く (Linux の sysctl_writes_strict の 1): はじめからでなければ、数は何もしないで受けとり、文字列はいまの値の
    /// off のつづきに (終わりより先なら何もしない)。「値」と「改行」の 2 回に分けて書くものも、値が決まる
    pub fn write(&self, off: usize, b: &[u8]) -> Result<(), i64> {
        let set = self.set.ok_or_else(|| crate::why::inval())?;
        let mut whole = alloc::vec::Vec::new();
        if off > 0 {
            let old = (self.get)();
            if !STRINGS.contains(&self.path) || off > old.len() {
                return Ok(());
            }
            whole.extend_from_slice(&old.as_bytes()[..off]);
            whole.extend_from_slice(b.split(|&c| c == b'\n' || c == 0).next().unwrap_or(&[]));
        }
        let s = core::str::from_utf8(if off > 0 { &whole } else { b }).map_err(|_| crate::why::inval())?;
        set(s.trim_end_matches(['\n', ' ', '\t']))
    }
}

/// 乱数の UUID (版 4。Linux の /proc/sys/kernel/random/uuid と同じ形)
fn uuid(mut b: [u8; 16]) -> String {
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{:02x}", x)).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

fn random_uuid() -> String {
    let mut b = [0u8; 16];
    crate::rand::fill(&mut b);
    uuid(b)
}

/// この起動の boot_id (はじめて読んだときに決める)
static BOOT_ID: SpinLock<Option<[u8; 16]>> = SpinLock::new(None);

fn boot_id() -> String {
    let mut g = BOOT_ID.lock();
    uuid(*g.get_or_insert_with(|| {
        let mut b = [0u8; 16];
        crate::rand::fill(&mut b);
        b
    }))
}

/// /proc/sys/net/ipv6/conf の値 (addrconf::CONF の i 番の口)
fn conf_get(i: usize, f: fn(&crate::addrconf::DevConf) -> i32) -> String {
    format!("{}", f(&crate::addrconf::CONF.get()[i]))
}

/// 書く (Linux の proc_dointvec: 符号つきの数。hop_limit は 1〜255、mtu は 1280〜口の MTU: addrconf_sysctl_mtu)
fn conf_set(i: usize, key: &str, s: &str) -> Result<(), i64> {
    let v = s.trim().parse::<i32>().map_err(|_| crate::why::inval())?;
    let ok = match key {
        "hop_limit" => (1..=255).contains(&v),
        "mtu" => (1280..=crate::addrconf::dev_mtu(i)).contains(&v),
        _ => true,
    };
    if !ok {
        return Err(crate::why::inval());
    }
    if key == "disable_ipv6" {
        crate::addrconf::set_disable_ipv6(i, v);
        return Ok(());
    }
    let c = &mut crate::addrconf::CONF.get()[i];
    match key {
        "accept_dad" => c.accept_dad = v,
        "accept_ra" => c.accept_ra = v,
        "autoconf" => c.autoconf = v,
        "dad_transmits" => c.dad_transmits = v,
        "hop_limit" => c.hop_limit = v,
        "mtu" => c.mtu = v,
        "temp_valid_lft" => c.temp_valid_lft = v,
        "temp_prefered_lft" => c.temp_prefered_lft = v,
        "regen_max_retry" => c.regen_max_retry = v,
        "max_desync_factor" => c.max_desync_factor = v,
        "max_addresses" => c.max_addresses = v,
        "regen_min_advance" => c.regen_min_advance = v,
        _ => c.use_tempaddr = v,
    }
    Ok(())
}

/// 数を読む: 0x は 16 進、0 ではじまれば 8 進 (Linux の strtoul_lenient の base 0)
fn parse(s: &str) -> Option<usize> {
    match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) if !h.starts_with('+') => usize::from_str_radix(h, 16).ok(),
        _ if s.starts_with('0') && s.len() > 1 => usize::from_str_radix(s, 8).ok(),
        _ if s.starts_with('+') => None,
        _ => s.parse().ok(),
    }
}

/// 数を lo..=hi の中で受ける
fn num(s: &str, lo: usize, hi: usize) -> Result<usize, i64> {
    parse(s.trim()).filter(|n| (lo..=hi).contains(n)).ok_or_else(|| crate::why::inval())
}

/// 2 つの数 (1 つだけなら、ほかは now のまま: Linux の proc_dointvec は、あるだけ書く。多いぶんは見ない)
fn pair(s: &str, now: (usize, usize), lo: usize, hi: usize) -> Result<(usize, usize), i64> {
    let mut w = s.split_ascii_whitespace();
    let a = num(w.next().unwrap_or(""), lo, hi)?;
    Ok((a, w.next().map_or(Ok(now.1), |x| num(x, lo, hi))?))
}

/// NET の namespace ごとの数 (netconf.rs)
macro_rules! net_num {
    ($path:literal, $lo:expr, $hi:expr, $c:ident => $v:expr) => {
        Entry {
            path: $path,
            get: || {
                let $c = crate::netconf::mine();
                format!("{}", $v)
            },
            set: Some(|s| {
                let v = num(s, $lo, $hi)?;
                crate::netconf::change(|$c| $v = v as _);
                Ok(())
            }),
        }
    };
}

/// 変わらない値 (読むだけ): aios の中の限りそのもの
macro_rules! fixed {
    ($path:literal, $($arg:tt)*) => {
        Entry { path: $path, get: || format!($($arg)*), set: None }
    };
}

/// vm/mmap_min_addr: CAP_SYS_RAWIO がいる (Linux の mmap_min_addr_handler)
fn mmap_min_addr(s: &str) -> Result<(), i64> {
    const CAP_SYS_RAWIO: u32 = 17;
    if !crate::cred::current().capable(CAP_SYS_RAWIO) {
        return Err(-crate::cred::EPERM);
    }
    crate::vm::MMAP_MIN_ADDR.store(num(s, 0, crate::vm::MAXVA)?, Ordering::Relaxed);
    Ok(())
}

/// vm/dirty_writeback_centisecs: 0 でないちがう値にしたら、書いたものをみなすぐに書く (Linux の
/// dirty_writeback_centisecs_handler の wakeup_flusher_threads)
fn dirty_writeback(s: &str) -> Result<(), i64> {
    let v = num(s, 0, i32::MAX as usize)?;
    let old = crate::vm::DIRTY_WRITEBACK.swap(v, Ordering::Relaxed);
    if v != 0 && v != old {
        crate::fuse::wake_writeback(true);
    }
    Ok(())
}

/// 4 を書いたあとは、書いたことを kmsg に出さない (Linux の drop_caches_sysctl_handler の stfu)
static DROP_CACHES_QUIET: AtomicBool = AtomicBool::new(false);

/// vm/drop_caches (Linux の fs/drop_caches.c): 1 はページのキャッシュ (ext4 のブロックのキャッシュの、だれも写していない、
/// 書き出しの済んだもの (vm の shrinker) と、FUSE の読んだページ)、2 は使われていない名前と inode の覚え (FUSE。捨てた
/// inode は FORGET でサーバーへ)、3 は両方。4 は以後のメッセージを止める
fn drop_caches(s: &str) -> Result<(), i64> {
    let v = num(s, 1, 4)?;
    if v & 1 != 0 {
        // 捨てられてばかりで進めない人がいれば、すこし待つ (長くても 1 秒)
        for _ in 0..100 {
            if !crate::proc::io_starved() || crate::proc::sleep_killable_until(0, crate::timer::ticks() + 1).is_err() {
                break;
            }
        }
        crate::vm::drop_caches();
        crate::fuse::drop_caches(1);
    }
    if v & 2 != 0 {
        crate::fuse::drop_caches(2);
    }
    if !DROP_CACHES_QUIET.load(Ordering::Relaxed) {
        let p = crate::proc::current();
        crate::kmsg::push(&format!("{} ({}): drop_caches: {}\n", p.comm(), p.pid, v));
    }
    if v & 4 != 0 {
        DROP_CACHES_QUIET.store(true, Ordering::Relaxed);
    }
    Ok(())
}

/// user/max_* (ns::KINDS の順): いまのユーザーの namespace の中で作れる数 (Linux の kernel/ucount.c)
macro_rules! user_max {
    ($name:literal, $kind:literal) => {
        Entry { path: concat!("user/max_", $name), get: || format!("{}", crate::ns::max($kind)), set: Some(|s| Ok(crate::ns::set_max($kind, num(s, 0, i32::MAX as usize)? as u32))) }
    };
}

/// 人ごとの限り (ns.rs の数) のうち、はじめのユーザーの namespace のものだけを変えるもの
macro_rules! init_max {
    ($path:literal, $kind:ident) => {
        Entry { path: $path, get: || format!("{}", crate::ns::init_max(crate::ns::$kind)), set: Some(|s| Ok(crate::ns::set_init_max(crate::ns::$kind, num(s, 0, i32::MAX as usize)? as u32))) }
    };
}

pub static TABLE: &[Entry] = &[
    user_max!("cgroup_namespaces", 6),
    user_max!("inotify_instances", 7),
    user_max!("inotify_watches", 8),
    user_max!("ipc_namespaces", 3),
    user_max!("mnt_namespaces", 5),
    user_max!("net_namespaces", 4),
    user_max!("pid_namespaces", 1),
    user_max!("user_namespaces", 0),
    user_max!("uts_namespaces", 2),
    Entry { path: "kernel/hostname", get: crate::syscall::hostname, set: Some(|s| crate::syscall::set_hostname(s.as_bytes())) },
    Entry { path: "kernel/domainname", get: crate::syscall::domainname, set: Some(|s| crate::syscall::set_domainname(s.as_bytes())) },
    Entry { path: "kernel/ostype", get: || crate::ns::sysname().to_string(), set: None },
    // 端末のレベル、レベルのないメッセージのレベル、端末のレベルの下限、端末のレベルの既定 (Linux の printk。1 つ目は
    // syslog の CONSOLE_LEVEL などで変わる)
    Entry { path: "kernel/printk", get: || format!("{}\t4\t1\t7", crate::kmsg::console_loglevel()), set: None },
    Entry {
        path: "kernel/dmesg_restrict",
        get: || format!("{}", crate::kmsg::dmesg_restrict() as u8),
        set: Some(|s| Ok(crate::kmsg::set_dmesg_restrict(num(s, 0, 1)? == 1))),
    },
    Entry {
        path: "kernel/printk_devkmsg",
        get: || crate::kmsg::user_mode_name().to_string(),
        set: Some(|s| crate::kmsg::set_user_mode(s.trim())),
    },
    Entry { path: "kernel/osrelease", get: crate::ns::release, set: None },
    Entry {
        path: "kernel/sysrq",
        get: || format!("{}", crate::sysrq::enabled()),
        set: Some(|s| Ok(crate::sysrq::set_enabled(s.trim().parse().map_err(|_| crate::why::inval())?))),
    },
    // 落ちたとき (lastwords.rs): 起こしなおすまでの秒数と、大きなロックをはなさない CPU があれば落ちたことにするか
    Entry {
        path: "kernel/panic",
        get: || format!("{}", crate::lastwords::panic_timeout()),
        set: Some(|s| Ok(crate::lastwords::set_panic_timeout(s.trim().parse().map_err(|_| crate::why::inval())?))),
    },
    Entry {
        path: "kernel/softlockup_panic",
        get: || format!("{}", crate::lastwords::softlockup_panic() as u8),
        set: Some(|s| Ok(crate::lastwords::set_softlockup_panic(num(s, 0, 1)? == 1))),
    },
    // いまの PID の namespace でさいごに渡した番号。書けば次の fork はその次 (CHECKPOINT_RESTORE: CRIU が pid をもどす。
    // その namespace で CAP_CHECKPOINT_RESTORE か CAP_SYS_ADMIN: Linux の pid_ns_ctl_handler)
    Entry {
        path: "kernel/ns_last_pid",
        get: || format!("{}", crate::proc::ns_last_pid()),
        set: Some(|s| {
            let c = crate::cred::current();
            if !c.capable(crate::cred::CAP_CHECKPOINT_RESTORE) && !c.capable(crate::cred::CAP_SYS_ADMIN) {
                return Err(-1);
            }
            crate::proc::set_ns_last_pid(num(s, 0, 4 << 20)? as u32);
            Ok(())
        }),
    },
    // プログラムが、カーネルの限りを知るために読むもの (glibc の sysconf(_SC_NGROUPS_MAX)、libcap、bwrap、ipcs ほか)
    fixed!("kernel/arch", "{}", core::str::from_utf8(crate::arch::abi::MACHINE).unwrap_or("")),
    fixed!("kernel/cap_last_cap", "{}", crate::cred::CAP_LAST),
    fixed!("kernel/msgmax", "{}", crate::msg::MSGMAX),
    fixed!("kernel/msgmnb", "{}", crate::msg::MSGMNB),
    fixed!("kernel/msgmni", "{}", crate::msg::MSGMNI),
    fixed!("kernel/ngroups_max", "{}", crate::cred::NGROUPS_MAX),
    fixed!("kernel/overflowgid", "{}", crate::ns::OVERFLOW),
    fixed!("kernel/overflowuid", "{}", crate::ns::OVERFLOW),
    fixed!("kernel/pid_max", "{}", crate::proc::NPROC),
    // 端末の数 (devpts.rs): はじめの namespace のための 1024 をふくめて 4096
    fixed!("kernel/pty/max", "{}", crate::devpts::ALL_MAX + crate::devpts::RESERVE),
    fixed!("kernel/pty/nr", "{}", crate::tty::all().len() - 1),
    fixed!("kernel/pty/reserve", "{}", crate::devpts::RESERVE),
    fixed!("kernel/seccomp/actions_avail", "kill_process kill_thread trap errno user_notif trace log allow"),
    fixed!("kernel/sem", "{}\t{}\t{}\t{}", crate::sem::SEMMSL, crate::sem::SEMMNS, crate::sem::SEMOPM, crate::sem::SEMMNI),
    fixed!("kernel/shmall", "{}", crate::shm::SHMALL),
    fixed!("kernel/shmmax", "{}", crate::shm::SHMMAX),
    fixed!("kernel/shmmni", "{}", crate::shm::SHMMNI),
    // はじめからでない write の受けかた (Entry::write) は、いつも 1 の形
    fixed!("kernel/sysctl_writes_strict", "1"),
    fixed!("kernel/tainted", "0"),
    fixed!("kernel/threads-max", "{}", crate::proc::max_threads()),
    fixed!("kernel/version", "{}", crate::ns::version()),
    // perf (perf.rs): paranoid ほか
    Entry { path: "kernel/perf_event_paranoid", get: || crate::perf::knob_get(0), set: Some(|s| crate::perf::knob_set(0, s)) },
    Entry { path: "kernel/perf_event_max_sample_rate", get: || crate::perf::knob_get(1), set: Some(|s| crate::perf::knob_set(1, s)) },
    Entry { path: "kernel/perf_event_mlock_kb", get: || crate::perf::knob_get(2), set: Some(|s| crate::perf::knob_set(2, s)) },
    Entry { path: "kernel/perf_event_max_stack", get: || crate::perf::knob_get(3), set: Some(|s| crate::perf::knob_set(3, s)) },
    Entry { path: "kernel/perf_cpu_time_max_percent", get: || crate::perf::knob_get(4), set: Some(|s| crate::perf::knob_set(4, s)) },
    Entry { path: "kernel/perf_event_max_contexts_per_stack", get: || crate::perf::knob_get(5), set: Some(|s| crate::perf::knob_set(5, s)) },
    Entry { path: "kernel/perf_user_access", get: || crate::perf::knob_get(6), set: Some(|s| crate::perf::knob_set(6, s)) },
    Entry {
        path: "kernel/uname",
        get: || match crate::ns::uname() {
            crate::ns::Uname::Aios => "aios".to_string(),
            crate::ns::Uname::Linux => "linux".to_string(),
        },
        set: Some(|s| {
            crate::ns::set_uname(match s.trim() {
                "aios" => crate::ns::Uname::Aios,
                "linux" => crate::ns::Uname::Linux,
                _ => return Err(crate::why::inval()),
            });
            Ok(())
        }),
    },
    Entry {
        path: "kernel/sched_timeslice_ms",
        get: || format!("{}", SCHED_TIMESLICE.load(Ordering::Relaxed) / 1_000_000),
        // 1 ms から 1 秒
        set: Some(|s| Ok(SCHED_TIMESLICE.store(num(s, 1, 1000)? as u64 * 1_000_000, Ordering::Relaxed))),
    },
    // SCHED_RR が続けて走れる時間 (ms。0 以下なら既定の 100 に: Linux の sched_rr_handler)
    Entry {
        path: "kernel/sched_rr_timeslice_ms",
        get: || format!("{}", RR_MS.load(Ordering::Relaxed)),
        set: Some(|s| {
            let ms = match s.trim().parse::<i32>().map_err(|_| crate::why::inval())? {
                ..=0 => 100,
                ms => ms as u64,
            };
            RR_MS.store(ms, Ordering::Relaxed);
            Ok(crate::rt::RR_TICKS.store((ms * crate::timer::HZ).div_ceil(1000) as usize, Ordering::Relaxed))
        }),
    },
    Entry { path: "kernel/sched_wakeup_preempt", get: || format!("{}", SCHED_WAKEUP_PREEMPT.load(Ordering::Relaxed)), set: Some(|s| Ok(SCHED_WAKEUP_PREEMPT.store(num(s, 0, 1)?, Ordering::Relaxed))) },
    // セッションごとの組 (sched.rs)
    Entry {
        path: "kernel/sched_autogroup_enabled",
        get: || format!("{}", crate::sched::AUTO.load(Ordering::Relaxed) as u8),
        set: Some(|s| Ok(crate::sched::set_auto(num(s, 0, 1)? == 1))),
    },
    // 0 から 2 (2 より大きい数も Linux は受けて、2 と同じにする)
    Entry { path: "kernel/randomize_va_space", get: || format!("{}", RANDOMIZE.load(Ordering::Relaxed)), set: Some(|s| Ok(RANDOMIZE.store(num(s, 0, i32::MAX as usize)?, Ordering::Relaxed))) },
    // PR_SET_SYSCALL_USER_DISPATCH をかけてよいか (sud.rs。それのある CPU だけ: absent)。0 のほかは 1 (Linux の proc_dobool)
    Entry {
        path: USER_DISPATCH,
        get: || format!("{}", crate::sud::ALLOWED.load(Ordering::Relaxed) as u8),
        set: Some(|s| Ok(crate::sud::ALLOWED.store(s.trim().parse::<i32>().map_err(|_| crate::why::inval())? != 0, Ordering::Relaxed))),
    },
    Entry { path: "kernel/random/entropy_avail", get: || format!("{}", crate::rand::entropy()), set: None },
    Entry { path: "kernel/random/poolsize", get: || "256".to_string(), set: None },
    Entry { path: "kernel/random/boot_id", get: boot_id, set: None },
    Entry { path: "kernel/random/uuid", get: random_uuid, set: None },
    Entry { path: "fs/dir-notify-enable", get: || format!("{}", crate::inotify::DIR_NOTIFY_ENABLE.load(Ordering::Relaxed)), set: Some(|s| Ok(crate::inotify::DIR_NOTIFY_ENABLE.store(num(s, 0, i32::MAX as usize)?, Ordering::Relaxed))) },
    Entry { path: "fs/inotify/max_queued_events", get: || format!("{}", INOTIFY_MAX_QUEUED.load(Ordering::Relaxed)), set: Some(|s| Ok(INOTIFY_MAX_QUEUED.store(num(s, 16, 1 << 20)?, Ordering::Relaxed))) },
    Entry { path: "fs/fanotify/max_queued_events", get: || format!("{}", crate::fanotify::MAX_QUEUED.load(Ordering::Relaxed)), set: Some(|s| Ok(crate::fanotify::MAX_QUEUED.store(num(s, 0, i32::MAX as usize)?, Ordering::Relaxed))) },
    Entry { path: "fs/fanotify/max_user_groups", get: || format!("{}", crate::fanotify::MAX_GROUPS.load(Ordering::Relaxed)), set: Some(|s| Ok(crate::fanotify::MAX_GROUPS.store(num(s, 0, i32::MAX as usize)?, Ordering::Relaxed))) },
    Entry { path: "fs/fanotify/max_user_marks", get: || format!("{}", crate::fanotify::MAX_MARKS.load(Ordering::Relaxed)), set: Some(|s| Ok(crate::fanotify::MAX_MARKS.store(num(s, 0, i32::MAX as usize)?, Ordering::Relaxed))) },
    init_max!("fs/inotify/max_user_instances", INOTIFY),
    init_max!("fs/inotify/max_user_watches", WATCHES),
    init_max!("fs/epoll/max_user_watches", EPOLL),
    init_max!("fs/pipe-user-pages-hard", PIPES),
    Entry { path: "fs/pipe-user-pages-soft", get: || format!("{}", crate::file::PIPE_SOFT.load(Ordering::Relaxed)), set: Some(|s| Ok(crate::file::PIPE_SOFT.store(num(s, 0, u32::MAX as usize)?, Ordering::Relaxed))) },
    Entry { path: "fs/pipe-max-size", get: || format!("{}", crate::file::PIPE_MAX.load(Ordering::Relaxed)), set: Some(|s| Ok(crate::file::PIPE_MAX.store(crate::file::round_pipe(num(s, 0, u32::MAX as usize)? as u32)?, Ordering::Relaxed))) },
    Entry { path: "fs/lease-break-time", get: || format!("{}", crate::locks::LEASE_BREAK_TIME.load(Ordering::Relaxed)), set: Some(|s| Ok(crate::locks::LEASE_BREAK_TIME.store(num(s, 0, i32::MAX as usize)?, Ordering::Relaxed))) },
    Entry { path: "fs/leases-enable", get: || format!("{}", crate::locks::LEASES_ENABLE.load(Ordering::Relaxed)), set: Some(|s| Ok(crate::locks::LEASES_ENABLE.store(num(s, 0, i32::MAX as usize)?, Ordering::Relaxed))) },
    Entry { path: "fs/file-max", get: || format!("{}", crate::file::file_max()), set: Some(|s| Ok(crate::file::FILE_MAX.store(num(s, 0, i64::MAX as usize)?.max(1), Ordering::Relaxed))) },
    Entry { path: "fs/file-nr", get: || format!("{}\t0\t{}", crate::file::opened(), crate::file::file_max()), set: None },
    Entry { path: "fs/mount-max", get: || format!("{}", crate::vfs::MOUNT_MAX.load(Ordering::Relaxed)), set: Some(|s| Ok(crate::vfs::MOUNT_MAX.store(num(s, 1, i32::MAX as usize)?, Ordering::Relaxed))) },
    Entry { path: "fs/nr_open", get: || format!("{}", crate::proc::NOFILE), set: None },
    fixed!("fs/overflowgid", "{}", crate::ns::OVERFLOW),
    fixed!("fs/overflowuid", "{}", crate::ns::OVERFLOW),
    Entry { path: "fs/protected_fifos", get: || format!("{}", crate::vfs::PROTECTED_FIFOS.load(Ordering::Relaxed)), set: Some(|s| Ok(crate::vfs::PROTECTED_FIFOS.store(num(s, 0, 2)?, Ordering::Relaxed))) },
    Entry { path: "fs/protected_hardlinks", get: || format!("{}", crate::vfs::PROTECTED_HARDLINKS.load(Ordering::Relaxed)), set: Some(|s| Ok(crate::vfs::PROTECTED_HARDLINKS.store(num(s, 0, 1)?, Ordering::Relaxed))) },
    Entry { path: "fs/protected_regular", get: || format!("{}", crate::vfs::PROTECTED_REGULAR.load(Ordering::Relaxed)), set: Some(|s| Ok(crate::vfs::PROTECTED_REGULAR.store(num(s, 0, 2)?, Ordering::Relaxed))) },
    Entry { path: "fs/protected_symlinks", get: || format!("{}", crate::vfs::PROTECTED_SYMLINKS.load(Ordering::Relaxed)), set: Some(|s| Ok(crate::vfs::PROTECTED_SYMLINKS.store(num(s, 0, 1)?, Ordering::Relaxed))) },
    Entry { path: "fs/suid_dumpable", get: || format!("{}", SUID_DUMPABLE.load(Ordering::Relaxed)), set: Some(|s| Ok(SUID_DUMPABLE.store(num(s, 0, 2)?, Ordering::Relaxed))) },
    Entry { path: "vm/dirty_expire_centisecs", get: || format!("{}", crate::vm::DIRTY_EXPIRE.load(Ordering::Relaxed)), set: Some(|s| Ok(crate::vm::DIRTY_EXPIRE.store(num(s, 0, i32::MAX as usize)?, Ordering::Relaxed))) },
    Entry { path: "vm/dirty_writeback_centisecs", get: || format!("{}", crate::vm::DIRTY_WRITEBACK.load(Ordering::Relaxed)), set: Some(dirty_writeback) },
    Entry { path: "vm/drop_caches", get: String::new, set: Some(drop_caches) },
    Entry { path: "vm/max_map_count", get: || format!("{}", crate::vm::MAX_MAP_COUNT.load(Ordering::Relaxed)), set: Some(|s| Ok(crate::vm::MAX_MAP_COUNT.store(num(s, 0, i32::MAX as usize)?, Ordering::Relaxed))) },
    // memfd_create の実行できるかの既定 (0 から 2)
    Entry { path: "vm/memfd_noexec", get: || format!("{}", crate::sysfile::MEMFD_NOEXEC.load(Ordering::Relaxed)), set: Some(|s| Ok(crate::sysfile::MEMFD_NOEXEC.store(num(s, 0, 2)?, Ordering::Relaxed))) },
    Entry { path: "vm/mmap_min_addr", get: || format!("{}", crate::vm::MMAP_MIN_ADDR.load(Ordering::Relaxed)), set: Some(mmap_min_addr) },
    Entry { path: "vm/overcommit_memory", get: || format!("{}", crate::commit::MODE.load(Ordering::Relaxed)), set: Some(|s| Ok(crate::commit::MODE.store(num(s, 0, 2)?, Ordering::Relaxed))) },
    // どちらかを書くと、もう片方は 0 に (Linux の overcommit_ratio_handler と overcommit_kbytes_handler)
    Entry {
        path: "vm/overcommit_ratio",
        get: || format!("{}", crate::commit::RATIO.load(Ordering::Relaxed)),
        set: Some(|s| {
            crate::commit::RATIO.store(num(s, 0, i32::MAX as usize)?, Ordering::Relaxed);
            Ok(crate::commit::KBYTES.store(0, Ordering::Relaxed))
        }),
    },
    Entry {
        path: "vm/overcommit_kbytes",
        get: || format!("{}", crate::commit::KBYTES.load(Ordering::Relaxed)),
        set: Some(|s| {
            crate::commit::KBYTES.store(num(s, 0, usize::MAX)?, Ordering::Relaxed);
            Ok(crate::commit::RATIO.store(0, Ordering::Relaxed))
        }),
    },
    // 0 から 200 (Linux の MAX_SWAPPINESS)
    Entry {
        path: "vm/swappiness",
        get: || format!("{}", crate::vm::SWAPPINESS.load(Ordering::Relaxed)),
        set: Some(|s| Ok(crate::vm::SWAPPINESS.store(num(s, 0, 200)?, Ordering::Relaxed))),
    },
    Entry {
        path: "vm/min_free_kbytes",
        get: || format!("{}", crate::kalloc::wmark_min() * crate::memlayout::PGSIZE / 1024),
        // 64 KiB から 1 GiB
        set: Some(|s| Ok(crate::kalloc::set_wmark_min(num(s, 64, 1 << 20)? * 1024 / crate::memlayout::PGSIZE))),
    },
    // conntrack (conntrack.rs。Linux の nf_conntrack_standalone.c と同じ名前と既定)
    Entry { path: "net/netfilter/nf_conntrack_acct", get: || format!("{}", crate::conntrack::KNOBS.get().acct as u8), set: Some(|s| { crate::conntrack::KNOBS.get().acct = num(s, 0, 1)? == 1; Ok(()) }) },
    Entry { path: "net/netfilter/nf_conntrack_buckets", get: || format!("{}", crate::conntrack::buckets()), set: None },
    Entry { path: "net/netfilter/nf_conntrack_checksum", get: || format!("{}", crate::conntrack::KNOBS.get().checksum as u8), set: Some(|s| { crate::conntrack::KNOBS.get().checksum = num(s, 0, 1)? == 1; Ok(()) }) },
    Entry { path: "net/netfilter/nf_conntrack_count", get: || format!("{}", crate::conntrack::count()), set: None },
    Entry { path: "net/netfilter/nf_conntrack_generic_timeout", get: || format!("{}", crate::conntrack::TIMEOUTS.get().generic), set: Some(|s| { crate::conntrack::TIMEOUTS.get().generic = num(s, 0, 1 << 30)? as u64; Ok(()) }) },
    Entry { path: "net/netfilter/nf_conntrack_icmp_timeout", get: || format!("{}", crate::conntrack::TIMEOUTS.get().icmp), set: Some(|s| { crate::conntrack::TIMEOUTS.get().icmp = num(s, 0, 1 << 30)? as u64; Ok(()) }) },
    Entry { path: "net/netfilter/nf_conntrack_icmpv6_timeout", get: || format!("{}", crate::conntrack::TIMEOUTS.get().icmpv6), set: Some(|s| { crate::conntrack::TIMEOUTS.get().icmpv6 = num(s, 0, 1 << 30)? as u64; Ok(()) }) },
    Entry { path: "net/netfilter/nf_conntrack_max", get: || format!("{}", crate::conntrack::max()), set: Some(|s| { crate::conntrack::KNOBS.get().max = num(s, 1, 1 << 30)?; Ok(()) }) },
    Entry { path: "net/netfilter/nf_conntrack_tcp_be_liberal", get: || format!("{}", crate::conntrack::KNOBS.get().tcp_be_liberal as u8), set: Some(|s| { crate::conntrack::KNOBS.get().tcp_be_liberal = num(s, 0, 1)? == 1; Ok(()) }) },
    Entry { path: "net/netfilter/nf_conntrack_tcp_ignore_invalid_rst", get: || format!("{}", crate::conntrack::KNOBS.get().tcp_ignore_invalid_rst as u8), set: Some(|s| { crate::conntrack::KNOBS.get().tcp_ignore_invalid_rst = num(s, 0, 1)? == 1; Ok(()) }) },
    Entry { path: "net/netfilter/nf_conntrack_tcp_loose", get: || format!("{}", crate::conntrack::KNOBS.get().tcp_loose as u8), set: Some(|s| { crate::conntrack::KNOBS.get().tcp_loose = num(s, 0, 1)? == 1; Ok(()) }) },
    Entry { path: "net/netfilter/nf_conntrack_tcp_max_retrans", get: || format!("{}", crate::conntrack::KNOBS.get().tcp_max_retrans), set: Some(|s| { crate::conntrack::KNOBS.get().tcp_max_retrans = num(s, 0, 255)? as u8; Ok(()) }) },
    Entry { path: "net/netfilter/nf_conntrack_tcp_timeout_close", get: || format!("{}", crate::conntrack::TIMEOUTS.get().tcp[8]), set: Some(|s| { crate::conntrack::TIMEOUTS.get().tcp[8] = num(s, 0, 1 << 30)? as u64; Ok(()) }) },
    Entry { path: "net/netfilter/nf_conntrack_tcp_timeout_close_wait", get: || format!("{}", crate::conntrack::TIMEOUTS.get().tcp[5]), set: Some(|s| { crate::conntrack::TIMEOUTS.get().tcp[5] = num(s, 0, 1 << 30)? as u64; Ok(()) }) },
    Entry { path: "net/netfilter/nf_conntrack_tcp_timeout_established", get: || format!("{}", crate::conntrack::TIMEOUTS.get().tcp[3]), set: Some(|s| { crate::conntrack::TIMEOUTS.get().tcp[3] = num(s, 0, 1 << 30)? as u64; Ok(()) }) },
    Entry { path: "net/netfilter/nf_conntrack_tcp_timeout_fin_wait", get: || format!("{}", crate::conntrack::TIMEOUTS.get().tcp[4]), set: Some(|s| { crate::conntrack::TIMEOUTS.get().tcp[4] = num(s, 0, 1 << 30)? as u64; Ok(()) }) },
    Entry { path: "net/netfilter/nf_conntrack_tcp_timeout_last_ack", get: || format!("{}", crate::conntrack::TIMEOUTS.get().tcp[6]), set: Some(|s| { crate::conntrack::TIMEOUTS.get().tcp[6] = num(s, 0, 1 << 30)? as u64; Ok(()) }) },
    Entry { path: "net/netfilter/nf_conntrack_tcp_timeout_max_retrans", get: || format!("{}", crate::conntrack::TIMEOUTS.get().tcp[12]), set: Some(|s| { crate::conntrack::TIMEOUTS.get().tcp[12] = num(s, 0, 1 << 30)? as u64; Ok(()) }) },
    Entry { path: "net/netfilter/nf_conntrack_tcp_timeout_syn_recv", get: || format!("{}", crate::conntrack::TIMEOUTS.get().tcp[2]), set: Some(|s| { crate::conntrack::TIMEOUTS.get().tcp[2] = num(s, 0, 1 << 30)? as u64; Ok(()) }) },
    Entry { path: "net/netfilter/nf_conntrack_tcp_timeout_syn_sent", get: || format!("{}", crate::conntrack::TIMEOUTS.get().tcp[1]), set: Some(|s| { crate::conntrack::TIMEOUTS.get().tcp[1] = num(s, 0, 1 << 30)? as u64; Ok(()) }) },
    Entry { path: "net/netfilter/nf_conntrack_tcp_timeout_time_wait", get: || format!("{}", crate::conntrack::TIMEOUTS.get().tcp[7]), set: Some(|s| { crate::conntrack::TIMEOUTS.get().tcp[7] = num(s, 0, 1 << 30)? as u64; Ok(()) }) },
    Entry { path: "net/netfilter/nf_conntrack_tcp_timeout_unacknowledged", get: || format!("{}", crate::conntrack::TIMEOUTS.get().tcp[13]), set: Some(|s| { crate::conntrack::TIMEOUTS.get().tcp[13] = num(s, 0, 1 << 30)? as u64; Ok(()) }) },
    Entry { path: "net/netfilter/nf_conntrack_udp_timeout", get: || format!("{}", crate::conntrack::TIMEOUTS.get().udp), set: Some(|s| { crate::conntrack::TIMEOUTS.get().udp = num(s, 0, 1 << 30)? as u64; Ok(()) }) },
    Entry { path: "net/netfilter/nf_conntrack_udp_timeout_stream", get: || format!("{}", crate::conntrack::TIMEOUTS.get().udp_stream), set: Some(|s| { crate::conntrack::TIMEOUTS.get().udp_stream = num(s, 0, 1 << 30)? as u64; Ok(()) }) },
    Entry { path: "net/nf_conntrack_max", get: || format!("{}", crate::conntrack::max()), set: Some(|s| { crate::conntrack::KNOBS.get().max = num(s, 1, 1 << 30)?; Ok(()) }) },
    // ソケットの入れ物の既定と上限 (inet.rs)、listen の backlog と UNIX のソケットの行列の長さ (netconf.rs)
    fixed!("net/core/optmem_max", "{}", crate::socket::OPTMEM_MAX),
    fixed!("net/core/rmem_default", "{}", crate::inet::UDP_BUF),
    fixed!("net/core/rmem_max", "{}", crate::inet::BUF_MAX),
    net_num!("net/core/somaxconn", 0, i32::MAX as usize, c => c.somaxconn),
    fixed!("net/core/wmem_default", "{}", crate::inet::UDP_BUF),
    fixed!("net/core/wmem_max", "{}", crate::inet::BUF_MAX),
    net_num!("net/unix/max_dgram_qlen", 0, i32::MAX as usize, c => c.dgram_qlen),
    // 分けた NET どうしや外への IPv4 の中継はしない
    fixed!("net/ipv4/ip_default_ttl", "64"),
    fixed!("net/ipv4/ip_forward", "0"),
    // 下の端は上の端まで、ip_unprivileged_port_start より下には置けない (Linux の ipv4_local_port_range と
    // ipv4_privileged_ports)
    Entry {
        path: "net/ipv4/ip_local_port_range",
        get: || {
            let (lo, hi) = crate::netconf::mine().ports;
            format!("{}\t{}", lo, hi)
        },
        set: Some(|s| {
            let c = crate::netconf::mine();
            let (lo, hi) = pair(s, (c.ports.0 as usize, c.ports.1 as usize), 1, 65535)?;
            if hi < lo || lo < c.prot_sock as usize {
                return Err(crate::why::inval());
            }
            crate::netconf::change(|c| c.ports = (lo as u16, hi as u16));
            Ok(())
        }),
    },
    // GATE_OUT の LowPorts (aibox --image) の中は、いつも 0
    Entry {
        path: "net/ipv4/ip_unprivileged_port_start",
        get: || format!("{}", if crate::gate::low_ports(crate::ns::net().unwrap_or(0)) { 0 } else { crate::netconf::mine().prot_sock }),
        set: Some(|s| {
            let v = num(s, 0, 65535)?;
            if (crate::netconf::mine().ports.0 as usize) < v {
                return Err(crate::why::inval());
            }
            crate::netconf::change(|c| c.prot_sock = v as u32);
            Ok(())
        }),
    },
    fixed!("net/ipv4/tcp_allowed_congestion_control", "reno cubic"),
    fixed!("net/ipv4/tcp_available_congestion_control", "reno cubic"),
    Entry {
        path: "net/ipv4/tcp_congestion_control",
        get: || crate::tcpinfo::CONG[crate::netconf::mine().cong as usize].to_string(),
        set: Some(|s| {
            let i = crate::tcpinfo::CONG.iter().position(|c| *c == s.trim()).ok_or(-2)?; // ENOENT
            crate::netconf::change(|c| c.cong = i as u8);
            Ok(())
        }),
    },
    fixed!("net/ipv4/tcp_fin_timeout", "{}", crate::inet::FIN_TIMEOUT),
    net_num!("net/ipv4/tcp_keepalive_intvl", 1, 1 << 20, c => c.keepalive[1]),
    net_num!("net/ipv4/tcp_keepalive_probes", 1, 255, c => c.keepalive[2]),
    net_num!("net/ipv4/tcp_keepalive_time", 1, 1 << 20, c => c.keepalive[0]),
    fixed!("net/ipv4/tcp_retries2", "{}", crate::inet::TCP_RETRIES2),
    fixed!("net/ipv4/tcp_rmem", "4096\t{}\t{}", crate::inet::TCP_RCVBUF, crate::inet::TCP_RMEM_MAX),
    fixed!("net/ipv4/tcp_syn_retries", "{}", crate::inet::SYN_RETRIES),
    fixed!("net/ipv4/tcp_wmem", "4096\t{}\t{}", crate::inet::TCP_SNDBUF, crate::inet::BUF_MAX),
    // ping ソケット (SOCK_DGRAM の ICMP と ICMPv6) を作れる group (既定の 1 0 はだれも。aios の IPv4 の ping はだれでも)
    Entry { path: "net/ipv4/ping_group_range", get: || "1\t0".to_string(), set: None },
    // TIME_WAIT の数の上限 (inet.rs)
    Entry { path: "net/ipv4/tcp_max_tw_buckets", get: || format!("{}", crate::inet::wait_max()), set: Some(|s| { crate::inet::set_wait_max(num(s, 1, i32::MAX as usize)?); Ok(()) }) },
    // SYN cookies (syncookie.rs): 0 使わない、1 つながりかけがいっぱいのとき、2 いつも
    Entry { path: "net/ipv4/tcp_syncookies", get: || format!("{}", crate::syncookie::mode()), set: Some(|s| { crate::syncookie::set_mode(num(s, 0, 2)? as u32); Ok(()) }) },
    // IPv6 の口ごとの値 (addrconf::CONF: all と default と lo と eth0)。addr_gen_mode と forwarding は読むだけ
    Entry { path: "net/ipv6/conf/all/accept_dad", get: || conf_get(0, |c| c.accept_dad), set: Some(|s| conf_set(0, "accept_dad", s)) },
    Entry { path: "net/ipv6/conf/all/accept_ra", get: || conf_get(0, |c| c.accept_ra), set: Some(|s| conf_set(0, "accept_ra", s)) },
    Entry { path: "net/ipv6/conf/all/addr_gen_mode", get: || "0".to_string(), set: None },
    Entry { path: "net/ipv6/conf/all/autoconf", get: || conf_get(0, |c| c.autoconf), set: Some(|s| conf_set(0, "autoconf", s)) },
    Entry { path: "net/ipv6/conf/all/dad_transmits", get: || conf_get(0, |c| c.dad_transmits), set: Some(|s| conf_set(0, "dad_transmits", s)) },
    Entry { path: "net/ipv6/conf/all/disable_ipv6", get: || format!("{}", crate::addrconf::disable_ipv6(0)), set: Some(|s| conf_set(0, "disable_ipv6", s)) },
    Entry { path: "net/ipv6/conf/all/forwarding", get: || "0".to_string(), set: None },
    Entry { path: "net/ipv6/conf/all/hop_limit", get: || conf_get(0, |c| c.hop_limit), set: Some(|s| conf_set(0, "hop_limit", s)) },
    Entry { path: "net/ipv6/conf/all/max_addresses", get: || conf_get(0, |c| c.max_addresses), set: Some(|s| conf_set(0, "max_addresses", s)) },
    Entry { path: "net/ipv6/conf/all/max_desync_factor", get: || conf_get(0, |c| c.max_desync_factor), set: Some(|s| conf_set(0, "max_desync_factor", s)) },
    Entry { path: "net/ipv6/conf/all/mtu", get: || conf_get(0, |c| c.mtu), set: Some(|s| conf_set(0, "mtu", s)) },
    Entry { path: "net/ipv6/conf/all/regen_max_retry", get: || conf_get(0, |c| c.regen_max_retry), set: Some(|s| conf_set(0, "regen_max_retry", s)) },
    Entry { path: "net/ipv6/conf/all/regen_min_advance", get: || conf_get(0, |c| c.regen_min_advance), set: Some(|s| conf_set(0, "regen_min_advance", s)) },
    Entry { path: "net/ipv6/conf/all/temp_prefered_lft", get: || conf_get(0, |c| c.temp_prefered_lft), set: Some(|s| conf_set(0, "temp_prefered_lft", s)) },
    Entry { path: "net/ipv6/conf/all/temp_valid_lft", get: || conf_get(0, |c| c.temp_valid_lft), set: Some(|s| conf_set(0, "temp_valid_lft", s)) },
    Entry { path: "net/ipv6/conf/all/use_tempaddr", get: || conf_get(0, |c| c.use_tempaddr), set: Some(|s| conf_set(0, "use_tempaddr", s)) },
    Entry { path: "net/ipv6/conf/default/accept_dad", get: || conf_get(1, |c| c.accept_dad), set: Some(|s| conf_set(1, "accept_dad", s)) },
    Entry { path: "net/ipv6/conf/default/accept_ra", get: || conf_get(1, |c| c.accept_ra), set: Some(|s| conf_set(1, "accept_ra", s)) },
    Entry { path: "net/ipv6/conf/default/addr_gen_mode", get: || "0".to_string(), set: None },
    Entry { path: "net/ipv6/conf/default/autoconf", get: || conf_get(1, |c| c.autoconf), set: Some(|s| conf_set(1, "autoconf", s)) },
    Entry { path: "net/ipv6/conf/default/dad_transmits", get: || conf_get(1, |c| c.dad_transmits), set: Some(|s| conf_set(1, "dad_transmits", s)) },
    Entry { path: "net/ipv6/conf/default/disable_ipv6", get: || format!("{}", crate::addrconf::disable_ipv6(1)), set: Some(|s| conf_set(1, "disable_ipv6", s)) },
    Entry { path: "net/ipv6/conf/default/forwarding", get: || "0".to_string(), set: None },
    Entry { path: "net/ipv6/conf/default/hop_limit", get: || conf_get(1, |c| c.hop_limit), set: Some(|s| conf_set(1, "hop_limit", s)) },
    Entry { path: "net/ipv6/conf/default/max_addresses", get: || conf_get(1, |c| c.max_addresses), set: Some(|s| conf_set(1, "max_addresses", s)) },
    Entry { path: "net/ipv6/conf/default/max_desync_factor", get: || conf_get(1, |c| c.max_desync_factor), set: Some(|s| conf_set(1, "max_desync_factor", s)) },
    Entry { path: "net/ipv6/conf/default/mtu", get: || conf_get(1, |c| c.mtu), set: Some(|s| conf_set(1, "mtu", s)) },
    Entry { path: "net/ipv6/conf/default/regen_max_retry", get: || conf_get(1, |c| c.regen_max_retry), set: Some(|s| conf_set(1, "regen_max_retry", s)) },
    Entry { path: "net/ipv6/conf/default/regen_min_advance", get: || conf_get(1, |c| c.regen_min_advance), set: Some(|s| conf_set(1, "regen_min_advance", s)) },
    Entry { path: "net/ipv6/conf/default/temp_prefered_lft", get: || conf_get(1, |c| c.temp_prefered_lft), set: Some(|s| conf_set(1, "temp_prefered_lft", s)) },
    Entry { path: "net/ipv6/conf/default/temp_valid_lft", get: || conf_get(1, |c| c.temp_valid_lft), set: Some(|s| conf_set(1, "temp_valid_lft", s)) },
    Entry { path: "net/ipv6/conf/default/use_tempaddr", get: || conf_get(1, |c| c.use_tempaddr), set: Some(|s| conf_set(1, "use_tempaddr", s)) },
    Entry { path: "net/ipv6/conf/lo/accept_dad", get: || conf_get(2, |c| c.accept_dad), set: Some(|s| conf_set(2, "accept_dad", s)) },
    Entry { path: "net/ipv6/conf/lo/accept_ra", get: || conf_get(2, |c| c.accept_ra), set: Some(|s| conf_set(2, "accept_ra", s)) },
    Entry { path: "net/ipv6/conf/lo/addr_gen_mode", get: || "0".to_string(), set: None },
    Entry { path: "net/ipv6/conf/lo/autoconf", get: || conf_get(2, |c| c.autoconf), set: Some(|s| conf_set(2, "autoconf", s)) },
    Entry { path: "net/ipv6/conf/lo/dad_transmits", get: || conf_get(2, |c| c.dad_transmits), set: Some(|s| conf_set(2, "dad_transmits", s)) },
    Entry { path: "net/ipv6/conf/lo/disable_ipv6", get: || format!("{}", crate::addrconf::disable_ipv6(2)), set: Some(|s| conf_set(2, "disable_ipv6", s)) },
    Entry { path: "net/ipv6/conf/lo/forwarding", get: || "0".to_string(), set: None },
    Entry { path: "net/ipv6/conf/lo/hop_limit", get: || conf_get(2, |c| c.hop_limit), set: Some(|s| conf_set(2, "hop_limit", s)) },
    Entry { path: "net/ipv6/conf/lo/max_addresses", get: || conf_get(2, |c| c.max_addresses), set: Some(|s| conf_set(2, "max_addresses", s)) },
    Entry { path: "net/ipv6/conf/lo/max_desync_factor", get: || conf_get(2, |c| c.max_desync_factor), set: Some(|s| conf_set(2, "max_desync_factor", s)) },
    Entry { path: "net/ipv6/conf/lo/mtu", get: || conf_get(2, |c| c.mtu), set: Some(|s| conf_set(2, "mtu", s)) },
    Entry { path: "net/ipv6/conf/lo/regen_max_retry", get: || conf_get(2, |c| c.regen_max_retry), set: Some(|s| conf_set(2, "regen_max_retry", s)) },
    Entry { path: "net/ipv6/conf/lo/regen_min_advance", get: || conf_get(2, |c| c.regen_min_advance), set: Some(|s| conf_set(2, "regen_min_advance", s)) },
    Entry { path: "net/ipv6/conf/lo/temp_prefered_lft", get: || conf_get(2, |c| c.temp_prefered_lft), set: Some(|s| conf_set(2, "temp_prefered_lft", s)) },
    Entry { path: "net/ipv6/conf/lo/temp_valid_lft", get: || conf_get(2, |c| c.temp_valid_lft), set: Some(|s| conf_set(2, "temp_valid_lft", s)) },
    Entry { path: "net/ipv6/conf/lo/use_tempaddr", get: || conf_get(2, |c| c.use_tempaddr), set: Some(|s| conf_set(2, "use_tempaddr", s)) },
    Entry { path: "net/ipv6/conf/eth0/accept_dad", get: || conf_get(3, |c| c.accept_dad), set: Some(|s| conf_set(3, "accept_dad", s)) },
    Entry { path: "net/ipv6/conf/eth0/accept_ra", get: || conf_get(3, |c| c.accept_ra), set: Some(|s| conf_set(3, "accept_ra", s)) },
    Entry { path: "net/ipv6/conf/eth0/addr_gen_mode", get: || "0".to_string(), set: None },
    Entry { path: "net/ipv6/conf/eth0/autoconf", get: || conf_get(3, |c| c.autoconf), set: Some(|s| conf_set(3, "autoconf", s)) },
    Entry { path: "net/ipv6/conf/eth0/dad_transmits", get: || conf_get(3, |c| c.dad_transmits), set: Some(|s| conf_set(3, "dad_transmits", s)) },
    Entry { path: "net/ipv6/conf/eth0/disable_ipv6", get: || format!("{}", crate::addrconf::disable_ipv6(3)), set: Some(|s| conf_set(3, "disable_ipv6", s)) },
    Entry { path: "net/ipv6/conf/eth0/forwarding", get: || "0".to_string(), set: None },
    Entry { path: "net/ipv6/conf/eth0/hop_limit", get: || conf_get(3, |c| c.hop_limit), set: Some(|s| conf_set(3, "hop_limit", s)) },
    Entry { path: "net/ipv6/conf/eth0/max_addresses", get: || conf_get(3, |c| c.max_addresses), set: Some(|s| conf_set(3, "max_addresses", s)) },
    Entry { path: "net/ipv6/conf/eth0/max_desync_factor", get: || conf_get(3, |c| c.max_desync_factor), set: Some(|s| conf_set(3, "max_desync_factor", s)) },
    Entry { path: "net/ipv6/conf/eth0/mtu", get: || conf_get(3, |c| c.mtu), set: Some(|s| conf_set(3, "mtu", s)) },
    Entry { path: "net/ipv6/conf/eth0/regen_max_retry", get: || conf_get(3, |c| c.regen_max_retry), set: Some(|s| conf_set(3, "regen_max_retry", s)) },
    Entry { path: "net/ipv6/conf/eth0/regen_min_advance", get: || conf_get(3, |c| c.regen_min_advance), set: Some(|s| conf_set(3, "regen_min_advance", s)) },
    Entry { path: "net/ipv6/conf/eth0/temp_prefered_lft", get: || conf_get(3, |c| c.temp_prefered_lft), set: Some(|s| conf_set(3, "temp_prefered_lft", s)) },
    Entry { path: "net/ipv6/conf/eth0/temp_valid_lft", get: || conf_get(3, |c| c.temp_valid_lft), set: Some(|s| conf_set(3, "temp_valid_lft", s)) },
    Entry { path: "net/ipv6/conf/eth0/use_tempaddr", get: || conf_get(3, |c| c.use_tempaddr), set: Some(|s| conf_set(3, "use_tempaddr", s)) },
];

/// パスを / で分けたものの d 番目まで
fn prefix(path: &str, d: usize) -> impl Iterator<Item = &str> {
    path.split('/').take(d)
}

const USER_DISPATCH: &str = "kernel/syscall_user_dispatch";

/// いまはないもの: この CPU にはないもの、IPv6 のない機械 (ipv6.disable=1) の net/ipv6、分けた NET の中の eth0 のもの
fn absent(j: usize) -> bool {
    let p = TABLE[j].path;
    (!crate::arch::regs::USER_DISPATCH && p == USER_DISPATCH)
        || (p.starts_with("net/ipv6/") && (crate::addrconf::off() || (p.starts_with("net/ipv6/conf/eth0/") && crate::ns::net().is_some())))
}

/// 表の i 番のパスの、はじめの d 個が、j 番のものと同じか
pub fn same_dir(i: usize, j: usize, d: usize) -> bool {
    !absent(j) && TABLE[j].path.split('/').count() > d && prefix(TABLE[i].path, d).eq(prefix(TABLE[j].path, d))
}

/// ディレクトリ (i 番のはじめの d 個) の中の name。(表の番号, ファイルか)。番号はそこを通るものの最初
pub fn lookup(i: usize, d: usize, name: &str) -> Option<(usize, bool)> {
    let j = (0..TABLE.len()).find(|&j| same_dir(i, j, d) && TABLE[j].path.split('/').nth(d) == Some(name))?;
    Some((j, TABLE[j].path.split('/').count() == d + 1))
}

/// ディレクトリの中身: (名前, 表の番号, ファイルか)
pub fn list(i: usize, d: usize) -> alloc::vec::Vec<(&'static str, usize, bool)> {
    let mut v: alloc::vec::Vec<(&'static str, usize, bool)> = alloc::vec::Vec::new();
    for j in 0..TABLE.len() {
        if !same_dir(i, j, d) {
            continue;
        }
        let Some(name) = TABLE[j].path.split('/').nth(d) else { continue };
        if !v.iter().any(|x| x.0 == name) {
            v.push((name, j, TABLE[j].path.split('/').count() == d + 1));
        }
    }
    v
}
