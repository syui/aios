// cgroup v2 の核 (Linux の kernel/cgroup/cgroup.c) と pids controller (kernel/cgroup/pids.c) と cpu controller
// (kernel/sched の CGROUP_SCHED) と memory controller (mm/memcontrol.c) と io controller (block/blk-cgroup.c): 手本の
// test/linux.config の CGROUPS、CGROUP_PIDS、CGROUP_SCHED、FAIR_GROUP_SCHED、CFS_BANDWIDTH、MEMCG、BLK_DEV_THROTTLING
// (BLK_CGROUP を選ぶ)、BLK_CGROUP_IOCOST、BLK_CGROUP_IOLATENCY、BLK_CGROUP_IOPRIO、CGROUP_CPUACCT (v1 の木にだけ:
// kernel/sched/cpuacct.c)、MEMCG_V1 (v1 の木の memory: mm/memcontrol-v1.c)
//
//   木         ディレクトリの木 1 つ (根の番号は 1)。プロセスのいるところは Proc の cgroup (番号: ディレクトリの ino と
//              同じ。Linux の cgroup_id)。fork とスレッドは親のところ、clone3 の CLONE_INTO_CGROUP ならその fd のところ
//   cgroup2    mount -t cgroup2 (分けあう 1 つのファイルシステム: 同じところにもう一度は EBUSY)。根は cgroup の namespace
//              の根。はじめてかぶせるまで /proc/PID/cgroup は空 (Linux の cgrp_dfl_visible)
//   ファイル   cgroup.procs と cgroup.threads (書いて移す)、cgroup.controllers と cgroup.subtree_control (controller は
//              cpu、io、memory、pids)、cgroup.max.depth と cgroup.max.descendants (mkdir の上限: EAGAIN)、cgroup.stat、
//              cgroup.type (domain、domain threaded、domain invalid、threaded)、cgroup.events (populated と frozen)、
//              cgroup.freeze (1 で中と子孫を凍らせる: シグナルの道でとけるか SIGKILL まで眠る。proc.rs の
//              freeze_while_frozen)、cgroup.kill (中のみなに SIGKILL)、cgroup.stat.local、cpu.stat (走った時間) と
//              cpu.stat.local。根には type、events、freeze、kill、stat.local、pids.* がない
//   pids       親の cgroup.subtree_control に +pids で、子に pids.max / current / peak / events / events.local。数は
//              タスク (スレッドも 1 つ。片づけていないゾンビの代表もまだ数える) で、その cgroup と子孫のもの。fork と
//              スレッドを作るときに、いる (CLONE_INTO_CGROUP なら行き先の) cgroup から根の手前まで、どこかで pids.max を
//              こえれば EAGAIN (proc.rs の clone が can_fork を呼ぶ)。移すときは上限を見ない。pids は threaded の
//              controller なので、中にプロセスがいても +pids できる (子に中のものがいなければ)。そのときその cgroup は
//              domain threaded になり、子は domain invalid (移せない: EOPNOTSUPP)。threaded の cgroup にも +pids できる
//   threaded   cgroup.type に threaded を書くと、親の domain (thread root: domain threaded) に入る (戻せない)。中にプロセス
//              がいる、domain の controller (io、memory) を子に渡している、親の domain が domain invalid か、中のものが
//              いる domain の子を持つなら EOPNOTSUPP (根はかまわない: mixable)。threaded の subtree の中ではスレッドを
//              ばらばらに置ける (cgroup.threads に書く。ほかの domain へは EOPNOTSUPP)。プロセスはみな domain のもの:
//              domain の cgroup.procs は subtree のプロセスを見せ、threaded の cgroup.procs は読めない (EOPNOTSUPP。書くと
//              プロセスのスレッドをみなそこへ)、cgroup.kill は EOPNOTSUPP。threaded の中に作ったものと、thread root の
//              domain の子は domain invalid。threaded の cgroup には threaded の controller (cpu、pids) だけ
//   mkdir      子の cgroup (名前に改行は EINVAL)。持ち主は作った人 (fsuid)、許しは mode のまま。ファイルは 0644 か 0444
//              (kill は 0200)。chmod と chown はできる (任せる: delegate)。ファイルは作れない (EACCES)、名前は変えられ
//              ない (EPERM)。rmdir は中にプロセスか子の cgroup があれば EBUSY
//   移す       cgroup.procs に pid (0 は自分、スレッドの番号ならそのプロセス) を書く: もとと行き先の共通の祖先の
//              cgroup.procs に書けなければ EACCES (Linux の cgroup_procs_write_permission)。cgroup.threads は同じ domain
//              の中だけ (EOPNOTSUPP)
//   namespace  /proc/PID/cgroup のパスは、読む人の cgroup の namespace の根から (外のものは /../NAME)
//   /proc/PID/cgroup、/proc/cgroups (v1 にもある controller: cpu、cpuacct、blkio、memory、pids)、/sys/kernel/cgroup の delegate と features
//   は procfs と sysfs が、ここのものを見せる
//   知らせ     cgroup.events (populated と frozen が変わったとき)、pids.events / pids.events.local (上限に当たったとき)、
//              memory.events / events.local / swap.events: Linux の kernfs と同じく、開いた口は位置 0 から読むまで poll が
//              POLLPRI | POLLERR も (開いたばかりも)、inotify にはそのファイルと cgroup のディレクトリへ IN_MODIFY。proc.rs
//              の fork、exit、凍る・とけるが changed を呼ぶ
//   cpu        親の cgroup.subtree_control に +cpu で、子に cpu.weight (1〜10000: Linux の shares の 1024 が 100)、
//              cpu.weight.nice、cpu.idle (重み 3)、cpu.max (quota と期間)、cpu.max.burst。cpu.stat に nr_periods ほか (根も)。
//              重み: 入れものごとに sched.rs の組を作り、そこが根から順に分ける。上限: 走った時間を (切りかえと tick で)
//              上限のある入れもの (祖先も) につけ、5 ms ずつ借りて、借りられなければ組を止める。期間の終わり
//              (cpu_period_tick: cpu0 の tick) に quota を足してとく。Linux の CFS_BANDWIDTH と同じかたちを、CPU ごとでなく
//              1 つの runqueue で
//   memory     親の cgroup.subtree_control に +memory で、子に memory.current / peak / min / low / high / max / events /
//              events.local / stat / oom.group / reclaim と memory.swap.*。根にも memory.stat (システムぜんたい) と
//              memory.reclaim。数と charge は memcg.rs (無名のページ、ページ表、tmpfs、ext4 のキャッシュ、カーネルのスタック:
//              作ったタスクの入れものに) と、スワップのスロット (swap.rs が出すときに charge し、memory.swap.max をこえれば
//              出さない)。回収は vm.rs の reclaim_memcg (mem_reclaim: 入れものと子孫のページキャッシュと、swappiness が 0
//              でなくスワップに空きがあれば無名のページ)。memory.max をこえる
//              charge は memcg.rs → mem_oom: events の max を数えて回収し、だめなら oom を数えて中のプロセスで badness の
//              いちばん大きいものを SIGKILL (oom.group なら中のみな)。上限を見ない ext4 のページで max か high をこえたら、
//              mem_high がユーザーへ戻る前に回収し (max はだめなら OOM)、high はこえたぶん待たせる。memory.max / high を
//              下げたら回収し、max は中のものが下回るまで殺す。memory.reclaim は 1/4 ずつ回収 (16 回空かなければ EAGAIN)。
//              domain の controller: threaded の
//              cgroup にはなく、タスクのいる cgroup では +memory は EBUSY。タスクの入れものは domain から上で memory を
//              持つはじめのもの (Proc の memcg: 移す・+memory / -memory のたびに task_refresh)。-memory / rmdir した入れものは
//              ページがなくなるまで残る (cgroup.stat の nr_dying_subsys_memory)
//   io         +io で子に io.stat と io.max (入れものは blkcg.rs: タスクの入れものは Proc の iocg、task_refresh で
//              なおす)。根の io.stat はディスクの読み書き。io.max は Linux の tg_set_limit の書きかた (ディスクは
//              "MAJ:MIN" で、block.rs の disk_dev のものだけ: パーティションと、ないものは ENODEV)。子の io.weight
//              (Linux の blk-iocost.c: 既定とディスクごとの重み) と io.latency (blk-iolatency.c: target)、根の
//              io.cost.qos と io.cost.model (はじめて書いたときにディスクの iocost (IOC) ができる。既定は Linux の
//              autop: virtio-blk は回るディスクの、SD は SSD のもの)、io.prio.class (blk-ioprio.c: 根にも、v1 の
//              blkio.prio.class にも)。enable=1 のあいだ io.stat に cost.vrate (根) と cost.usage (blkcg.rs が数える
//              読み書きの重さ)
//   v1         v1 の木 (mount -t cgroup) は cgroup1.rs。v2 で使っていない cpu、io、memory、pids は v1 の木へ移せる
//              (v1_bind: v2 の子に入れもの (消えかけのものも) があれば EBUSY)。移したものの入れものは、v1 の cgroup ごとの影
//              (V1MAP) に v2 と同じ形で持ち、タスクの場所は at が引く。cpuacct は v1 の木にだけある (v2 には出ない: Linux の
//              cgrp_dfl_inhibit_ss_mask)。走った時間は、proc.rs のスケジューラが切りかえるたびに cpuacct_charge で CPU ごとに
//              足す (ACCT)
//   v1 の memory  入れものは memcg.rs のもの (根の影にはない: 根の数はシステムぜんたい)。ファイルは Linux の
//              mem_cgroup_legacy_files と memsw_files (mem_v1_read と mem_v1_write): usage / max_usage / limit / failcnt
//              (memory、memsw、kmem、kmem.tcp)、soft_limit (書いても変わらない)、stat (v1 の形: その入れものだけの数と
//              total_ のついた子孫もの)、force_empty、use_hierarchy (1 だけ)、swappiness、move_charge_at_immigrate (0 だけ)、
//              oom_control、pressure_level と cgroup.event_control。上限は "-1" が max で、memory は memsw をこえられず
//              (EINVAL)、使っているより小さくすると回収し、空かなければ EBUSY。memsw (memory とスワップ) の上限は memcg.rs の
//              try_charge が memory より先に見る。oom_kill_disable なら OOM で殺さずに、空くか上限を上げるか 0 にされるか
//              SIGKILL まで待たせる (under_oom: Linux の memcg1_oom_synchronize)。cgroup.event_control に "EFD CFD ARGS"
//              を書くと eventfd に知らせる (Linux の memcg_write_event_control): usage と memsw のしきい値 (memcg.rs の窓を
//              出たら、ユーザーから入ったところで mem_thresholds が)、OOM (その入れものと子孫に)、pressure_level (回収で
//              見たページと空けたページの 512 ページの窓から level。祖先へは mode で)。rmdir でみな 1 つ知らせて消える。
//              根のしきい値は、根の数がシステムぜんたいなので窓でなく、ユーザーのページの出入り 128 ごとに見る (Linux の
//              memcg1_check_events。根のページを外すのは数えない)
// まだ: io.weight の重みで分けること、io.latency の待たせ、io.cost.qos の vrate を動かすこと、io.prio.class で読み書きの
// 優先度を変えること (書いた値を持って見せるだけ。cost.vrate はいつも 100.00)
use crate::cell::Bkl;
use crate::proc::{self, State};
use crate::sched;
use crate::vfs::*;
use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet};
use alloc::format;
use alloc::rc::{Rc, Weak};
use alloc::string::String;
use alloc::vec::Vec;
use core::any::Any;
use core::cell::Cell;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};

const ESRCH: i64 = 3;
const EBADF: i64 = 9;
const EAGAIN: i64 = 11;
const EACCES: i64 = 13;
const EBUSY: i64 = 16;
const ERANGE: i64 = 34;
const EOPNOTSUPP: i64 = 95;
const CGROUP2_SUPER_MAGIC: u64 = 0x6367_7270;

/// 根の cgroup の番号 (ディレクトリの ino)
pub const ROOT: u64 = crate::ns::CGROUP_ROOT;

/// pids.max の "max" (Linux の PIDS_MAX: PID_MAX_LIMIT + 1。これから上は書けない)
const PIDS_MAX: i64 = 4 * 1024 * 1024 + 1;

/// ファイル (名前、許し、根にもあるか)。Linux の cgroup_base_files の順と、controller (ssid の順: cpu、io、memory、
/// pids) のもの (その入れものを持つ cgroup だけ。根は根にもあるものだけ)
const FILES: [(&str, u32, bool); 51] = [
    ("cgroup.type", 0o644, false),
    ("cgroup.procs", 0o644, true),
    ("cgroup.threads", 0o644, true),
    ("cgroup.controllers", 0o444, true),
    ("cgroup.subtree_control", 0o644, true),
    ("cgroup.events", 0o444, false),
    ("cgroup.max.descendants", 0o644, true),
    ("cgroup.max.depth", 0o644, true),
    ("cgroup.stat", 0o444, true),
    ("cgroup.stat.local", 0o444, false),
    ("cgroup.freeze", 0o644, false),
    ("cgroup.kill", 0o200, false),
    ("cpu.stat", 0o444, true),
    ("cpu.stat.local", 0o444, true),
    ("cpu.weight", 0o644, false),
    ("cpu.weight.nice", 0o644, false),
    ("cpu.idle", 0o644, false),
    ("cpu.max", 0o644, false),
    ("cpu.max.burst", 0o644, false),
    ("io.stat", 0o444, true),
    ("io.max", 0o644, false),
    ("io.latency", 0o644, false),
    ("io.weight", 0o644, false),
    ("io.cost.qos", 0o644, true),
    ("io.cost.model", 0o644, true),
    ("io.prio.class", 0o644, true),
    ("memory.current", 0o444, false),
    ("memory.peak", 0o644, false),
    ("memory.min", 0o644, false),
    ("memory.low", 0o644, false),
    ("memory.high", 0o644, false),
    ("memory.max", 0o644, false),
    ("memory.events", 0o444, false),
    ("memory.events.local", 0o444, false),
    ("memory.stat", 0o444, true),
    ("memory.oom.group", 0o644, false),
    ("memory.reclaim", 0o200, true),
    ("memory.swap.current", 0o444, false),
    ("memory.swap.high", 0o644, false),
    ("memory.swap.max", 0o644, false),
    ("memory.swap.peak", 0o644, false),
    ("memory.swap.events", 0o444, false),
    ("pids.max", 0o644, false),
    ("pids.current", 0o444, false),
    ("pids.peak", 0o444, false),
    ("pids.events", 0o444, false),
    ("pids.events.local", 0o444, false),
    ("io.pressure", 0o644, true),
    ("memory.pressure", 0o644, true),
    ("cpu.pressure", 0o644, true),
    ("cgroup.pressure", 0o644, true),
];
const F_TYPE: u8 = 0;
const F_PROCS: u8 = 1;
const F_THREADS: u8 = 2;
const F_CONTROLLERS: u8 = 3;
const F_SUBTREE: u8 = 4;
const F_EVENTS: u8 = 5;
const F_MAX_DESC: u8 = 6;
const F_MAX_DEPTH: u8 = 7;
const F_STAT: u8 = 8;
const F_STAT_LOCAL: u8 = 9;
const F_FREEZE: u8 = 10;
const F_KILL: u8 = 11;
const F_CPU_STAT: u8 = 12;
const F_CPU_STAT_LOCAL: u8 = 13;
const F_CPU_WEIGHT: u8 = 14;
const F_CPU_NICE: u8 = 15;
const F_CPU_IDLE: u8 = 16;
const F_CPU_MAX: u8 = 17;
const F_CPU_BURST: u8 = 18;
const F_IO_STAT: u8 = 19;
const F_IO_MAX: u8 = 20;
const F_IO_LATENCY: u8 = 21;
const F_IO_WEIGHT: u8 = 22;
const F_IO_COST_QOS: u8 = 23;
const F_IO_COST_MODEL: u8 = 24;
const F_IO_PRIO: u8 = 25;
const F_MEM_CURRENT: u8 = 26;
const F_MEM_PEAK: u8 = 27;
const F_MEM_MIN: u8 = 28;
const F_MEM_LOW: u8 = 29;
const F_MEM_HIGH: u8 = 30;
const F_MEM_MAX: u8 = 31;
const F_MEM_EVENTS: u8 = 32;
const F_MEM_EVENTS_LOCAL: u8 = 33;
const F_MEM_STAT: u8 = 34;
const F_MEM_OOM_GROUP: u8 = 35;
const F_MEM_RECLAIM: u8 = 36;
const F_SWAP_CURRENT: u8 = 37;
const F_SWAP_HIGH: u8 = 38;
const F_SWAP_MAX: u8 = 39;
const F_SWAP_PEAK: u8 = 40;
const F_SWAP_EVENTS: u8 = 41;
const F_PIDS_MAX: u8 = 42;
const F_PIDS_CURRENT: u8 = 43;
const F_PIDS_PEAK: u8 = 44;
const F_PIDS_EVENTS: u8 = 45;
const F_PIDS_EVENTS_LOCAL: u8 = 46;
/// 待ちの目もり (psi.rs): F_PSI からの 3 つは psi::IO、MEM、CPU の順
const F_PSI: u8 = 47;
const F_PSI_CPU: u8 = 49;
const F_PRESSURE: u8 = 50;

/// controller (Linux の ssid の順: cgroup.controllers に出す順)。cpu と pids は threaded の controller、io と memory は
/// domain の controller (threaded の cgroup には入れものがない)
pub const C_CPU: u8 = 1;
pub const C_IO: u8 = 2;
pub const C_MEMORY: u8 = 4;
pub const C_PIDS: u8 = 8;
/// v1 の木にだけある controller (v2 の cgroup.controllers に出ず、+cpuacct は知らない名前と同じ EINVAL)
pub const C_CPUACCT: u8 = 16;
const CONTROLLERS: [(&str, u8); 4] = [("cpu", C_CPU), ("io", C_IO), ("memory", C_MEMORY), ("pids", C_PIDS)];
/// threaded の controller (Linux の cgrp_dfl_threaded_ss_mask)
const THREADED: u8 = C_CPU | C_PIDS;

/// controller の名前を空白で並べる (Linux の cgroup_print_ss_mask: なければ改行もない)
fn mask_text(m: u8) -> String {
    let v: Vec<&str> = CONTROLLERS.iter().filter(|c| m & c.1 != 0).map(|c| c.0).collect();
    if v.is_empty() { String::new() } else { format!("{}\n", v.join(" ")) }
}
/// cgroup ごとの番号の幅 (ディレクトリと、そのあとにファイルの ino)
const STRIDE: u64 = 64;

/// 名前つきの許しと持ち主と時刻 (Linux の kernfs の iattr)
#[derive(Clone, Copy)]
struct Attr {
    mode: u32,
    uid: u32,
    gid: u32,
    mtime: u64,
    ctime: u64,
}

struct Cg {
    /// 親 (根は 0)
    parent: u64,
    /// v1 の木の番号 (v1 の cgroup の影だけ。v2 は 0)
    hid: u32,
    name: String,
    /// 子の cgroup (番号は作った順。消したものは外す) と、その名前から番号 (v2 だけ)
    kids: BTreeSet<u64>,
    names: BTreeMap<String, u64>,
    /// cgroup.max.depth と cgroup.max.descendants (i32::MAX は max)
    max_depth: i32,
    max_desc: i32,
    /// 生きている子孫の数 (Linux の nr_descendants)
    nr_desc: u32,
    /// cgroup.freeze に書いた値と、凍らせた時刻 (ns)、それまでに凍っていた時間 (ns: cgroup.stat.local の frozen_usec)
    freeze: bool,
    freeze_at: u64,
    frozen_ns: u64,
    /// rmdir したもの (まだプロセス (ゾンビ) が指しているあいだだけ残す: /proc/PID/cgroup の " (deleted)")
    dead: bool,
    /// cgroup.subtree_control (C_CPU、C_IO、C_MEMORY、C_PIDS: 子がその入れものを持つ)
    subtree: u8,
    /// threaded なら入っている domain (thread root。Linux の dom_cgrp)。0 は domain (dom_cgrp が自分)
    dom: u64,
    /// pids の入れもの (Linux の pids_cgroup の css: 親が +pids しているあいだ。根は持たない (数えない))
    pids: Option<Pids>,
    /// cpu の入れもの (Linux の task_group: 親が +cpu しているあいだ。根のものは持たない)
    cpu: Option<CpuCg>,
    /// io の入れもの (blkcg.rs の番号。Linux の blkcg: 親が +io しているあいだ。0 はない。根も 0: 数えない)
    io: u16,
    /// io の入れもののきまり (io.weight、io.latency、io.prio.class: 入れものを作るたびにはじめから)
    io_conf: IoConf,
    /// memory の入れもの (memcg.rs の番号: 親が +memory しているあいだ。0 はない。根も 0: 数えない)
    mem: u16,
    /// 使わなくなった memory の入れもの (-memory、rmdir したもの): charge したページがなくなるまで (Linux の dying の
    /// css: cgroup.stat の nr_dying_subsys_memory。rmdir した cgroup もそれまで残る)
    mem_dying: Vec<u16>,
    /// 知らせの数 (cgroup.events、pids.events、pids.events.local、memory.events、memory.events.local、
    /// memory.swap.events: Linux の kernfs の on->event。1 から)。ほかのファイルはいつも 1
    ev: [u64; 6],
    /// 前に知らせたときの cgroup.events の (populated, frozen)
    ev_state: (bool, bool),
    dir: Attr,
    /// ファイルごと (別に置く: Cg を小さくして、BTreeMap の入れかえで大きなものをカーネルのスタックに積まない)
    files: Box<[Attr; FILES.len()]>,
}

/// pids の入れもの (Linux の pids_cgroup)。数 (pids.current) はとっておかず、そのつど数える (count)
#[derive(Clone, Copy)]
struct Pids {
    /// pids.max (PIDS_MAX は max)
    max: i64,
    /// pids.peak (Linux の watermark)
    peak: i64,
    /// events[PIDCG_MAX]: ここか子孫で上限に当たった数 (pids.events)
    ev_max: u64,
    /// events_local[PIDCG_MAX]: ここの上限に当たった数 (pids.events.local)
    local_max: u64,
    /// events_local[PIDCG_FORKFAIL]: ここで fork にしくじった数 (pids_localevents のときの pids.events と
    /// pids.events.local。はじめの 1 回は kmsg に)
    forkfail: u64,
}

const NEW_PIDS: Pids = Pids { max: PIDS_MAX, peak: 0, ev_max: 0, local_max: 0, forkfail: 0 };

/// io の入れもののきまり (Linux の ioc_cgrp の dfl_weight、iocg の cfg_weight、iolatency_grp の min_lat_nsec、
/// ioprio_blkcg の prio_policy)
#[derive(Clone, Copy)]
struct IoConf {
    /// io.weight の既定 (1..10000)
    dfl: u16,
    /// io.weight のディスクの重み (0 はなし: 既定を使う)
    weight: u16,
    /// io.latency の target (ns。0 はなし)
    lat_ns: u64,
    /// io.prio.class (PRIO_CLASS の番号)
    prio: u8,
}

const NEW_IO: IoConf = IoConf { dfl: 100, weight: 0, lat_ns: 0, prio: 0 };

/// io.prio.class の名前 (Linux の blk-ioprio.c の policy_name)
const PRIO_CLASS: [&str; 5] = ["no-change", "promote-to-rt", "restrict-to-be", "idle", "none-to-rt"];

/// ディスクの iocost (Linux の struct ioc の enabled と params: io.cost.qos か io.cost.model にそのディスクをはじめて
/// 書いたときにでき、消えない)
#[derive(Clone, Copy)]
struct Ioc {
    enabled: bool,
    /// io.cost.qos の ctrl=user (でなければ qos は autop のもの)
    user_qos: bool,
    /// rpct (ppm)、rlat (µs)、wpct (ppm)、wlat (µs)、min (ppm)、max (ppm) (Linux の QOS_*)
    qos: [u32; 6],
    /// io.cost.model の ctrl=user (でなければ lcoefs は autop のもの)
    user_model: bool,
    /// rbps、rseqiops、rrandiops、wbps、wseqiops、wrandiops、flushiops (Linux の I_LCOEF_*)
    lcoefs: [u64; 7],
}

static IOC: Bkl<Option<Ioc>> = Bkl::new(None);
const QOS_MIN: usize = 4;
const QOS_MAX: usize = 5;
/// io.cost.qos の min と max のはば (Linux の VRATE_MIN_PPM と VRATE_MAX_PPM: 1% と 10000%)
const VRATE_MIN_PPM: i64 = 10_000;
const VRATE_MAX_PPM: i64 = 100_000_000;

static TREE: Bkl<BTreeMap<u64, Cg>> = Bkl::new(BTreeMap::new());
static NEXT: Bkl<u64> = Bkl::new(ROOT + STRIDE);
/// cgroup2 をかぶせたことがある (Linux の cgrp_dfl_visible: それまで /proc/PID/cgroup に出さない)
static VISIBLE: AtomicBool = AtomicBool::new(false);
/// nsdelegate (マウントのオプション: namespace の根を任せる境目にする。Linux の CGRP_ROOT_NS_DELEGATE)
static NS_DELEGATE: AtomicBool = AtomicBool::new(false);
/// pids_localevents (マウントのオプション: pids.events を v1 のように、ここで fork にしくじった数に。Linux の
/// CGRP_ROOT_PIDS_LOCAL_EVENTS)
static PIDS_LOCAL: AtomicBool = AtomicBool::new(false);
static FS: AtomicUsize = AtomicUsize::new(0);

fn fs_id() -> usize {
    match FS.load(Ordering::Relaxed) {
        0 => {
            let id = new_fs_id();
            FS.store(id, Ordering::Relaxed);
            id
        }
        id => id,
    }
}

fn attr(mode: u32, uid: u32, gid: u32) -> Attr {
    let now = crate::timer::epoch_ns();
    Attr { mode, uid, gid, mtime: now, ctime: now }
}

fn new_cg(parent: u64, name: String, uid: u32, gid: u32, mode: u32) -> Cg {
    Cg {
        parent,
        hid: 0,
        name,
        kids: BTreeSet::new(),
        names: BTreeMap::new(),
        max_depth: i32::MAX,
        max_desc: i32::MAX,
        nr_desc: 0,
        freeze: false,
        freeze_at: 0,
        frozen_ns: 0,
        dead: false,
        subtree: 0,
        dom: 0,
        pids: None,
        cpu: None,
        io: 0,
        io_conf: NEW_IO,
        mem: 0,
        mem_dying: Vec::new(),
        ev: [1; 6],
        ev_state: (false, false),
        dir: attr(S_IFDIR | mode, uid, gid),
        files: Box::new(FILES.map(|(_, m, _)| attr(S_IFREG | m, uid, gid))),
    }
}

/// 木 (はじめて触るときに根を作る: 根のディレクトリは 0555、持ち主は root)
fn tree() -> &'static mut BTreeMap<u64, Cg> {
    let t = TREE.get();
    if t.is_empty() {
        t.insert(ROOT, new_cg(0, String::new(), 0, 0, 0o555));
    }
    t
}

fn get(id: u64) -> Option<&'static mut Cg> {
    if id & V1 != 0 { V1MAP.get().get_mut(&id) } else { tree().get_mut(&id) }
}

fn live_cg(id: u64) -> Result<&'static mut Cg, i64> {
    get(id).filter(|c| !c.dead).ok_or(-ENODEV)
}

/// 根から id までの番号 (根をふくむ)
fn chain(id: u64) -> Vec<u64> {
    let mut v = Vec::new();
    let mut c = id;
    while c != 0 {
        v.push(c);
        c = get(c).map_or(0, |g| g.parent);
    }
    v.reverse();
    v
}

/// a は b か b の子孫か (Linux の cgroup_is_descendant)
fn descends(a: u64, b: u64) -> bool {
    let mut c = a;
    while c != 0 {
        if c == b {
            return true;
        }
        c = get(c).map_or(0, |g| g.parent);
    }
    false
}

/// 共通の祖先
fn common(a: u64, b: u64) -> u64 {
    let mut c = a;
    while !descends(b, c) {
        c = get(c).map_or(ROOT, |g| g.parent);
    }
    c
}

/// from (namespace の根) から見た id のパス (Linux の kernfs_path_from_node: 同じなら /、外は /.. を重ねる)
fn path_from(id: u64, from: u64) -> String {
    if id == from {
        return String::from("/");
    }
    let (ct, cf) = (chain(id), chain(from));
    let n = ct.iter().zip(cf.iter()).take_while(|(a, b)| a == b).count();
    let mut s = String::new();
    for _ in n..cf.len() {
        s.push_str("/..");
    }
    for &c in &ct[n..] {
        s.push('/');
        s.push_str(get(c).map_or("", |g| g.name.as_str()));
    }
    s
}

/// id とその子孫
fn subtree(id: u64) -> Vec<u64> {
    let mut v = alloc::vec![id];
    let mut i = 0;
    while i < v.len() {
        if let Some(g) = get(v[i]) {
            v.extend(g.kids.iter().copied());
        }
        i += 1;
    }
    v
}

/// id と子孫の中にいるもの (カーネルのスレッドはのぞく。ゾンビも)。中のものだけを見る (前は、cgroup.procs や cgroup.events を読むたび、
/// タスクを移すたびに、生きているものをみな見ていた)
fn inside(id: u64) -> impl Iterator<Item = &'static mut proc::Proc> {
    subtree(id).into_iter().flat_map(proc::in_cgroup).filter(|p| !p.kthread)
}

/// controller c の入れものが id かその子孫になるもの (走る順番の組を直すときなど)。v1 の木の cgroup なら、みな
fn under(id: u64, c: u8) -> alloc::boxed::Box<dyn Iterator<Item = &'static mut proc::Proc>> {
    if V1_MASK.load(Ordering::Relaxed) & c != 0 {
        return alloc::boxed::Box::new(proc::live());
    }
    alloc::boxed::Box::new(subtree(id).into_iter().flat_map(proc::in_cgroup))
}

/// 消した cgroup で、もうだれも指していないものを片づける (時間は親へ)。使わなくなった memory の入れものは、ページが
/// なくなっていれば空ける (rmdir した cgroup はそれまで残す: Linux の css の参照)
fn sweep() {
    // (ヒープのブロックだけが残っているものは、たまったら、まとめて親のものに)
    crate::memcg::reparent(16);
    DYING.get().retain(|&id| {
        get(id).is_some_and(|g| {
            g.mem_dying.retain(|&s| !crate::memcg::release(s));
            !g.mem_dying.is_empty()
        })
    });
    V1_MEM_DYING.get().retain(|&s| !crate::memcg::release(s));
    // (消したものの子は、みな先に消したもの)
    let parents: BTreeSet<u64> = DEAD.get().iter().filter_map(|&d| get(d)).map(|g| g.parent).collect();
    DEAD.get().retain(|&id| {
        if parents.contains(&id) || proc::in_cgroup(id).next().is_some() || get(id).is_some_and(|g| !g.mem_dying.is_empty()) {
            return true;
        }
        if let Some(g) = tree().remove(&id) {
            if let Some(c) = g.cpu {
                cpu_gone(id, c);
            }
            proc::cgroup_forget(id, g.parent);
        }
        false
    });
}

/// id か、その祖先が凍らせている (Linux の e_freeze)
fn freezing(id: u64) -> bool {
    chain(id).iter().any(|&c| get(c).is_some_and(|g| g.freeze))
}

/// 凍らせていて、中と子孫のスレッドがみな凍って眠っている (Linux の CGRP_FROZEN。中が空でも)
fn frozen(id: u64) -> bool {
    freezing(id) && inside(id).filter(|p| p.state != State::Zombie).all(|p| p.frozen)
}

/// id の中と子孫のスレッドを、それぞれのいる cgroup のとおりに凍らせる・とかす
fn apply_freeze(id: u64) {
    for p in inside(id).filter(|p| p.state != State::Zombie) {
        let on = freezing(p.cgroup);
        proc::set_freezing(p, on);
    }
}

/// 中のプロセス (ゾンビでないスレッドがいる) があるか
fn populated(id: u64) -> bool {
    inside(id).any(|p| p.state != State::Zombie)
}

// ---- ファイルの知らせ (Linux の cgroup_file_notify と kernfs_notify) ----

const IN_MODIFY: u32 = 0x2;

/// 知らせのあるファイルの数の場所
fn ev_slot(f: u8) -> Option<usize> {
    match f {
        F_EVENTS => Some(0),
        F_PIDS_EVENTS => Some(1),
        F_PIDS_EVENTS_LOCAL => Some(2),
        F_MEM_EVENTS => Some(3),
        F_MEM_EVENTS_LOCAL => Some(4),
        F_SWAP_EVENTS => Some(5),
        _ => None,
    }
}

/// cgroup のファイルを poll で待つ人の印 (どの知らせでも起こす: 起きた人は poll_mask で見なおす)
static EV_CHAN: u8 = 0;

fn ev_key() -> usize {
    &raw const EV_CHAN as usize
}

/// id のファイル f が変わった: 数を増やして poll で待つ人を起こし、inotify にはそのファイルと cgroup のディレクトリ
/// (名前つき) に IN_MODIFY (Linux の kernfs_notify と kernfs_notify_workfn。Linux は 20 ms に 1 度にまとめることがある)
fn notify(id: u64, f: u8) {
    let Some(s) = ev_slot(f) else { return };
    let Some(g) = get(id).filter(|g| !g.dead) else { return };
    g.ev[s] += 1;
    proc::poll_wake(ev_key());
    if crate::inotify::active() {
        let file: InodeRef = Rc::new(CgInode::new(Node::File(id, f)));
        let dir: InodeRef = Rc::new(CgInode::new(Node::Dir(id)));
        crate::inotify::dir_event(&dir, FILES[f as usize].0, IN_MODIFY, 0);
        crate::inotify::self_event(&file, IN_MODIFY);
    }
}

/// c の cgroup.events を見なおし、populated か frozen が前に知らせたときから変わっていれば知らせる
fn events_check(c: u64) {
    if c == ROOT || get(c).is_none_or(|g| g.dead) {
        return;
    }
    let now = (populated(c), frozen(c));
    if let Some(g) = get(c)
        && g.ev_state != now
    {
        g.ev_state = now;
        notify(c, F_EVENTS);
    }
}

/// populated か frozen が変わったかもしれない (タスクが入った、出た、終わった、凍った、とけた): id と祖先の cgroup.events
/// (Linux の cgroup_update_populated と cgroup_update_frozen の cgroup_file_notify)。proc.rs の fork、exit、
/// freeze_while_frozen から (main.rs が register_cgroup_changed で置く)。根には cgroup.events がない
pub fn changed(id: u64) {
    let mut c = id;
    while c != 0 && c != ROOT {
        events_check(c);
        c = get(c).map_or(0, |g| g.parent);
    }
}

/// id と子孫と祖先 (cgroup.freeze に書いた: 子孫も凍る・とける)
fn changed_tree(id: u64) {
    for c in subtree(id).into_iter().skip(1) {
        events_check(c);
    }
    changed(id);
}

// ---- threaded のかたち (Linux の cgroup_is_threaded、cgroup_is_thread_root など) ----

/// threaded (Linux の cgroup_is_threaded: dom_cgrp が自分でない)
fn threaded(id: u64) -> bool {
    get(id).is_some_and(|g| g.dom != 0)
}

/// id の domain (Linux の dom_cgrp: threaded なら thread root、そうでなければ自分)
fn dom(id: u64) -> u64 {
    get(id).map_or(id, |g| if g.dom == 0 { id } else { g.dom })
}

/// id そのものに (ゾンビでない) タスクがいる (Linux の cgroup_has_tasks)
fn has_tasks(id: u64) -> bool {
    proc::in_cgroup(id).any(|p| p.state != State::Zombie && !p.kthread)
}

/// 中のものがいる domain の子 (threaded でない子) がある (Linux の nr_populated_domain_children)
fn populated_domain_kids(id: u64) -> bool {
    get(id).is_some_and(|g| g.kids.iter().any(|&k| !threaded(k) && populated(k)))
}

/// threaded の subtree の根 (Linux の cgroup_is_thread_root: domain threaded): threaded の子がいるか、タスクがいて
/// threaded の controller を子に渡している domain
fn thread_root(id: u64) -> bool {
    let Some(g) = get(id) else { return false };
    if g.dom != 0 {
        return false;
    }
    g.kids.iter().any(|&k| threaded(k)) || (g.subtree & THREADED != 0 && has_tasks(id))
}

/// タスクを持てる domain (Linux の cgroup_is_valid_domain): 自分が threaded でなく、祖先が threaded でも thread root
/// でもない (根は mixable なので thread root でもよい)。でなければ domain invalid
fn valid_domain(id: u64) -> bool {
    if threaded(id) {
        return false;
    }
    let mut c = get(id).map_or(0, |g| g.parent);
    while c != 0 && c != ROOT {
        if thread_root(c) || threaded(c) {
            return false;
        }
        c = get(c).map_or(0, |g| g.parent);
    }
    true
}

/// thread root になれる (Linux の cgroup_can_be_thread_root): 根 (mixable) か、threaded でなく、中のものがいる domain
/// の子がなく、domain の controller (io、memory) を子に渡していない
fn can_be_thread_root(id: u64) -> bool {
    id == ROOT || (!threaded(id) && !populated_domain_kids(id) && get(id).is_some_and(|g| g.subtree & !THREADED == 0))
}

/// 移す・CLONE_INTO_CGROUP の行き先 (Linux の cgroup_migrate_vet_dst): domain が domain invalid なら EOPNOTSUPP、
/// thread root になれるものと threaded はよい、そのほかで controller を子に渡しているところは EBUSY (no internal
/// process)
fn vet_dst(dst: u64) -> Result<(), i64> {
    if !valid_domain(dom(dst)) {
        return Err(-EOPNOTSUPP);
    }
    if can_be_thread_root(dst) || threaded(dst) {
        return Ok(());
    }
    if get(dst).is_some_and(|g| g.subtree != 0) {
        return Err(-EBUSY);
    }
    Ok(())
}

/// cgroup.type に threaded (Linux の cgroup_enable_threaded): 親の domain に入る。中にプロセスがいるか、domain の
/// controller を子に渡していれば EOPNOTSUPP、親の domain が domain invalid か thread root になれなければ EOPNOTSUPP。
/// threaded の子孫もいっしょに新しい domain へ。domain の controller (io、memory) の入れものは捨てる
fn enable_threaded(id: u64) -> Result<(), i64> {
    if threaded(id) {
        return Ok(());
    }
    if populated(id) || get(id).is_some_and(|g| g.subtree & !THREADED != 0) {
        return Err(-EOPNOTSUPP);
    }
    let d = dom(get(id).map_or(ROOT, |g| g.parent));
    if !valid_domain(d) || !can_be_thread_root(d) {
        return Err(-EOPNOTSUPP);
    }
    for c in subtree(id).into_iter().filter(|&c| c == id || threaded(c)) {
        if let Some(g) = get(c) {
            g.dom = d;
        }
    }
    io_destroy(id);
    mem_destroy(id);
    task_refresh();
    Ok(())
}

// ---- pids (Linux の kernel/cgroup/pids.c) ----

/// id にいるタスクを数える pids の入れもの (Linux の task_css(pids): id から上で pids を持つはじめのもの。なければ根)
fn eff(id: u64) -> u64 {
    let mut c = id;
    while c != ROOT {
        match get(c) {
            Some(g) if g.pids.is_some() => return c,
            Some(g) => c = g.parent,
            None => return ROOT,
        }
    }
    ROOT
}

/// e から根の手前までの pids の入れもの (Linux の parent_pids をたどるもの: 下から)
fn pids_chain(e: u64) -> Vec<u64> {
    let mut v = Vec::new();
    let mut c = e;
    while c != ROOT {
        let Some(g) = get(c) else { break };
        if g.pids.is_none() {
            break;
        }
        v.push(c);
        c = g.parent;
    }
    v
}

/// 消したが、まだ木に残っている cgroup (ゾンビがいるか、memory の入れものが残っている)。親の kids にはもういない
static DEAD: Bkl<Vec<u64>> = Bkl::new(Vec::new());
/// 使わなくなった memory の入れもの (mem_dying) がある cgroup
static DYING: Bkl<BTreeSet<u64>> = Bkl::new(BTreeSet::new());

/// q と子孫 (消したものもふくむ: ゾンビが残っていれば数える) のタスクの数 (pids.current)
fn count(q: u64) -> i64 {
    if V1_MASK.load(Ordering::Relaxed) & C_PIDS != 0 {
        return proc::live().filter(|p| proc::pids_counted(p) && descends(at(p, C_PIDS), q)).count() as i64;
    }
    let dead = DEAD.get().iter().filter(|&&d| descends(d, q));
    subtree(q).iter().chain(dead).map(|&c| proc::cgroup_pids(c)).sum()
}

fn pids_of(id: u64) -> Option<&'static mut Pids> {
    get(id).and_then(|g| g.pids.as_mut())
}

/// 上限に当たった (Linux の pids_event): forking は fork した (子の入る) ところの入れもの、over は上限をこえたところ
fn pids_event(forking: u64, over: u64) {
    if let Some(f) = pids_of(forking) {
        f.forkfail += 1;
        if f.forkfail == 1 {
            let path = if forking & V1 != 0 { crate::cgroup1::path_of(forking & !V1) } else { path_from(forking, ROOT) };
            crate::println!("cgroup: fork rejected by pids controller in {}", path);
        }
    }
    // v1 の木なら pids.events はここで fork にしくじった数だけ (Linux の pids_event: v2 でないとき)
    if forking & V1 != 0 {
        return;
    }
    // pids_localevents なら、fork した入れものの 2 つのファイル (どちらも forkfail を見せる) に知らせるだけ
    if PIDS_LOCAL.load(Ordering::Relaxed) {
        notify(forking, F_PIDS_EVENTS);
        notify(forking, F_PIDS_EVENTS_LOCAL);
        return;
    }
    if let Some(o) = pids_of(over) {
        o.local_max += 1;
    }
    notify(over, F_PIDS_EVENTS_LOCAL);
    for c in pids_chain(over) {
        if let Some(p) = pids_of(c) {
            p.ev_max += 1;
        }
        notify(c, F_PIDS_EVENTS);
    }
}

/// fork とスレッドを作る前 (Linux の pids_can_fork と pids_try_charge): 子の入る cgroup から上へ、1 つ足して
/// pids.max をこえるところがあれば EAGAIN。こえなかったところの peak は上げたまま (しくじっても戻さない)
pub fn can_fork(target: u64) -> Result<(), i64> {
    // pids を v1 の木へ移していれば、子は親と同じ v1 の cgroup に (CLONE_INTO_CGROUP は v2 だけ)
    let target = if V1_MASK.load(Ordering::Relaxed) & C_PIDS != 0 { at(proc::current(), C_PIDS) } else { target };
    let e = eff(target);
    for q in pids_chain(e) {
        let new = count(q) + 1;
        let Some(p) = pids_of(q) else { break };
        if new > p.max {
            pids_event(e, q);
            return Err(-EAGAIN);
        }
        p.peak = p.peak.max(new);
    }
    Ok(())
}

/// タスクを移す前の peak (Linux の pids_can_attach): srcs は移るタスクのもとの入れもの (1 つずつ)、dst は行き先の
/// 入れもの。どのタスクも入れものが変わらなければなにもしない (Linux は pids の can_attach を呼ばない)。そうでなければ
/// 1 つずつ行き先から上に足し、もとから上を引く (共通の祖先は 1 つ多い時がある)
fn migrate_peaks(srcs: &[u64], dst: u64) {
    if srcs.iter().all(|&s| s == dst) {
        return;
    }
    let mut cur: Vec<(u64, i64)> = pids_chain(dst).into_iter().map(|q| (q, count(q))).collect();
    for &s in srcs {
        let old = pids_chain(s);
        for (q, c) in cur.iter_mut() {
            *c += 1;
            if let Some(p) = pids_of(*q) {
                p.peak = p.peak.max(*c);
            }
            if old.contains(q) {
                *c -= 1;
            }
        }
    }
}

/// id に pids の入れものを作る (親が +pids した・+pids したところに mkdir した。Linux の css_create と、中のタスクを
/// 移す cgroup_update_dfl_csses)。ファイルの持ち主は作った人
fn pids_create(id: u64) {
    let Some(g) = get(id) else { return };
    if g.pids.is_some() {
        return;
    }
    let parent = g.parent;
    let n = count(id);
    // 中のタスクは親の入れものから移る: 親から上は共通の祖先 (1 つ足してから引く)
    if n > 0 {
        for q in pids_chain(eff(parent)) {
            let c = count(q);
            if let Some(p) = pids_of(q) {
                p.peak = p.peak.max(c + 1);
            }
        }
    }
    let c = crate::cred::current();
    let g = get(id).unwrap();
    for f in F_PIDS_MAX..=F_PIDS_EVENTS_LOCAL {
        g.files[f as usize] = attr(S_IFREG | FILES[f as usize].1, c.fsuid, c.fsgid);
    }
    g.pids = Some(Pids { peak: n, ..NEW_PIDS });
}

/// id の pids の入れものを捨てる (親が -pids した。中のタスクは親の入れものへ)
fn pids_destroy(id: u64) {
    let Some(g) = get(id) else { return };
    if g.pids.is_none() {
        return;
    }
    let parent = g.parent;
    migrate_peaks(&alloc::vec![id; count(id) as usize], eff(parent));
    get(id).unwrap().pids = None;
}

// ---- cpu (Linux の kernel/sched の CGROUP_SCHED: FAIR_GROUP_SCHED と CFS_BANDWIDTH) ----

/// cpu.max の上限の上限 (Linux の MAX_BW: 2^44 - 1 µs)
const MAX_BW_US: u64 = (1 << 44) - 1;
/// 上限のあるところが 1 度に借りる時間 (ns。Linux の sched_cfs_bandwidth_slice: 5 ms)
const BW_SLICE: i64 = 5_000_000;

/// cpu の入れもの (Linux の task_group の shares と idle と cfs_bandwidth。cfs_rq の runtime_remaining は CPU ごとでなく
/// 1 つ: local)
#[derive(Clone, Copy)]
struct CpuCg {
    /// sched.rs の組
    g: sched::Gid,
    /// 重み (Linux の scale_load_down(tg->shares): cpu.weight の 100 が 1024)
    shares: u64,
    /// cpu.idle
    idle: bool,
    /// cpu.max (ns。None は max) と期間 (ns)、cpu.max.burst (ns)
    quota: Option<u64>,
    period: u64,
    burst: u64,
    /// この期間にのこっている時間 (Linux の cfs_b->runtime) と、期間のはじめの値 (runtime_snap)、借りた時間の
    /// のこり (cfs_rq->runtime_remaining: 使いすぎると負)
    runtime: i64,
    snap: i64,
    local: i64,
    /// 期間のタイマが動いている (Linux の period_active) と、その終わり (起動からの ns)
    active: bool,
    period_end: u64,
    /// この期間に借りなかった (Linux の cfs_b->idle: 2 つ続けて借りなければタイマを止める)
    unused: bool,
    /// 止めた時刻 (止めているあいだ)
    throttled_at: Option<u64>,
    /// cpu.stat: nr_periods、nr_throttled、throttled_usec (ns)、nr_bursts、burst_usec (ns)
    nr_periods: u64,
    nr_throttled: u64,
    throttled_ns: u64,
    nr_burst: u64,
    burst_ns: u64,
    /// cpu.stat.local の throttled_usec (ns): 自分か祖先の上限で、中の走れるものが止められていた時間と、その始まり
    self_ns: u64,
    self_at: Option<u64>,
}

impl CpuCg {
    /// (止められている, cpu.max がある): cpu_flags がみなで合わせる
    fn flags(&self) -> (bool, bool) {
        (self.throttled_at.is_some(), self.quota.is_some() || self.active)
    }
}

const NEW_CPU: CpuCg = CpuCg {
    g: sched::ROOT,
    shares: 1024,
    idle: false,
    quota: None,
    period: 100_000_000,
    burst: 0,
    runtime: 0,
    snap: 0,
    local: 1,
    active: false,
    period_end: 0,
    unused: false,
    throttled_at: None,
    nr_periods: 0,
    nr_throttled: 0,
    throttled_ns: 0,
    nr_burst: 0,
    burst_ns: 0,
    self_ns: 0,
    self_at: None,
};

fn cpu_of(id: u64) -> Option<&'static mut CpuCg> {
    get(id).and_then(|g| g.cpu.as_mut())
}

/// id にいるタスクの cpu の入れもの (id から上で cpu を持つはじめのもの。なければ根)
fn eff_cpu(id: u64) -> u64 {
    let mut c = id;
    while c != ROOT {
        match get(c) {
            Some(g) if g.cpu.is_some() => return c,
            Some(g) => c = g.parent,
            None => return ROOT,
        }
    }
    ROOT
}

/// e から根の手前までの cpu の入れもの (下から。入れものは根からつながっている)
fn cpu_chain(e: u64) -> Vec<u64> {
    let mut v = Vec::new();
    let mut c = e;
    while c != ROOT {
        let Some(g) = get(c) else { break };
        if g.cpu.is_none() {
            break;
        }
        v.push(c);
        c = g.parent;
    }
    v
}

/// p が、自分か祖先の cpu.max (v1 は cpu.cfs_quota_us) で止められている (proc.rs の pick が見る)
pub fn cpu_throttled_task(p: &proc::Proc) -> bool {
    cpu_throttled(at(p, C_CPU))
}

/// id のタスクが、自分か祖先の cpu.max で止められている
fn cpu_throttled(id: u64) -> bool {
    cpu_chain(eff_cpu(id)).iter().any(|&c| cpu_of(c).is_some_and(|x| x.throttled_at.is_some()))
}

/// proc.rs と tick に見せる印をなおす
fn cpu_flags() {
    let (mut thr, mut bw) = (false, false);
    for c in tree().values().chain(V1MAP.get().values()).filter_map(|g| g.cpu.as_ref()) {
        let (t, b) = c.flags();
        thr |= t;
        bw |= b;
    }
    THROTTLED.store(thr, Ordering::Relaxed);
    proc::CPU_MAX.store(bw, Ordering::Relaxed);
}

/// どこかが cpu.max で止められている
static THROTTLED: AtomicBool = AtomicBool::new(false);

/// id に cpu の入れものを作る (親が +cpu した・+cpu したところに mkdir した)。ファイルの持ち主は作った人
fn cpu_create(id: u64) {
    let Some(g) = get(id) else { return };
    if g.cpu.is_some() {
        return;
    }
    let c = crate::cred::current();
    for f in F_CPU_WEIGHT..=F_CPU_BURST {
        g.files[f as usize] = attr(S_IFREG | FILES[f as usize].1, c.fsuid, c.fsgid);
    }
    g.cpu = Some(CpuCg { g: sched::group_new(cpu_of(eff_cpu(g.parent)).map_or(sched::ROOT, |c| c.g), 1024), ..NEW_CPU });
    // もう中にいるタスクも
    under(id, C_CPU).for_each(proc::regroup);
}

/// id の cpu の入れものを捨てる (親が -cpu した。中のタスクは親の入れものへ)
fn cpu_destroy(id: u64) {
    let Some(g) = get(id) else { return };
    if let Some(c) = g.cpu.take() {
        cpu_gone(id, c);
        proc::kick_runnable();
    }
}

/// id の木から外した入れもの c の組を捨てる (中のものは、上の入れものの組へ)
fn cpu_gone(id: u64, c: CpuCg) {
    under(id, C_CPU).for_each(proc::regroup);
    sched::group_free(c.g);
    if c.flags() != (false, false) {
        cpu_flags();
    }
}

/// そのタスクの入る組 (proc::regroup が見る)
pub fn cpu_group(p: &proc::Proc) -> sched::Gid {
    cpu_of(eff_cpu(at(p, C_CPU))).map_or(sched::ROOT, |c| c.g)
}

/// p が ns 使った (proc.rs の spend): cpu.max のある入れもの (祖先も) につける
pub fn cpu_spend(p: &proc::Proc, ns: u64) {
    let now = crate::timer::uptime_ns();
    let mut c = eff_cpu(at(p, C_CPU));
    while c != ROOT {
        let Some(g) = get(c) else { break };
        let up = g.parent;
        if g.cpu.is_none() {
            break;
        }
        charge(c, ns, now);
        c = up;
    }
}

/// 期間ごとに quota を足す (Linux の __refill_cfs_bandwidth_runtime): 前の期間に quota より多く使っていれば burst に
/// 数え、のこりは quota + burst まで
fn refill(c: &mut CpuCg) {
    let Some(q) = c.quota else { return };
    c.runtime += q as i64;
    let used = c.snap - c.runtime;
    if used > 0 {
        c.burst_ns += used as u64;
        c.nr_burst += 1;
    }
    c.runtime = c.runtime.min((q + c.burst) as i64);
    c.snap = c.runtime;
}

/// 走った ns をつける (Linux の account_cfs_rq_runtime と __assign_cfs_rq_runtime): 借りた時間がなくなれば、5 ms と
/// 足りない分を借りる。借りられなければ止める
fn charge(id: u64, ns: u64, now: u64) {
    let Some(c) = cpu_of(id) else { return };
    if c.quota.is_none() {
        return;
    }
    c.local -= ns as i64;
    if c.local > 0 || c.throttled_at.is_some() {
        return;
    }
    if !c.active {
        c.active = true;
        c.period_end = now + c.period;
    }
    if c.runtime > 0 {
        let amount = (BW_SLICE - c.local).min(c.runtime);
        c.runtime -= amount;
        c.local += amount;
        c.unused = false;
    }
    if c.local <= 0 {
        throttle(id, now);
    }
}

/// id の上限で止める (Linux の throttle_cfs_rq): その子孫のタスクは pick で選ばれない。いま走っているものはゆずらせる
fn throttle(id: u64, now: u64) {
    if let Some(c) = cpu_of(id) {
        c.throttled_at = Some(now);
        sched::group_stop(c.g, true);
    }
    for x in subtree(id) {
        if cpu_of(x).is_some() && runnable_in(x) {
            cpu_of(x).unwrap().self_at.get_or_insert(now);
        }
    }
    cpu_flags();
    proc::resched_running(cpu_throttled_task);
}

/// x と子孫に走れるタスクがいる (Linux の cfs_rq の nr_queued)
fn runnable_in(x: u64) -> bool {
    under(x, C_CPU).any(|p| matches!(p.state, State::Running | State::Runnable) && descends(at(p, C_CPU), x))
}

/// 止めていたものをとく (Linux の unthrottle_cfs_rq): 止めていた時間を throttled_usec に、子孫の cpu.stat.local にも
fn unthrottle(id: u64, now: u64) {
    if let Some(c) = cpu_of(id)
        && let Some(at) = c.throttled_at.take()
    {
        c.throttled_ns += now.saturating_sub(at);
        sched::group_stop(c.g, false);
    }
    for x in subtree(id) {
        if cpu_of(x).is_some_and(|c| c.self_at.is_some()) && !cpu_throttled(x) {
            let c = cpu_of(x).unwrap();
            c.self_ns += now.saturating_sub(c.self_at.take().unwrap_or(now));
        }
    }
    cpu_flags();
    proc::kick_runnable();
}

/// tick ごと (cpu0。main.rs が timer::every で置く): 期間の終わった入れものに quota を足す (Linux の
/// do_sched_cfs_period_timer)。2 つの期間続けて借りなければタイマを止め、止めていたものは足りればとく
pub fn cpu_period_tick() {
    if !proc::CPU_MAX.load(Ordering::Relaxed) {
        return;
    }
    let now = crate::timer::uptime_ns();
    let ids: Vec<u64> = tree().iter().chain(V1MAP.get().iter()).filter(|(_, g)| g.cpu.is_some_and(|c| c.active)).map(|(&id, _)| id).collect();
    for id in ids {
        let Some(c) = cpu_of(id) else { continue };
        if now < c.period_end {
            continue;
        }
        if c.quota.is_none() {
            c.active = false;
            continue;
        }
        let over = (now - c.period_end) / c.period + 1;
        c.period_end += over * c.period;
        let throttled = c.throttled_at.is_some();
        c.nr_periods += over;
        refill(c);
        if !throttled {
            if c.unused {
                c.active = false;
            } else {
                c.unused = true;
            }
            continue;
        }
        c.nr_throttled += over;
        // 止めていたものに、足りない分 + 1 ns をわたす (Linux の distribute_cfs_runtime)
        if c.runtime > 0 {
            let amount = (1 - c.local).min(c.runtime);
            c.runtime -= amount;
            c.local += amount;
        }
        c.unused = false;
        if c.local > 0 {
            unthrottle(id, now);
        }
    }
    cpu_flags();
}

/// cpu.max と cpu.max.burst に書く (Linux の tg_set_bandwidth。µs): 1 ms より短いものと、1 秒より長い期間と、
/// MAX_BW をこえるもの、quota より大きい burst は EINVAL。書くと quota を足しなおし、止めていたものはとく
fn set_bandwidth(id: u64, period_us: u64, quota_us: Option<u64>, burst_us: u64) -> Result<(), i64> {
    let max_usec = u64::MAX / 1000;
    if period_us > max_usec || quota_us.is_some_and(|q| q > max_usec) || burst_us > max_usec {
        return Err(crate::why::inval());
    }
    if quota_us.is_some_and(|q| q < 1000) || !(1000..=1_000_000).contains(&period_us) {
        return Err(crate::why::inval());
    }
    if let Some(q) = quota_us
        && (q > MAX_BW_US || burst_us > q || burst_us + q > MAX_BW_US)
    {
        return Err(crate::why::inval());
    }
    if id & V1 != 0 && !v1_schedulable(id, period_us, quota_us) {
        return Err(crate::why::inval());
    }
    let now = crate::timer::uptime_ns();
    let c = cpu_of(id).ok_or(-ENODEV)?;
    c.period = period_us * 1000;
    c.quota = quota_us.map(|q| q * 1000);
    c.burst = burst_us * 1000;
    refill(c);
    if c.quota.is_some() && !c.active {
        c.active = true;
        c.period_end = now + c.period;
    }
    c.local = 1;
    if c.throttled_at.is_some() {
        unthrottle(id, now);
    }
    cpu_flags();
    Ok(())
}

/// Linux の sched_weight_to_cgroup と sched_weight_from_cgroup (近いほうへまるめる)
fn weight_to_cgroup(shares: u64) -> u64 {
    ((shares * 100 + 512) / 1024).clamp(1, 10000)
}

/// cpu.weight.nice (Linux の cpu_weight_nice_read_s64: 重みにいちばん近い nice。同じだけ近ければ小さい nice)
fn nice_of(shares: u64) -> i64 {
    let mut last = u64::MAX;
    let mut prio = 0;
    while prio < 40 {
        let d = (proc::NICE_WEIGHT[prio] as u64).abs_diff(shares);
        if d >= last {
            break;
        }
        last = d;
        prio += 1;
    }
    prio as i64 - 21
}

/// 重みを変える (Linux の sched_group_set_shares_locked: idle なら EINVAL、2 から 262144 まで)
fn set_shares(id: u64, shares: u64) -> Result<(), i64> {
    let c = cpu_of(id).ok_or(-ENODEV)?;
    if c.idle {
        return Err(crate::why::inval());
    }
    c.shares = shares.clamp(2, 1 << 18);
    sched::group_weight(c.g, c.shares as u32);
    Ok(())
}

/// Linux の kstrtoull (base 0。'+' はよく、'-' は EINVAL。終わりの改行 1 つはよい): まちがいは EINVAL、あふれは ERANGE
pub fn kstrtoull(s: &str) -> Result<u64, i64> {
    let s = s.strip_suffix('\n').unwrap_or(s);
    let s = s.strip_prefix('+').unwrap_or(s);
    let (radix, d) = if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        (16, h)
    } else if s.len() > 1 && s.starts_with('0') {
        (8, &s[1..])
    } else {
        (10, s)
    };
    if d.is_empty() || !d.chars().all(|c| c.is_digit(radix)) {
        return Err(crate::why::inval());
    }
    u64::from_str_radix(d, radix).map_err(|_| -ERANGE)
}

/// Linux の vsscanf の %llu: 前の空白をとばし、数字が続くところまで (なければ None。あふれはまわる)
fn scan_u64(s: &str) -> Option<u64> {
    let s = s.trim_start();
    let n = s.bytes().take_while(|b| b.is_ascii_digit()).count();
    if n == 0 {
        return None;
    }
    Some(s.bytes().take(n).fold(0u64, |v, b| v.wrapping_mul(10).wrapping_add((b - b'0') as u64)))
}

/// cpu.max に書く (Linux の cpu_period_quota_parse: sscanf の "%20s %llu"。はじめの言葉が数か "max"、なければ
/// EINVAL。期間が読めなければ前のまま)
fn cpu_max_write(id: u64, text: &str) -> Result<(), i64> {
    let c = *cpu_of(id).ok_or(-ENODEV)?;
    let s = text.trim_start();
    let end = s.char_indices().find(|(_, ch)| ch.is_whitespace()).map_or(s.len(), |(i, _)| i);
    let end = s.char_indices().nth(20).map_or(end, |(i, _)| end.min(i));
    let (tok, rest) = s.split_at(end);
    if tok.is_empty() {
        return Err(crate::why::inval());
    }
    let period = scan_u64(rest).unwrap_or(c.period / 1000);
    let quota = match scan_u64(tok) {
        Some(q) => Some(q),
        None if tok == "max" => None,
        None => return Err(crate::why::inval()),
    };
    set_bandwidth(id, period, quota, c.burst / 1000)
}

// ---- io (Linux の block/blk-cgroup.c と blk-throttle.c: BLK_CGROUP と BLK_DEV_THROTTLING。数と上限は blkcg.rs) ----

/// id にいるタスクが数える io の入れもの (blkcg.rs の番号): domain から上で io を持つはじめのもの (なければ 0: 根。
/// Linux の task_css(io))
fn eff_io(id: u64) -> u16 {
    let mut c = dom(id);
    while c != ROOT {
        match get(c) {
            Some(g) if g.io != 0 => return g.io,
            Some(g) => c = g.parent,
            None => return 0,
        }
    }
    0
}

/// blkcg.rs の of_cgroup (clone3 の CLONE_INTO_CGROUP: 子の入れもの)
pub fn io_of(id: u64) -> u16 {
    // io を v1 の木へ移していれば、子は親と同じ v1 の cgroup に
    if V1_MASK.load(Ordering::Relaxed) & C_IO != 0 {
        return proc::current().iocg;
    }
    eff_io(id)
}

/// id に io の入れものを作る (親が +io した・+io したところに mkdir した)。親の入れものの下に。ファイルの持ち主は
/// 作った人
fn io_create(id: u64) {
    let Some(g) = get(id) else { return };
    if g.io != 0 {
        return;
    }
    let up = get(g.parent).map_or(0, |p| p.io);
    let Some(s) = crate::blkcg::create(up, id & V1 != 0) else {
        crate::println!("cgroup: no room for another io cgroup ({})", path_from(id, ROOT));
        return;
    };
    let c = crate::cred::current();
    let g = get(id).unwrap();
    for f in [F_IO_STAT, F_IO_MAX, F_IO_LATENCY, F_IO_WEIGHT, F_IO_PRIO] {
        g.files[f as usize] = attr(S_IFREG | FILES[f as usize].1, c.fsuid, c.fsgid);
    }
    g.io = s;
    g.io_conf = NEW_IO;
}

/// id の io の入れものを捨てる (-io、rmdir、threaded にした)
fn io_destroy(id: u64) {
    if let Some(g) = get(id) {
        crate::blkcg::release(core::mem::take(&mut g.io));
    }
}

/// 子の io.stat (Linux の blkcg_print_one_stat): 読み書きした (か io.max などを書いた) ディスクの "MAJ:MIN " と、数が
/// あればその数 (子孫のものもふくむ。捨てたものも)。iocost が enable なら cost.usage も (Linux の ioc_pd_stat)
fn io_stat_text(s: u16) -> String {
    let mut t = String::new();
    for (k, (ma, mi)) in crate::block::io_disks() {
        let Some(c) = crate::blkcg::stat(s, k) else { continue };
        t += &format!("{}:{} ", ma, mi);
        if c.iter().any(|&v| v != 0) {
            t += &format!("rbytes={} wbytes={} rios={} wios={} dbytes={} dios={}", c[0], c[1], c[2], c[3], c[4], c[5]);
        }
        if k == 0 && IOC.get().is_some_and(|i| i.enabled) {
            t += &format!(" cost.usage={}", crate::blkcg::cost_us(s));
        }
        t.push('\n');
    }
    t
}

/// 根の io.stat: ディスクの数と、iocost が enable なら cost.vrate (いつも 100%) と cost.usage (子孫の和)
fn io_root_stat_text() -> String {
    let mut t = crate::block::cgroup_io_stat();
    // root のあるディスクが、はじめの行
    if let Some(at) = t.find('\n').filter(|_| IOC.get().is_some_and(|i| i.enabled)) {
        t.insert_str(at, &format!(" cost.vrate=100.00 cost.usage={}", crate::blkcg::cost_us(0)));
    }
    t
}

/// io.max (Linux の tg_prfill_limit): どれかを決めたディスクだけ、"MAJ:MIN rbps=.. wbps=.. riops=.. wiops=.."
fn io_max_text(s: u16) -> String {
    use crate::blkcg::{BPS_MAX, IOPS_MAX};
    let v = |x: u64, max: u64| if x >= max { String::from("max") } else { format!("{}", x) };
    let mut t = String::new();
    for (k, (ma, mi)) in crate::block::io_disks() {
        let l = crate::blkcg::limits(s, k);
        if l != [BPS_MAX, BPS_MAX, IOPS_MAX, IOPS_MAX] {
            t += &format!("{}:{} rbps={} wbps={} riops={} wiops={}\n", ma, mi, v(l[0], BPS_MAX), v(l[1], BPS_MAX), v(l[2], IOPS_MAX), v(l[3], IOPS_MAX));
        }
    }
    t
}

/// sscanf の %u / %llu: 前の空白を飛ばし、数字がつづくところまで (あふれは回る)。数字がなければ None
fn scan_unsigned(t: &str) -> Option<(u64, &str)> {
    let t = t.trim_start();
    let n = t.bytes().take_while(u8::is_ascii_digit).count();
    let v = t.as_bytes()[..n].iter().fold(0u64, |a, &d| a.wrapping_mul(10).wrapping_add((d - b'0') as u64));
    (n > 0).then(|| (v, &t[n..]))
}

/// Linux の isspace (空白、\t、\n、\v、\f、\r)
fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\x0b' | '\x0c' | '\r')
}

/// 書くディスク (Linux の blkg_conf_open_bdev: sscanf "%u:%u%n" のあとは空白。ディスクでない番号 (区画もふくむ) は
/// ENODEV)。io_disks の番号と、空白を飛ばしたのこりを返す
fn io_bdev(text: &str) -> Result<(u8, &str), i64> {
    let (ma, rest) = scan_unsigned(text).ok_or(-EINVAL)?;
    let (mi, rest) = scan_unsigned(rest.strip_prefix(':').ok_or(-EINVAL)?).ok_or(-EINVAL)?;
    if !rest.starts_with(is_space) {
        return Err(-EINVAL);
    }
    let disk = crate::block::io_disks().into_iter().find(|&(_, (a, b))| (a as u64, b as u64) == (ma, mi)).ok_or(-ENODEV)?.0;
    Ok((disk, rest.trim_start_matches(is_space)))
}

/// io_bdev で、root のあるディスクだけ (iocost と io.latency は、そのディスクのものしか持たない)
fn io_root_bdev(text: &str) -> Result<&str, i64> {
    let (disk, rest) = io_bdev(text)?;
    if disk == 0 { Ok(rest) } else { Err(-EOPNOTSUPP) }
}

/// 上限を書くディスク (io_bdev)。合えば上限を決めはじめる (Linux の blk_throtl_init)
fn io_dev(text: &str) -> Result<(u8, &str), i64> {
    let r = io_bdev(text)?;
    crate::blkcg::activate();
    Ok(r)
}

/// io.max に書く (Linux の tg_set_limit): "MAJ:MIN" と空白のあとに key=val (rbps、wbps、riops、wiops。val は数か max)。
/// 書かないものはそのまま。ディスクでない番号 (区画もふくむ) は ENODEV、0 は ERANGE、ほかのまちがいは EINVAL (どれか
/// まちがえば何も変えない)。ディスクが合えば、上限を変えなくても入れものに行ができる (Linux の blkg_conf_prep)
fn io_max_write(id: u64, text: &str) -> Result<(), i64> {
    use crate::blkcg::{RBPS, RIOPS, WBPS, WIOPS};
    let s = get(id).filter(|g| !g.dead && g.io != 0).ok_or(-ENODEV)?.io;
    let (disk, rest) = io_dev(text)?;
    crate::blkcg::configure(s, disk, None);
    let mut v = crate::blkcg::limits(s, disk);
    for tok in rest.split_ascii_whitespace() {
        let (key, val) = tok.split_once('=').ok_or(-EINVAL)?;
        let n = match scan_unsigned(val) {
            Some((n, _)) => n,
            None if val == "max" => u64::MAX,
            None => return Err(-EINVAL),
        };
        if n == 0 {
            return Err(-ERANGE);
        }
        match key {
            "rbps" => v[RBPS] = n,
            "wbps" => v[WBPS] = n,
            "riops" => v[RIOPS] = n.min(crate::blkcg::IOPS_MAX),
            "wiops" => v[WIOPS] = n.min(crate::blkcg::IOPS_MAX),
            _ => return Err(-EINVAL),
        }
    }
    crate::blkcg::configure(s, disk, Some(v));
    Ok(())
}

/// io を持つ生きた cgroup の、io の入れものの番号ときまり
fn io_conf_of(id: u64) -> Result<(u16, &'static mut IoConf), i64> {
    let g = get(id).filter(|g| !g.dead && g.io != 0).ok_or(-ENODEV)?;
    Ok((g.io, &mut g.io_conf))
}

/// io.weight (Linux の ioc_weight_show): 既定と、重みを決めたディスク
fn io_weight_text(c: &IoConf) -> String {
    let mut t = format!("default {}\n", c.dfl);
    if let Some((ma, mi)) = crate::block::disk_dev().filter(|_| c.weight != 0) {
        t += &format!("{}:{} {}\n", ma, mi, c.weight);
    }
    t
}

/// io.weight に書く (Linux の ioc_weight_write): ":" がなければ既定 (sscanf "default %u" か "%u": 1..10000)。あれば
/// "MAJ:MIN" のあとに重みか "default" (ディスクの重みを消す)。ディスクのものは、そのディスクの iocost ができる
/// (io.cost.qos か io.cost.model を書く) まで EOPNOTSUPP。できていれば、重みがまちがっていても入れものに行ができる
/// (blkg_conf_prep)
fn io_weight_write(id: u64, text: &str) -> Result<(), i64> {
    let (s, c) = io_conf_of(id)?;
    let weight = |t: &str| match scan_unsigned(t) {
        Some((v, _)) if (1..=10000).contains(&(v as u32)) => Ok(v as u32 as u16),
        _ => Err(crate::why::inval()),
    };
    if !text.contains(':') {
        let t = text.strip_prefix("default").filter(|t| scan_unsigned(t).is_some()).unwrap_or(text);
        c.dfl = weight(t)?;
        return Ok(());
    }
    let body = io_root_bdev(text)?;
    if IOC.get().is_none() {
        return Err(-EOPNOTSUPP);
    }
    crate::blkcg::configure(s, 0, None);
    c.weight = if body.starts_with("default") { 0 } else { weight(body)? };
    Ok(())
}

/// io.latency (Linux の iolatency_prfill_limit): target を決めたディスク (µs)
fn io_latency_text(c: &IoConf) -> String {
    match crate::block::disk_dev().filter(|_| c.lat_ns != 0) {
        Some((ma, mi)) => format!("{}:{} target={}\n", ma, mi, c.lat_ns / 1000),
        None => String::new(),
    }
}

/// io.latency に書く (Linux の iolatency_set_limit): "MAJ:MIN" のあとを " " で切り、どれも sscanf "%15[^=]=%20s" で
/// target=µs か target=max (0 も max も消す)。ほかは EINVAL。ディスクが合えば、まちがっていても入れものに行ができる
fn io_latency_write(id: u64, text: &str) -> Result<(), i64> {
    let (s, c) = io_conf_of(id)?;
    let body = io_root_bdev(text)?;
    crate::blkcg::configure(s, 0, None);
    let mut ns = 0;
    for tok in body.split(' ') {
        let (key, val) = tok.split_once('=').ok_or(-EINVAL)?;
        // %20s: 空白を飛ばし、空白までを 20 バイトまで (=のあとに何もなければ合わない)
        let v = val.trim_start_matches(is_space).as_bytes();
        let v = &v[..v.iter().take_while(|&&b| !is_space(b as char)).count().min(20)];
        if key != "target" || val.is_empty() {
            return Err(crate::why::inval());
        }
        ns = if v == b"max" {
            0
        } else {
            let d = v.iter().take_while(|b| b.is_ascii_digit()).count();
            if d == 0 {
                return Err(crate::why::inval());
            }
            v[..d].iter().fold(0u64, |a, &b| a.wrapping_mul(10).wrapping_add((b - b'0') as u64)).wrapping_mul(1000)
        };
    }
    c.lat_ns = ns;
    Ok(())
}

/// io.prio.class に書く (Linux の ioprio_set_prio_policy: sysfs_match_string。終わりの改行 1 つはよい)
fn io_prio_write(c: &mut IoConf, text: &str) -> Result<(), i64> {
    let t = text.split('\0').next().unwrap_or("");
    let t = t.strip_suffix('\n').unwrap_or(t);
    c.prio = PRIO_CLASS.iter().position(|&n| n == t).ok_or_else(crate::why::inval)? as u8;
    Ok(())
}

/// iocost の既定 (Linux の autop: virtio-blk は回るディスク (AUTOP_HDD)、SD は AUTOP_SSD_DFL)。qos と lcoefs
fn autop() -> ([u32; 6], [u64; 7]) {
    if crate::block::rotational() {
        ([0, 250_000, 0, 250_000, VRATE_MIN_PPM as u32, VRATE_MAX_PPM as u32], [174_019_176, 41_708, 370, 178_075_866, 42_705, 378, 0])
    } else {
        ([0, 25_000, 0, 25_000, VRATE_MIN_PPM as u32, VRATE_MAX_PPM as u32], [488_636_629, 8_932, 8_518, 427_891_549, 28_755, 21_940, 0])
    }
}

/// ディスクの iocost (なければ作る: Linux の blk_iocost_init。はじめは enable=0 で autop のもの)
fn ioc() -> &'static mut Ioc {
    IOC.get().get_or_insert_with(|| {
        let (qos, lcoefs) = autop();
        Ioc { enabled: false, user_qos: false, qos, user_model: false, lcoefs }
    })
}

/// きまりを変えたあと (Linux の ioc_refresh_params): user でないものを autop に、blkcg.rs の数え方をなおす
fn ioc_refresh(i: &mut Ioc) {
    let (qos, lcoefs) = autop();
    if !i.user_qos {
        i.qos = qos;
    }
    if !i.user_model {
        i.lcoefs = lcoefs;
    }
    crate::blkcg::set_cost(i.enabled, &i.lcoefs);
}

/// lib/parser.c の match_token の "%u" と match_u64: simple_strtoul の base 0 (0x は 16、0 は 8 進) でぜんぶ数でないと
/// 合わない (None)。合っても u64 をこえれば Some(Err) (kstrtoull の ERANGE: 書いたものは EINVAL)
fn match_u(t: &str) -> Option<Result<u64, i64>> {
    let b = t.as_bytes();
    let (base, start) = match b {
        [b'0', x, h, ..] if x.eq_ignore_ascii_case(&b'x') && h.is_ascii_hexdigit() => (16, 2),
        [b'0', ..] => (8, 0),
        _ => (10, 0),
    };
    let digits = &b[start..];
    if digits.is_empty() || !digits.iter().all(|&d| (d as char).to_digit(base).is_some()) {
        return None;
    }
    let mut v: u64 = 0;
    for &d in digits {
        match v.checked_mul(base as u64).and_then(|v| v.checked_add((d as char).to_digit(base).unwrap() as u64)) {
            Some(n) => v = n,
            None => return Some(Err(crate::why::inval())),
        }
    }
    Some(Ok(v))
}

/// lib/parser.c の match_token の "%s" のあとの、match_strlcpy で 32 バイトのバッファに入るもの (でなければ EINVAL)
fn match_s32(t: &str) -> Result<&str, i64> {
    if t.len() >= 32 { Err(crate::why::inval()) } else { Ok(t) }
}

/// sscanf の %lld (空白を飛ばし、- があってもよい)。数がなければ None
fn scan_signed(t: &str) -> Option<(i64, &str)> {
    let t = t.trim_start_matches(is_space);
    let (neg, u) = match t.strip_prefix('-') {
        Some(u) => (true, u),
        None => (false, t),
    };
    let (v, rest) = scan_unsigned(u).filter(|_| u.starts_with(|c: char| c.is_ascii_digit()))?;
    Some((if neg { (v as i64).wrapping_neg() } else { v as i64 }, rest))
}

/// Linux の cgroup_parse_float (dec_shift 2): sscanf "%lld.%n%lld%n" で、小数は 2 けたに (多ければ近いほうへ丸める)
fn parse_float2(t: &str) -> Option<i64> {
    let (whole, rest) = scan_signed(t)?;
    let (mut frac, mut flen) = (0i64, 0usize);
    if let Some(r) = rest.strip_prefix('.')
        && let Some((f, r2)) = scan_signed(r)
    {
        (frac, flen) = (f, r.len() - r2.len());
    }
    if frac < 0 {
        return None;
    }
    let pow10 = |n: usize| (0..n).fold(1u64, |a, _| a.wrapping_mul(10));
    let frac = if flen < 2 { frac.wrapping_mul(pow10(2 - flen) as i64) } else { ((frac as u64).wrapping_add(pow10(flen - 2) / 2) / pow10(flen - 2)) as i64 };
    Some(whole.wrapping_mul(100).wrapping_add(frac))
}

/// io.cost.qos (Linux の ioc_qos_prfill)
fn io_cost_qos_text() -> String {
    let (Some(i), Some((ma, mi))) = (*IOC.get(), crate::block::disk_dev()) else { return String::new() };
    let q = i.qos;
    let pct = |v: u32| format!("{}.{:02}", v / 10000, v % 10000 / 100);
    format!(
        "{}:{} enable={} ctrl={} rpct={} rlat={} wpct={} wlat={} min={} max={}\n",
        ma,
        mi,
        i.enabled as u8,
        if i.user_qos { "user" } else { "auto" },
        pct(q[0]),
        q[1],
        pct(q[2]),
        q[3],
        pct(q[QOS_MIN]),
        pct(q[QOS_MAX])
    )
}

/// io.cost.qos に書く (Linux の ioc_qos_write): "MAJ:MIN" で iocost ができ (のこりがまちがっていても)、のこりを空白で
/// 切って enable=N、ctrl=auto|user、rpct=、wpct= (0..100 の小数)、rlat=、wlat= (µs)、min=、max= (小数。1..10000 に
/// 寄せる)。どれか値を書けば ctrl=user (書いた順に)。auto は autop にもどす。まちがいと min > max は EINVAL (何も
/// 変えない)
fn io_cost_qos_write(text: &str) -> Result<(), i64> {
    let body = io_root_bdev(text)?;
    let i = ioc();
    let (mut qos, mut enable, mut user) = (i.qos, i.enabled, i.user_qos);
    for p in body.split([' ', '\t', '\n']).filter(|p| !p.is_empty()) {
        if let Some(v) = p.strip_prefix("enable=").and_then(match_u) {
            enable = v? != 0;
            continue;
        }
        if let Some(a) = p.strip_prefix("ctrl=").filter(|a| !a.is_empty()) {
            user = match a {
                "auto" => false,
                "user" => true,
                _ => return Err(crate::why::inval()),
            };
            continue;
        }
        let (k, a) = ["rpct=", "rlat=", "wpct=", "wlat=", "min=", "max="]
            .iter()
            .enumerate()
            .find_map(|(k, key)| Some((k, p.strip_prefix(key)?)))
            .ok_or_else(crate::why::inval)?;
        let float = || parse_float2(match_s32(a)?).ok_or_else(crate::why::inval);
        qos[k] = match k {
            1 | 3 => match_u(a).ok_or_else(crate::why::inval)?? as u32,
            0 | 2 => match float()? {
                v @ 0..=10000 => (v * 100) as u32,
                _ => return Err(crate::why::inval()),
            },
            _ => match float()? {
                v if v < 0 => return Err(crate::why::inval()),
                v => v.wrapping_mul(100).clamp(VRATE_MIN_PPM, VRATE_MAX_PPM) as u32,
            },
        };
        user = true;
    }
    if qos[QOS_MIN] > qos[QOS_MAX] {
        return Err(crate::why::inval());
    }
    i.enabled = enable;
    i.user_qos = user;
    if user {
        i.qos = qos;
    }
    ioc_refresh(i);
    Ok(())
}

/// io.cost.model (Linux の ioc_cost_model_prfill)
fn io_cost_model_text() -> String {
    let (Some(i), Some((ma, mi))) = (*IOC.get(), crate::block::disk_dev()) else { return String::new() };
    let u = i.lcoefs;
    format!(
        "{}:{} ctrl={} model=linear rbps={} rseqiops={} rrandiops={} wbps={} wseqiops={} wrandiops={} flushiops={}\n",
        ma,
        mi,
        if i.user_model { "user" } else { "auto" },
        u[0],
        u[1],
        u[2],
        u[3],
        u[4],
        u[5],
        u[6]
    )
}

/// io.cost.model に書く (Linux の ioc_cost_model_write): "MAJ:MIN" で iocost ができ、のこりを空白で切って
/// ctrl=auto|user、model=linear、rbps= rseqiops= rrandiops= wbps= wseqiops= wrandiops= flushiops= (数)。数を書けば
/// ctrl=user。まちがいは EINVAL (何も変えない)
fn io_cost_model_write(text: &str) -> Result<(), i64> {
    let body = io_root_bdev(text)?;
    let i = ioc();
    let (mut u, mut user) = (i.lcoefs, i.user_model);
    for p in body.split([' ', '\t', '\n']).filter(|p| !p.is_empty()) {
        if let Some(a) = p.strip_prefix("ctrl=").filter(|a| !a.is_empty()) {
            user = match a {
                "auto" => false,
                "user" => true,
                _ => return Err(crate::why::inval()),
            };
            continue;
        }
        if let Some(a) = p.strip_prefix("model=").filter(|a| !a.is_empty()) {
            if a != "linear" {
                return Err(crate::why::inval());
            }
            continue;
        }
        let (k, v) = ["rbps=", "rseqiops=", "rrandiops=", "wbps=", "wseqiops=", "wrandiops=", "flushiops="]
            .iter()
            .enumerate()
            .find_map(|(k, key)| Some((k, match_u(p.strip_prefix(key)?)?)))
            .ok_or_else(crate::why::inval)?;
        u[k] = v?;
        user = true;
    }
    i.user_model = user;
    if user {
        i.lcoefs = u;
    }
    ioc_refresh(i);
    Ok(())
}

// ---- memory (Linux の mm/memcontrol.c。数と charge は memcg.rs) ----

/// Linux の MAX_RECLAIM_RETRIES
const MAX_RECLAIM_RETRIES: u32 = 16;

/// id にいるタスクが charge する memory の入れもの (memcg.rs の番号): domain から上で memory を持つはじめのもの (なければ
/// 0: 根。Linux の task_css(memory): threaded の cgroup のタスクは domain のもの)
fn eff_mem(id: u64) -> u16 {
    let mut c = dom(id);
    while c != ROOT {
        match get(c) {
            Some(g) if g.mem != 0 => return g.mem,
            Some(g) => c = g.parent,
            None => return 0,
        }
    }
    0
}

/// タスクの入れもの (Proc の memcg と iocg) をなおす (移した、+memory / -memory、+io / -io、threaded にした)
fn task_refresh() {
    proc::live().for_each(refresh);
    crate::heap::renamed();
}

fn refresh(p: &mut proc::Proc) {
    p.memcg = eff_mem(at(p, C_MEMORY));
    p.iocg = eff_io(at(p, C_IO));
}

/// memcg.rs の of_cgroup (clone3 の CLONE_INTO_CGROUP: 子の入れもの。memory を v1 の木へ移していれば、子は親の v1 の
/// cgroup にいるので親のもの)
pub fn mem_of(id: u64) -> u16 {
    if V1_MASK.load(Ordering::Relaxed) & C_MEMORY != 0 {
        return proc::current().memcg;
    }
    eff_mem(id)
}

/// id の memory の入れもの (ない・-memory したあとに開いたままの fd は ENODEV)
fn memcg_of(id: u64) -> Result<&'static crate::memcg::Memcg, i64> {
    get(id).filter(|g| !g.dead).and_then(|g| crate::memcg::get(g.mem)).ok_or(-ENODEV)
}

/// 入れものの番号を 1 つ。空きがなければ、消えかけのものを片づけてから
fn mem_slot(up: u16, id: u64) -> Option<u16> {
    crate::memcg::create(up, id).or_else(|| {
        crate::memcg::reparent(1).then(sweep)?;
        crate::memcg::create(up, id)
    })
}

/// id に memory の入れものを作る (親が +memory した・+memory したところに mkdir した)。親の入れものの下に。ファイルの
/// 持ち主は作った人
fn mem_create(id: u64) {
    let Some(g) = get(id) else { return };
    if g.mem != 0 {
        return;
    }
    let parent = g.parent;
    let up = get(parent).map_or(0, |p| p.mem);
    let Some(s) = mem_slot(up, id) else {
        crate::println!("cgroup: no room for another memory cgroup ({})", path_from(id, ROOT));
        return;
    };
    let c = crate::cred::current();
    let g = get(id).unwrap();
    for f in F_MEM_CURRENT..=F_SWAP_EVENTS {
        g.files[f as usize] = attr(S_IFREG | FILES[f as usize].1, c.fsuid, c.fsgid);
    }
    g.mem = s;
}

/// id の memory の入れものを使わなくする (-memory、rmdir、threaded にした)。charge したページがなくなるまで残る
/// (sweep が空ける。中のタスクは task_refresh で親のものへ: charge は移らない)
fn mem_destroy(id: u64) {
    let Some(g) = get(id) else { return };
    if g.mem == 0 {
        return;
    }
    crate::memcg::offline(g.mem);
    g.mem_dying.push(g.mem);
    g.mem = 0;
    DYING.get().insert(id);
    PEAKS.get().retain(|w| w.0 != id);
}

/// memory.events のできごと (memcg.rs の event) と、ファイルの知らせ (Linux の __memcg_memory_event: swap のものは
/// memory.swap.events、ほかは memory.events と memory.events.local)
pub fn mem_event(s: u16, e: usize) {
    use crate::memcg::{E_SWAP_FAIL, E_SWAP_HIGH, E_SWAP_MAX};
    let swap = matches!(e, E_SWAP_HIGH | E_SWAP_MAX | E_SWAP_FAIL);
    crate::memcg::event(s, e, |cg, local| match (local, swap) {
        (true, false) => notify(cg, F_MEM_EVENTS_LOCAL),
        (true, true) => {}
        (false, false) => notify(cg, F_MEM_EVENTS),
        (false, true) => notify(cg, F_SWAP_EVENTS),
    });
}

/// OOM で殺したか (Linux の mem_cgroup_out_of_memory)
enum Oom {
    /// 前に殺したものがまだ終わっていない (Linux の oom_evaluate_task の abort: 待てばよい)
    Waiting,
    /// 殺した
    Killed,
    /// 殺せるものがない
    Nobody,
}

/// 入れもの over (と子孫) にいるプロセスから、badness のいちばん大きいものを SIGKILL (Linux の out_of_memory の memcg の
/// 道: select_bad_process と oom_kill_process)。殺したものの入れものから over までに memory.oom.group のものがあれば、
/// そのいちばん上の中のみなも (Linux の mem_cgroup_get_oom_group と oom_kill_memcg_member: 殺したものも、もう一度数える)
fn mem_kill(over: u16) -> Oom {
    use crate::memcg;
    let live = |p: &proc::Proc| p.state != State::Unused && p.state != State::Zombie && !p.kthread;
    if proc::live().any(|p| live(p) && p.killed && memcg::descends(p.memcg, over)) {
        return Oom::Waiting;
    }
    let Some(m) = memcg::get(over) else { return Oom::Nobody };
    // 全部のページ (Linux の mem_cgroup_get_max: memory.max とスワップ。v1 は memsw の上限までのスワップ)
    let swap = (crate::vm::swap_totals().0 as u64)
        .min(m.swap_max.load(Ordering::Relaxed))
        .min(m.memsw_max.load(Ordering::Relaxed).saturating_sub(m.max.load(Ordering::Relaxed)));
    let total = m.max.load(Ordering::Relaxed).saturating_add(swap).clamp(1, i64::MAX as u64 / 1000) as i64;
    let Some((tgid, rss, comm)) = crate::oom::pick_in(over, total) else {
        crate::println!("Out of memory and no killable processes...");
        return Oom::Nobody;
    };
    let vs = proc::find_leader(tgid).map_or(over, |p| p.memcg);
    let path = path_from(m.cg.load(Ordering::Relaxed), ROOT);
    crate::oom::kill_memcg((tgid, rss, comm), &path);
    mem_event(vs, memcg::E_OOM_KILL);
    let mut og = 0;
    if memcg::descends(vs, over) {
        for (c, x) in memcg::chain(vs) {
            if x.oom_group.load(Ordering::Relaxed) {
                og = c;
            }
            if c == over {
                break;
            }
        }
    }
    if og != 0 {
        mem_event(og, memcg::E_OOM_GROUP_KILL);
        let cg = memcg::get(og).map_or(ROOT, |x| x.cg.load(Ordering::Relaxed));
        crate::println!("Tasks in {} are going to be killed due to memory.oom.group set", path_from(cg, ROOT));
        let all: Vec<(u32, u16)> = proc::live()
            .filter(|p| live(p) && p.is_leader() && p.tgid != 1 && proc::oom_adj(p).0 != -1000 && memcg::descends(p.memcg, og))
            .map(|p| (p.tgid, p.memcg))
            .collect();
        for (t, s) in all {
            crate::oom::kill_member(t);
            mem_event(s, memcg::E_OOM_KILL);
        }
    }
    Oom::Killed
}

/// 入れもの s (と子孫) から want ページくらいを回収する (Linux の try_to_free_mem_cgroup_pages: 32 ページから。無名の
/// ページはスワップへ)。memory.stat の pgscan と pgsteal (proactive は memory.reclaim から、でなければ direct) を数える。
/// 空けた数
fn mem_reclaim(s: u16, want: u64, proactive: bool) -> u64 {
    mem_reclaim_as(s, want, proactive, crate::memcg::may_swap(s))
}

/// mem_reclaim の、無名のページを追い出すか (anon: swappiness が 0、v1 の memsw の上限に当たっているなら false) を
/// 選べるもの
fn mem_reclaim_as(s: u16, want: u64, proactive: bool, anon: bool) -> u64 {
    use crate::memcg::*;
    let got = crate::vm::reclaim_memcg(s, want.max(32) as usize, anon) as u64;
    if got > 0 {
        let (scan, steal) = if proactive { (V_PGSCAN_PROACTIVE, V_PGSTEAL_PROACTIVE) } else { (V_PGSCAN_DIRECT, V_PGSTEAL_DIRECT) };
        vm_event(s, scan, got);
        vm_event(s, steal, got);
    }
    // v1 の memory.pressure_level (memory.reclaim のものは数えない: Linux の sc->proactive)。空かなければ窓いっぱい
    // 空けられなかったことに (Linux の vmpressure_prio: 深く探しても空かないのは critical)
    if !proactive {
        let scanned = if got == 0 { PRESSURE_WIN } else { want.max(32).max(got) };
        mem_pressure(s, scanned, got);
    }
    got
}

/// まだディスクにない (書いている) ページがある: 書き出すまで捨てられない
fn mem_dirty() -> bool {
    crate::vfs::dirty_bytes() != (0, 0)
}

/// memcg.rs の oom (charge が memory.max (か v1 の memsw の上限) でしくじった。大きなロックを持って: Linux の
/// try_charge_memcg の終わり)。memory.events の max を数え、入れものの中を回収して (16 回やりなおす) 空けば true (すぐ
/// やりなおす)。空かなくて、まだディスクにないページがあれば、書き出しのスレッドに頼んで false (書き出すまで捨てられ
/// ない)。なければ oom を数えて OOM で殺して false (vm.rs → trap.rs が、殺されたなら終わり、でなければ少し待って
/// やりなおす: 殺したものが終わってページが戻るまで)。v1 の oom_kill_disable なら殺さずに待つ (mem_oom_wait)
pub fn mem_oom(over: u16) -> bool {
    use crate::memcg;
    let me = proc::current();
    if me.killed || crate::signal::fatal_pending(me) {
        return false;
    }
    let Some(m) = memcg::get(over) else { return true };
    let _s = proc::memstall();
    mem_event(over, memcg::E_MAX);
    let fits = || m.fits(1);
    for _ in 0..MAX_RECLAIM_RETRIES {
        if fits() {
            return true;
        }
        if mem_reclaim(over, 1, false) == 0 {
            break;
        }
    }
    if fits() {
        return true;
    }
    if crate::vm::swap_wait() || mem_dirty() && crate::vfs::kick_flusher_clean() {
        return false;
    }
    mem_event(over, memcg::E_OOM);
    if m.oom_kill_disable.load(Ordering::Relaxed) {
        return mem_oom_wait(over);
    }
    mem_oom_notify(over);
    mem_kill(over);
    false
}

static OOM_CHAN: u8 = 0;

/// v1 の oom_kill_disable で待っているものの channel
fn oom_key() -> usize {
    &raw const OOM_CHAN as usize
}

/// v1 の oom_kill_disable で待っているものを起こす (上限を上げた、oom_control を 0 にした: Linux の memcg1_oom_recover)
fn oom_recover() {
    proc::wakeup(oom_key());
}

/// v1 の oom_kill_disable (Linux の memcg1_oom_prepare と memcg1_oom_synchronize): 殺さずに、over とその子孫に
/// under_oom を立て、over に空きができる (ほかのものが返す: 100 ms ごとに見る) か、上限を上げるか、oom_kill_disable を
/// 0 にされるまで眠る (SIGKILL でだけ起きる)。やりなおしてよければ true (0 にされたら、こんどは OOM で殺す道へ)
fn mem_oom_wait(over: u16) -> bool {
    use crate::memcg;
    let marked: Vec<u16> = memcg::subtree(over).collect();
    for &c in &marked {
        if let Some(x) = memcg::get(c) {
            x.under_oom.fetch_add(1, Ordering::Relaxed);
        }
    }
    mem_oom_notify(over);
    let ok = loop {
        let Some(m) = memcg::get(over) else { break true };
        if m.fits(1) || !m.oom_kill_disable.load(Ordering::Relaxed) {
            break true;
        }
        if proc::sleep_killable_until(oom_key(), crate::timer::ticks_after(100_000_000)).is_err() {
            break false;
        }
    };
    for &c in &marked {
        if let Some(x) = memcg::get(c) {
            x.under_oom.fetch_sub(1, Ordering::Relaxed);
        }
    }
    ok
}

/// いまのタスクが n ページ足す前に (memcg::free_room): 入らない入れもの (根の手前まで) の中を、入るまで回収する。memory.events の max を
/// 数える。空かなければそのまま (こえた分は、足したあとに mem_over_max が: 書き出すか、OOM で殺す)
pub fn mem_room(n: u64) {
    use crate::memcg;
    let full: Vec<(u16, &memcg::Memcg)> = memcg::chain(proc::current().memcg).filter(|(_, m)| !m.fits(n)).collect();
    let _s = (!full.is_empty()).then(proc::memstall);
    for (c, m) in full {
        mem_event(c, memcg::E_MAX);
        while !m.fits(n) && !proc::current().killed && mem_reclaim(c, m.short(n), false) > 0 {
            proc::give_way();
        }
    }
}

/// 上限を見ずに charge した (ファイルのページ) あと、入れもの c が memory.max をこえていれば、memory.events の max を
/// 数えて回収する (Linux の try_charge_memcg の回収を、ユーザーへ戻る前に)。まだディスクにないページしかなければ、
/// 書き出してから。それでもこえていれば oom を数えて OOM で殺す
fn mem_over_max(c: u16) {
    use crate::memcg;
    let Some(m) = memcg::get(c) else { return };
    let over = || m.over();
    if over() == 0 {
        return;
    }
    mem_event(c, memcg::E_MAX);
    let (mut retries, mut synced) = (MAX_RECLAIM_RETRIES, false);
    // 空けても空けても (ほかのタスクが charge しつづけて) こえたままのときのために、回数は 64 まで
    for _ in 0..64 {
        if over() == 0 {
            return;
        }
        let got = mem_reclaim(c, over(), false);
        proc::give_way();
        if got > 0 || crate::vm::swap_wait() {
            continue;
        }
        if !synced && mem_dirty() {
            synced = true;
            let _ = crate::vfs::sync_all_wait();
            continue;
        }
        if retries == 0 {
            break;
        }
        retries -= 1;
    }
    let p = proc::current();
    if over() == 0 || p.killed || crate::signal::fatal_pending(p) {
        return;
    }
    mem_event(c, memcg::E_OOM);
    // v1 の oom_kill_disable なら殺さない (Linux はカーネルの中の charge なら、知らせずにしくじらせるだけ)
    if !m.oom_kill_disable.load(Ordering::Relaxed) {
        mem_oom_notify(c);
        mem_kill(c);
    }
}

/// Linux の calculate_high_delay (HZ を 1000 として ms で): s から根の手前までで memory.high をこえた割合 (2^20 を 1) の
/// いちばん大きいものの 2 乗に比べて、charge したページ (64 ページを 1) の分
fn high_delay(s: u16, nr: u64) -> u64 {
    let mut ov: u128 = 0;
    for (_, m) in crate::memcg::chain(s) {
        let (u, h) = (m.usage.load(Ordering::Relaxed) as u128, m.high.load(Ordering::Relaxed).max(1) as u128);
        if u > h {
            ov = ov.max(((u - h) << 20) / h);
        }
    }
    let ms = (ov * ov * 1000) >> 34;
    (ms * nr as u128 / 64).min(2000) as u64
}

/// memcg.rs の handle_high (memory.high をこえて charge したあとか、上限を見ずに charge して memory.max をこえたあと、
/// ユーザーへ戻る前に: Linux の mem_cgroup_handle_over_high)。memory.max をこえている入れものは回収する (mem_over_max)。
/// high をこえている入れもの (根の手前まで) は memory.events に high を数えて回収し (Linux の reclaim_high)、こえた分に
/// 応じて待たせる (10 ms までは待たない、2 秒まで。回収できたあいだと、できなくても 16 回までは、回収しなおす)
pub fn mem_high() {
    use crate::memcg;
    let p = proc::current();
    let (s, n) = (p.memcg, p.memcg_high as u64);
    if s == 0 || n == 0 {
        return;
    }
    let _s = proc::memstall();
    let maxed: Vec<u16> = memcg::chain(s).filter(|(_, m)| m.over() > 0).map(|(c, _)| c).collect();
    for c in maxed {
        mem_over_max(c);
    }
    let (mut retries, mut first) = (MAX_RECLAIM_RETRIES, true);
    for _ in 0..64 {
        let p = proc::current();
        if p.killed || crate::signal::fatal_pending(p) {
            return;
        }
        let over: Vec<u16> = memcg::chain(s).filter(|(_, m)| m.usage.load(Ordering::Relaxed) > m.high.load(Ordering::Relaxed)).map(|(c, _)| c).collect();
        let mut got = 0;
        for c in over {
            mem_event(c, memcg::E_HIGH);
            got += mem_reclaim(c, if first { n } else { 32 }, false);
        }
        first = false;
        if got == 0 && mem_dirty() {
            crate::vfs::kick_flusher_clean();
        }
        proc::give_way();
        let ms = high_delay(s, n);
        if ms <= 10 {
            return;
        }
        if got > 0 || crate::vm::swap_wait() {
            continue;
        }
        if retries == 0 {
            let _ = proc::sleep_until(0, crate::timer::ticks_after(ms * 1_000_000));
            return;
        }
        retries -= 1;
    }
}

/// Linux の memparse: simple_strtoull (base 0: 0x は 16 進、0 から始まれば 8 進。あふれは u64::MAX) のうしろの K、M、G、
/// T、P、E (小文字も) をかける。(値, 残り)
fn memparse(s: &str) -> (u64, &str) {
    let b = s.as_bytes();
    let (base, start) = match b {
        [b'0', x, y, ..] if x | 0x20 == b'x' && y.is_ascii_hexdigit() => (16u64, 2),
        [b'0', ..] => (8, 0),
        _ => (10, 0),
    };
    let mut v: u64 = 0;
    let mut i = start;
    while let Some(&c) = b.get(i) {
        let d = match c | 0x20 {
            b'0'..=b'9' => (c - b'0') as u64,
            l @ b'a'..=b'f' => (l - b'a' + 10) as u64,
            _ => break,
        };
        if d >= base {
            break;
        }
        v = v.checked_mul(base).and_then(|x| x.checked_add(d)).unwrap_or(u64::MAX);
        i += 1;
    }
    let shl = match b.get(i).map(|c| c | 0x20) {
        Some(b'e') => 60,
        Some(b'p') => 50,
        Some(b't') => 40,
        Some(b'g') => 30,
        Some(b'm') => 20,
        Some(b'k') => 10,
        _ => 0,
    };
    if shl != 0 && i > 0 {
        v = if v.leading_zeros() < shl { u64::MAX } else { v << shl };
        i += 1;
    }
    (v, &s[i..])
}

/// Linux の page_counter_memparse (前とうしろの空白をとってから): "max" か memparse のバイトをページに (切り捨て、
/// max まで)。うしろに何か残れば EINVAL
fn memparse_pages(t: &str) -> Result<u64, i64> {
    if t == "max" {
        return Ok(crate::memcg::MAX);
    }
    let (bytes, rest) = memparse(t);
    if !rest.is_empty() {
        return Err(crate::why::inval());
    }
    Ok((bytes / crate::memlayout::PGSIZE as u64).min(crate::memcg::MAX))
}

/// memory.min などの値 (Linux の seq_puts_memcg_tunable: max か バイト)
fn tunable_text(v: u64) -> String {
    if v >= crate::memcg::MAX { String::from("max\n") } else { format!("{}\n", v * crate::memlayout::PGSIZE as u64) }
}

/// memory.max に書く (Linux の memory_max_write): 上限を変え、中のものがそれより多ければ回収し (空かないことが 16 回
/// まで)、それでも多ければ oom を数えて OOM で殺し、それが終わるのを待つ (シグナルが来るか、殺せるものがなくなるまで)
fn mem_max_write(id: u64, text: &str) -> Result<(), i64> {
    let v = memparse_pages(text.trim())?;
    let m = memcg_of(id)?;
    let s = get(id).map_or(0, |g| g.mem);
    m.max.store(v, Ordering::Relaxed);
    let mut retries = MAX_RECLAIM_RETRIES;
    for _ in 0..1000 {
        let u = m.usage.load(Ordering::Relaxed);
        if u <= v || get(id).is_none_or(|g| g.mem != s) {
            break;
        }
        let p = proc::current();
        if p.killed || crate::signal::deliverable(p) {
            break;
        }
        if retries > 0 {
            if mem_reclaim(s, u - v, false) == 0 {
                retries -= 1;
            }
            continue;
        }
        mem_event(s, crate::memcg::E_OOM);
        if matches!(mem_kill(s), Oom::Nobody) {
            break;
        }
        if proc::sleep_until(0, crate::timer::ticks_after(10_000_000)).is_err() {
            break;
        }
    }
    Ok(())
}

/// memory.high に書く (Linux の memory_high_write): 中のものが下回るまで回収する (空かないことが 16 回をこえたら、
/// シグナルが来たらやめる)
fn mem_high_write(id: u64, text: &str) -> Result<(), i64> {
    let v = memparse_pages(text.trim())?;
    let m = memcg_of(id)?;
    let s = get(id).map_or(0, |g| g.mem);
    m.high.store(v, Ordering::Relaxed);
    let mut retries = MAX_RECLAIM_RETRIES;
    for _ in 0..1000 {
        let u = m.usage.load(Ordering::Relaxed);
        if u <= v || get(id).is_none_or(|g| g.mem != s) || crate::signal::deliverable(proc::current()) {
            break;
        }
        let got = mem_reclaim(s, u - v, false);
        proc::give_way();
        if got == 0 && !crate::vm::swap_wait() {
            if retries == 0 {
                break;
            }
            retries -= 1;
        }
    }
    Ok(())
}

/// memory.reclaim に書く (Linux の user_proactive_reclaim): "量 [swappiness=0〜200|max]"。のこりの 1/4 ずつ (32 ページ
/// から) 入れものの中を回収し、空かないことが 16 回をこえたら EAGAIN、シグナルが来たら EINTR (根はページキャッシュを
/// 捨てる)。swappiness=0 (書かなければ vm.swappiness) なら無名のページはスワップへ出さない (ほかの値は 0 でないことだけ
/// 見る)
fn mem_reclaim_write(id: u64, text: &str) -> Result<(), i64> {
    let t = text.trim();
    let (bytes, rest) = memparse(t);
    if rest.len() == t.len() {
        return Err(crate::why::inval());
    }
    let mut anon = crate::vm::SWAPPINESS.load(Ordering::Relaxed) != 0;
    for tok in rest.trim().split(' ').filter(|x| !x.is_empty()) {
        match tok.strip_prefix("swappiness=") {
            Some("max") => anon = true,
            Some(v) => {
                let n = kstrtoll(v)?;
                if !(0..=200).contains(&n) {
                    return Err(crate::why::inval());
                }
                anon = n != 0;
            }
            None => return Err(crate::why::inval()),
        }
    }
    let s = if id == ROOT { 0 } else { get(id).filter(|g| !g.dead && g.mem != 0).map(|g| g.mem).ok_or(-ENODEV)? };
    let want = bytes / crate::memlayout::PGSIZE as u64;
    let (mut got, mut retries) = (0, MAX_RECLAIM_RETRIES);
    while got < want {
        if crate::signal::deliverable(proc::current()) {
            return Err(-crate::proc::EINTR);
        }
        let batch = (want - got) / 4;
        let r = if s == 0 { crate::vm::shrink_cache(batch.max(32) as usize) as u64 } else { mem_reclaim_as(s, batch, true, anon) };
        proc::give_way();
        if r == 0 && !crate::vm::swap_wait() {
            if retries == 0 {
                return Err(-EAGAIN);
            }
            retries -= 1;
        }
        got += r;
    }
    Ok(())
}

/// memory.peak と memory.swap.peak に書いた口 (Linux の cgroup_of_peak の watchers: cgroup、ファイル、口の値)
type Watcher = (u64, u8, Weak<Cell<u64>>);
static PEAKS: Bkl<Vec<Watcher>> = Bkl::new(Vec::new());

/// memory.peak / memory.swap.peak に書く (Linux の peak_write: 中身は見ない)。その口は今の数から数えなおす。ほかの
/// 書いた口は、それまでの local の watermark を下回らない
fn peak_write(id: u64, f: u8, me: &Rc<Cell<u64>>) -> Result<(), i64> {
    let m = memcg_of(id)?;
    let (usage, lwm) = if f == F_MEM_PEAK { (&m.usage, &m.local_wm) } else { (&m.swap, &m.swap_local_wm) };
    let u = usage.load(Ordering::Relaxed);
    let old = lwm.swap(u, Ordering::Relaxed);
    let w = PEAKS.get();
    w.retain(|e| e.2.strong_count() > 0);
    for e in w.iter().filter(|e| e.0 == id && e.1 == f) {
        if let Some(c) = e.2.upgrade()
            && !Rc::ptr_eq(&c, me)
            && old > c.get()
        {
            c.set(old);
        }
    }
    if me.get() == u64::MAX {
        w.push((id, f, Rc::downgrade(me)));
    }
    me.set(u);
    Ok(())
}

/// memory.peak / memory.swap.peak を読む (Linux の peak_show): 書いていない口はいちばん多かったとき、書いた口は
/// その口の値と local の watermark の大きいほう
fn peak_text(id: u64, f: u8, fd: u64) -> Result<String, i64> {
    let m = memcg_of(id)?;
    let (wm, lwm) = if f == F_MEM_PEAK { (&m.watermark, &m.local_wm) } else { (&m.swap_wm, &m.swap_local_wm) };
    let v = if fd == u64::MAX { wm.load(Ordering::Relaxed) } else { fd.max(lwm.load(Ordering::Relaxed)) };
    Ok(format!("{}\n", v * crate::memlayout::PGSIZE as u64))
}

/// memory.events / memory.events.local (Linux の __memory_events_show)
fn mem_events_text(ev: &[core::sync::atomic::AtomicU64]) -> String {
    use crate::memcg::*;
    let r = |e: usize| ev[e].load(Ordering::Relaxed);
    format!(
        "low {}\nhigh {}\nmax {}\noom {}\noom_kill {}\noom_group_kill {}\nsock_throttled {}\n",
        r(E_LOW),
        r(E_HIGH),
        r(E_MAX),
        r(E_OOM),
        r(E_OOM_KILL),
        r(E_OOM_GROUP_KILL),
        r(E_SOCK_THROTTLED)
    )
}

/// memory.stat (Linux の memcg_stat_format の順)。根はシステムぜんたい (Linux の根の memcg は charge しないページも
/// 数える)。aios が数えないもの (sock など) は 0。無名と shmem はみな inactive_anon に
const MEM_STAT_ZERO_EVENTS: [&str; 5] = [
    "workingset_nodereclaim",
    "pgdemote_kswapd",
    "pgdemote_direct",
    "pgdemote_khugepaged",
    "pgdemote_proactive",
];

/// 根の入れもの (数えない) のページ (Linux の根の memcg の数はシステムぜんたい): RAM から空きとキャッシュとページ表を
/// のぞいたもの (anon)、キャッシュと shmem (file)、ページ表とカーネルのスタックとヒープ (kernel)、スタック、ページ表、shmem、ヒープ
struct RootPages {
    anon: u64,
    file: u64,
    kernel: u64,
    stack: u64,
    tables: u64,
    shmem: u64,
    slab: u64,
}

fn root_pages() -> RootPages {
    let total = crate::memlayout::ram_size() / crate::memlayout::PGSIZE;
    let (free, cached, tables, shm) = (crate::kalloc::nfree(), crate::vm::cached_pages(), crate::vm::table_pages(), crate::tmpfs::shmem_pages());
    let stack = (proc::kstack_used() / crate::memlayout::PGSIZE) as u64;
    let slab = crate::heap::size() / crate::memlayout::PGSIZE;
    RootPages {
        anon: total.saturating_sub(free + cached + shm + tables + slab) as u64,
        file: (cached + shm) as u64,
        kernel: tables as u64 + stack + slab as u64,
        stack,
        tables: tables as u64,
        shmem: shm as u64,
        slab: slab as u64,
    }
}

fn mem_stat_text(id: u64) -> Result<String, i64> {
    use crate::memcg::*;
    let (anon, thp, file, kernel, stack, tables, shmem, slab, vm) = if id == ROOT {
        let r = root_pages();
        let mut vm = [0u64; NVM];
        (vm[V_THP_FAULT], vm[V_THP_COLLAPSE]) = (crate::vm::huge::counts()[0], crate::vm::collapse::counts().0);
        (r.anon, crate::vm::huge::pages() as u64, r.file, r.kernel, r.stack, r.tables, r.shmem, r.slab, vm)
    } else {
        let m = memcg_of(id)?;
        let st = |i: usize| m.stat[i].load(Ordering::Relaxed).max(0) as u64;
        let vm = core::array::from_fn(|i| m.vm[i].load(Ordering::Relaxed));
        (st(S_ANON), st(S_ANON_THP), st(S_FILE), st(S_KERNEL), st(S_KSTACK), st(S_PGTABLE), st(S_SHMEM), st(S_SLAB), vm)
    };
    let pg = crate::memlayout::PGSIZE as u64;
    let mut t = String::new();
    let bytes = [
        ("anon", anon),
        ("file", file),
        ("kernel", kernel),
        ("kernel_stack", stack),
        ("pagetables", tables),
        ("sec_pagetables", 0),
        ("percpu", 0),
        ("sock", 0),
        ("vmalloc", 0),
        ("shmem", shmem),
        ("file_mapped", 0),
        ("file_dirty", 0),
        ("file_writeback", 0),
        ("swapcached", 0),
        ("anon_thp", thp),
        ("file_thp", 0),
        ("shmem_thp", 0),
        ("inactive_anon", anon + shmem),
        ("active_anon", 0),
        ("inactive_file", file.saturating_sub(shmem)),
        ("active_file", 0),
        ("unevictable", 0),
        ("slab_reclaimable", 0),
        ("slab_unreclaimable", slab),
        ("slab", slab),
    ];
    for (k, v) in bytes {
        t += &format!("{} {}\n", k, v * pg);
    }
    // 根はシステムぜんたい
    let ws = if id == ROOT { crate::workingset::totals() } else { [vm[V_WS_REFAULT], vm[V_WS_ACTIVATE], vm[V_WS_RESTORE]] };
    for (k, v) in ["refault", "activate", "restore"].iter().zip(ws) {
        t += &format!("workingset_{}_anon 0\nworkingset_{}_file {}\n", k, k, v);
    }
    for k in MEM_STAT_ZERO_EVENTS {
        t += &format!("{} 0\n", k);
    }
    let counts = [
        ("pgsteal_kswapd", 0),
        ("pgsteal_direct", vm[V_PGSTEAL_DIRECT]),
        ("pgsteal_khugepaged", 0),
        ("pgsteal_proactive", vm[V_PGSTEAL_PROACTIVE]),
        ("pgscan_kswapd", 0),
        ("pgscan_direct", vm[V_PGSCAN_DIRECT]),
        ("pgscan_khugepaged", 0),
        ("pgscan_proactive", vm[V_PGSCAN_PROACTIVE]),
        ("pgrefill", 0),
        ("pgscan", vm[V_PGSCAN_DIRECT] + vm[V_PGSCAN_PROACTIVE]),
        ("pgsteal", vm[V_PGSTEAL_DIRECT] + vm[V_PGSTEAL_PROACTIVE]),
        ("pswpin", vm[V_PSWPIN]),
        ("pswpout", vm[V_PSWPOUT]),
        ("pgfault", vm[V_PGFAULT]),
        ("pgmajfault", vm[V_PGMAJFAULT]),
        ("pgactivate", 0),
        ("pgdeactivate", 0),
        ("pglazyfree", 0),
        ("pglazyfreed", 0),
        ("swpin_zero", 0),
        ("swpout_zero", 0),
        ("thp_fault_alloc", vm[V_THP_FAULT]),
        ("thp_collapse_alloc", vm[V_THP_COLLAPSE]),
        ("thp_swpout", 0),
        ("thp_swpout_fallback", 0),
    ];
    for (k, v) in counts {
        t += &format!("{} {}\n", k, v);
    }
    Ok(t)
}

/// 子に渡せる controller (Linux の cgroup_control: 根はみな、ほかは親の cgroup.subtree_control。threaded の cgroup は
/// threaded の controller だけ)
fn control(id: u64) -> u8 {
    if id == ROOT {
        return (C_CPU | C_IO | C_MEMORY | C_PIDS) & !V1_MASK.load(Ordering::Relaxed);
    }
    let m = get(id).and_then(|g| get(g.parent)).map_or(0, |p| p.subtree);
    if threaded(id) { m & THREADED } else { m }
}

/// cgroup.subtree_control に書く (Linux の cgroup_subtree_control_write): "+cpu"、"-pids" などを空白で並べる (同じ
/// controller はあとのものが勝つ)。ほかの名前や +/- のないものは EINVAL。controller の順 (cpu、io、memory、pids) に、
/// 使えない (親が渡していない) ものを + は ENOENT、子が渡しているのに - は EBUSY。+ は
/// cgroup_vet_subtree_control_enable: domain が domain invalid なら EOPNOTSUPP、根 (mixable) はよい。domain の controller
/// (io、memory) は thread root と threaded では EOPNOTSUPP、タスクがいれば EBUSY。threaded の controller だけなら、
/// threaded と thread root になれるものはよく、そのほかでタスクがいれば EBUSY
fn subtree_write(id: u64, text: &str) -> Result<(), i64> {
    let (mut enable, mut disable) = (0u8, 0u8);
    for tok in text.trim().split(' ').filter(|t| !t.is_empty()) {
        let (sign, name) = tok.split_at(tok.chars().next().map_or(0, |c| c.len_utf8()));
        let bit = CONTROLLERS.iter().find(|c| c.0 == name).ok_or_else(crate::why::inval)?.1;
        match sign {
            "+" => {
                enable |= bit;
                disable &= !bit;
            }
            "-" => {
                disable |= bit;
                enable &= !bit;
            }
            _ => return Err(crate::why::inval()),
        }
    }
    let g = live_cg(id)?;
    for &(_, bit) in &CONTROLLERS {
        if enable & bit != 0 {
            if g.subtree & bit != 0 {
                enable &= !bit;
            } else if control(id) & bit == 0 {
                return Err(-ENOENT);
            }
        } else if disable & bit != 0 {
            if g.subtree & bit == 0 {
                disable &= !bit;
            } else if g.kids.iter().any(|&k| get(k).is_some_and(|c| !c.dead && c.subtree & bit != 0)) {
                return Err(-EBUSY);
            }
        }
    }
    if enable == 0 && disable == 0 {
        return Ok(());
    }
    if enable != 0 {
        if !valid_domain(dom(id)) {
            return Err(-EOPNOTSUPP);
        }
        if id != ROOT {
            if enable & !THREADED != 0 {
                if thread_root(id) || threaded(id) {
                    return Err(-EOPNOTSUPP);
                }
                if has_tasks(id) {
                    return Err(-EBUSY);
                }
            } else if !can_be_thread_root(id) && !threaded(id) && has_tasks(id) {
                return Err(-EBUSY);
            }
        }
    }
    let kids: Vec<u64> = g.kids.iter().copied().filter(|&k| get(k).is_some_and(|c| !c.dead)).collect();
    g.subtree = (g.subtree | enable) & !disable;
    for k in kids {
        if enable & C_CPU != 0 {
            cpu_create(k);
        }
        // domain の controller は threaded の子には作らない (Linux の cgroup_ss_mask)
        if enable & C_IO != 0 && !threaded(k) {
            io_create(k);
        }
        if enable & C_MEMORY != 0 && !threaded(k) {
            mem_create(k);
        }
        if enable & C_PIDS != 0 {
            pids_create(k);
        }
        if disable & C_CPU != 0 {
            cpu_destroy(k);
        }
        if disable & C_IO != 0 {
            io_destroy(k);
        }
        if disable & C_MEMORY != 0 {
            mem_destroy(k);
        }
        if disable & C_PIDS != 0 {
            pids_destroy(k);
        }
    }
    if (enable | disable) & (C_MEMORY | C_IO) != 0 {
        task_refresh();
        sweep();
    }
    Ok(())
}

/// Linux の kstrtoll (base 0。終わりの改行 1 つはよい): まちがいは EINVAL、あふれは ERANGE
fn kstrtoll(s: &str) -> Result<i64, i64> {
    let s = s.strip_suffix('\n').unwrap_or(s);
    let (neg, s) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let (radix, d) = if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        (16, h)
    } else if s.len() > 1 && s.starts_with('0') {
        (8, &s[1..])
    } else {
        (10, s)
    };
    if d.is_empty() || !d.chars().all(|c| c.is_digit(radix)) {
        return Err(crate::why::inval());
    }
    let v = u64::from_str_radix(d, radix).map_err(|_| -ERANGE)?;
    if neg {
        if v > i64::MAX as u64 + 1 {
            return Err(-ERANGE);
        }
        Ok((v as i64).wrapping_neg())
    } else {
        i64::try_from(v).map_err(|_| -ERANGE)
    }
}

/// pids.max に書く (Linux の pids_max_write): "max" か 0 から PIDS_MAX の手前まで (ほかは EINVAL)
fn pids_max_write(id: u64, text: &str) -> Result<(), i64> {
    let t = text.trim();
    let v = if t == "max" {
        PIDS_MAX
    } else {
        let v = kstrtoll(t)?;
        if !(0..PIDS_MAX).contains(&v) {
            return Err(crate::why::inval());
        }
        v
    };
    pids_of(id).ok_or(-ENODEV)?.max = v;
    Ok(())
}

// ---- v1 の木へ移した controller (Linux の rebind_subsystems と、pids.c の pids_files_legacy、kernel/sched/core.c の
// cpu_legacy_files。木とファイルの名前は cgroup1.rs) ----
//
// v1 の木の cgroup ごとに影 (cgroup1.rs の番号に V1 のビット) を V1MAP に置き、pids と cpu と io の入れものを v2 と同じ
// 形で持つ (親と子の並びも)。タスクの場所は at: controller を v1 の木へ移していれば、Proc の cg1 にあるその木の cgroup の
// 影 (なければ木の根の影)。根の影は入れものを持たない (v2 の根と同じく、数えず上限もない)

/// v1 の cgroup の影の番号のビット
const V1: u64 = 1 << 60;
static V1MAP: Bkl<BTreeMap<u64, Cg>> = Bkl::new(BTreeMap::new());
/// v1 の木へ移した controller (C_CPU、C_CPUACCT、C_IO、C_MEMORY、C_PIDS: 移していなければ at はすぐ v2 の cgroup)
static V1_MASK: AtomicU8 = AtomicU8::new(0);
/// v1 の木へ移したもの: (木の番号, controller, 根の影)
static BOUND: Bkl<Vec<(u32, u8, u64)>> = Bkl::new(Vec::new());

/// v1 の cpuacct の入れもの (Linux の struct cpuacct: CPU ごとの、走った時間とそのうちカーネルの時間 (ns)。子孫のものも)。
/// 根の影は prev だけ使う (根の数はシステムぜんたい: proc.rs の cpu_times。Linux の root_cpuacct と kernel_cpustat)
struct Acct {
    cpu: [(u64, u64); crate::smp::MAXCPU],
    /// cpuacct.stat に前に見せた (user, system) ns (Linux の cgroup の prev_cputime: 減らさない。reset でも)
    prev: (u64, u64),
}
const NEW_ACCT: Acct = Acct { cpu: [(0, 0); crate::smp::MAXCPU], prev: (0, 0) };
static ACCT: Bkl<BTreeMap<u64, Acct>> = Bkl::new(BTreeMap::new());

/// スケジューラが p を CPU cpu から外したとき (proc.rs: cpuacct を v1 の木へ移しているあいだ): 走った run ns (そのうち
/// カーネルの sys ns) を、いる cgroup から木の根の手前までに足す (Linux の cpuacct_charge と cpuacct_account_field)
pub fn cpuacct_charge(p: &proc::Proc, cpu: usize, run: u64, sys: u64) {
    if V1_MASK.load(Ordering::Relaxed) & C_CPUACCT == 0 {
        return;
    }
    let mut c = at(p, C_CPUACCT);
    while let Some(g) = get(c).filter(|g| g.parent != 0) {
        if let Some(a) = ACCT.get().get_mut(&c) {
            let x = &mut a.cpu[cpu.min(crate::smp::MAXCPU - 1)];
            x.0 += run;
            x.1 += sys.min(run);
        }
        c = g.parent;
    }
}

/// cpuacct の CPU ごとの (走った時間, カーネルの時間) ns (Linux の for_each_possible_cpu)
fn acct_cpus(s: u64, root: bool) -> Vec<(u64, u64)> {
    let n = crate::smp::online().clamp(1, crate::smp::MAXCPU);
    if root {
        return (0..n).map(proc::cpu_times).map(|(r, k)| (r, k.min(r))).collect();
    }
    ACCT.get().get(&s).map_or(Vec::from([(0, 0); crate::smp::MAXCPU]), |a| Vec::from(a.cpu))[..n].to_vec()
}

/// Linux の cputime_adjust: 走った時間 rt を user と system (u と s) の比で分け、前に見せたもの (prev) より減らさない
fn cputime_adjust(prev: &mut (u64, u64), rt: u64, u: u64, s: u64) -> (u64, u64) {
    if prev.0 + prev.1 >= rt {
        return *prev;
    }
    let st = match (u, s) {
        (_, 0) => 0,
        (0, _) => rt,
        _ => ((s as u128 * rt as u128) / (s as u128 + u as u128)).min(rt as u128) as u64,
    };
    let st = st.max(prev.1);
    let (ut, st) = if rt - st < prev.0 { (prev.0, rt - prev.0) } else { (rt - st, st) };
    *prev = (ut, st);
    *prev
}

/// v1 の cpuacct.* (Linux の kernel/sched/cpuacct.c の files: NAME は cpuacct. のあと)。時間は ns、stat は USER_HZ
/// (10 ms) で、user と system を走った時間に合わせる (cputime_adjust)
fn acct_read(s: u64, root: bool, name: &str) -> Result<String, i64> {
    let v = acct_cpus(s, root);
    let total = |x: &(u64, u64)| x.0;
    let user = |x: &(u64, u64)| x.0 - x.1;
    let sys = |x: &(u64, u64)| x.1;
    let sum = |f: &dyn Fn(&(u64, u64)) -> u64| v.iter().map(f).sum::<u64>();
    let list = |f: &dyn Fn(&(u64, u64)) -> u64| v.iter().map(|x| format!("{} ", f(x))).collect::<String>() + "\n";
    Ok(match name {
        "usage" => format!("{}\n", sum(&total)),
        "usage_user" => format!("{}\n", sum(&user)),
        "usage_sys" => format!("{}\n", sum(&sys)),
        "usage_percpu" => list(&total),
        "usage_percpu_user" => list(&user),
        "usage_percpu_sys" => list(&sys),
        "usage_all" => {
            let mut t = String::from("cpu user system\n");
            for (c, x) in v.iter().enumerate() {
                t += &format!("{} {} {}\n", c, user(x), sys(x));
            }
            t
        }
        "stat" => {
            let a = ACCT.get().get_mut(&s).ok_or(-ENODEV)?;
            let (u, k) = cputime_adjust(&mut a.prev, sum(&total), sum(&user), sum(&sys));
            format!("user {}\nsystem {}\n", u / 10_000_000, k / 10_000_000)
        }
        _ => return Err(crate::why::inval()),
    })
}

/// p のいる、controller c の場所 (v2 の cgroup か、c を移した v1 の木の cgroup の影)
fn at(p: &proc::Proc, c: u8) -> u64 {
    if V1_MASK.load(Ordering::Relaxed) & c == 0 {
        return p.cgroup;
    }
    let Some(&(hid, _, top)) = BOUND.get().iter().find(|b| b.1 & c != 0) else { return p.cgroup };
    p.cg1.iter().map(|&x| V1 | x).find(|s| V1MAP.get().get(s).is_some_and(|g| g.hid == hid)).unwrap_or(top)
}

/// cgroup1.rs が新しい木 hid (根は cgroup1.rs の番号 top) を作るとき、controller mask を v2 から移す (Linux の
/// rebind_subsystems): v2 の子が使っている (入れものを持つ cgroup がある。memory は消えかけのものも: Linux の
/// css_next_child は offline の css も見る) か、ほかの v1 の木にあれば EBUSY。v2 の根の cgroup.subtree_control からも
/// 外す (cgroup.controllers に出なくなり、+ は ENOENT)
pub fn v1_bind(hid: u32, top: u64, mask: u8) -> Result<(), i64> {
    if mask == 0 {
        return Ok(());
    }
    if V1_MASK.load(Ordering::Relaxed) & mask != 0 {
        return Err(-EBUSY);
    }
    let used = |g: &Cg| {
        (mask & C_CPU != 0 && g.cpu.is_some())
            || (mask & C_IO != 0 && g.io != 0)
            || (mask & C_PIDS != 0 && g.pids.is_some())
            || (mask & C_MEMORY != 0 && (g.mem != 0 || !g.mem_dying.is_empty()))
    };
    if tree().iter().any(|(&id, g)| id != ROOT && used(g)) {
        return Err(-EBUSY);
    }
    if let Some(r) = get(ROOT) {
        r.subtree &= !mask;
    }
    let mut g = new_cg(0, String::new(), 0, 0, 0o755);
    g.hid = hid;
    V1MAP.get().insert(V1 | top, g);
    // v1 の blkio は根にも数と上限がある (Linux の根の blkg)
    if mask & C_IO != 0 {
        io_create(V1 | top);
    }
    if mask & C_CPUACCT != 0 {
        ACCT.get().insert(V1 | top, NEW_ACCT);
        proc::CPU_ACCT.store(true, Ordering::Relaxed);
    }
    BOUND.get().push((hid, mask, V1 | top));
    V1_MASK.fetch_or(mask, Ordering::Relaxed);
    task_refresh();
    proc::regroup_all();
    Ok(())
}

/// 木 hid を消した (cgroup1.rs: どこにもマウントがなく、子の cgroup もない): controller を v2 へ戻す
pub fn v1_unbind(hid: u32) {
    let Some(i) = BOUND.get().iter().position(|b| b.0 == hid) else { return };
    let (_, mask, _) = BOUND.get().remove(i);
    let ids: Vec<u64> = V1MAP.get().iter().filter(|(_, g)| g.hid == hid).map(|(&id, _)| id).collect();
    for id in ids {
        io_destroy(id);
        mem_v1_destroy(id);
        ACCT.get().remove(&id);
        if let Some(c) = V1MAP.get().remove(&id).and_then(|g| g.cpu) {
            cpu_gone(id, c);
        }
    }
    if mask & C_CPUACCT != 0 {
        proc::CPU_ACCT.store(false, Ordering::Relaxed);
    }
    V1_MASK.fetch_and(!mask, Ordering::Relaxed);
    task_refresh();
    proc::regroup_all();
    cpu_flags();
    proc::kick_runnable();
}

/// 木 hid に cgroup id (親は parent: cgroup1.rs の番号) を作った (mkdir: Linux の css_create)
pub fn v1_create(hid: u32, id: u64, parent: u64) {
    let Some(&(_, mask, _)) = BOUND.get().iter().find(|b| b.0 == hid) else { return };
    let mut g = new_cg(V1 | parent, String::new(), 0, 0, 0o755);
    g.hid = hid;
    V1MAP.get().insert(V1 | id, g);
    if let Some(p) = get(V1 | parent) {
        p.kids.insert(V1 | id);
    }
    if mask & C_CPU != 0 {
        cpu_create(V1 | id);
    }
    if mask & C_IO != 0 {
        io_create(V1 | id);
    }
    if mask & C_PIDS != 0 {
        pids_create(V1 | id);
    }
    if mask & C_MEMORY != 0 {
        mem_v1_create(V1 | id);
    }
    if mask & C_CPUACCT != 0 {
        ACCT.get().insert(V1 | id, NEW_ACCT);
    }
}

/// cgroup1.rs の cgroup id を消した (rmdir: 中にタスクも子もない)
pub fn v1_destroy(id: u64) {
    let s = V1 | id;
    let Some(parent) = get(s).map(|g| g.parent) else { return };
    io_destroy(s);
    mem_v1_destroy(s);
    ACCT.get().remove(&s);
    if let Some(c) = V1MAP.get().remove(&s).and_then(|g| g.cpu) {
        cpu_gone(s, c);
    }
    if let Some(p) = get(parent) {
        p.kids.remove(&s);
    }
}

/// cgroup1.rs が木 hid の dst へ pick に合うタスクを移す前に: pids.peak (Linux の pids_can_attach)
pub fn v1_pre_attach(hid: u32, dst: u64, pick: &dyn Fn(&proc::Proc) -> bool) {
    let Some(&(_, mask, _)) = BOUND.get().iter().find(|b| b.0 == hid) else { return };
    if mask & C_PIDS == 0 {
        return;
    }
    let d = V1 | dst;
    let srcs: Vec<u64> = proc::live().filter(|p| pick(p) && at(p, C_PIDS) != d).map(|p| eff(at(p, C_PIDS))).collect();
    migrate_peaks(&srcs, eff(d));
}

/// 移したあと: io の入れものをなおし、cpu の上限で止めているところへ入った・出たものをゆずらせる
pub fn v1_post_attach(hid: u32) {
    if !BOUND.get().iter().any(|b| b.0 == hid) {
        return;
    }
    task_refresh();
    proc::regroup_all();
    if THROTTLED.load(Ordering::Relaxed) {
        proc::resched_running(cpu_throttled_task);
        proc::kick_runnable();
    }
}

/// v1 の cpu の上限が、上限のある祖先をこえない (Linux の __cfs_schedulable と tg_cfs_schedulable_down の cgroup1 の
/// とき: quota / period の比 (to_ratio) が祖先のものより大きければ EINVAL。v2 は小さいほうをとるだけ)。id の上限を
/// (period_us, quota_us) にしたとして木全体を見る
fn v1_schedulable(id: u64, period_us: u64, quota_us: Option<u64>) -> bool {
    let ratio = |c: u64| -> Option<u128> {
        let (p, q) = if c == id {
            (period_us, quota_us?)
        } else {
            let x = cpu_of(c)?;
            (x.period / 1000, x.quota? / 1000)
        };
        Some(((q as u128) << 20) / (p as u128).max(1))
    };
    let Some(top) = BOUND.get().iter().find(|b| get(id).is_some_and(|g| g.hid == b.0)).map(|b| b.2) else { return true };
    let mut stack: Vec<(u64, Option<u128>)> = get(top).map_or(Vec::new(), |g| g.kids.iter().map(|&k| (k, None)).collect());
    while let Some((c, parent)) = stack.pop() {
        let q = match (ratio(c), parent) {
            (None, p) => p,
            (Some(q), Some(p)) if q > p => return false,
            (Some(q), _) => Some(q),
        };
        if let Some(g) = get(c) {
            stack.extend(g.kids.iter().map(|&k| (k, q)));
        }
    }
    true
}

/// v1 の controller のファイルを読む (cgroup1.rs: name は "pids.max" など)。根の cpu.* は根の task_group の値 (Linux の
/// root_task_group: 重み 1024、上限なし)
pub fn v1_read(id: u64, name: &str) -> Result<String, i64> {
    let s = V1 | id;
    let g = get(s).ok_or(-ENODEV)?;
    let pids = || g.pids.ok_or(-ENODEV);
    let c = g.cpu.unwrap_or(NEW_CPU);
    Ok(match name {
        "pids.max" => {
            let m = pids()?.max;
            if m >= PIDS_MAX { String::from("max\n") } else { format!("{}\n", m) }
        }
        "pids.current" => {
            pids()?;
            format!("{}\n", count(s))
        }
        "pids.peak" => format!("{}\n", pids()?.peak),
        // v1 の pids.events は、ここで fork にしくじった数 (Linux の __pids_events_show: v2 でないとき)
        "pids.events" => events_text(pids()?.forkfail),
        "cpu.shares" => format!("{}\n", c.shares),
        "cpu.idle" => format!("{}\n", c.idle as u8),
        "cpu.cfs_period_us" => format!("{}\n", c.period / 1000),
        "cpu.cfs_quota_us" => match c.quota {
            Some(q) => format!("{}\n", q / 1000),
            None => String::from("-1\n"),
        },
        "cpu.cfs_burst_us" => format!("{}\n", c.burst / 1000),
        // Linux の cpu_cfs_stat_show (時間は ns)
        "cpu.stat" => format!(
            "nr_periods {}\nnr_throttled {}\nthrottled_time {}\nnr_bursts {}\nburst_time {}\n",
            c.nr_periods, c.nr_throttled, c.throttled_ns, c.nr_burst, c.burst_ns
        ),
        "cpu.stat.local" => {
            let now = c.self_at.map_or(0, |a| crate::timer::uptime_ns().saturating_sub(a));
            format!("throttled_time {}\n", c.self_ns + now)
        }
        _ if name.starts_with("memory.") || name == "cgroup.event_control" => return mem_v1_read(g.mem, g.parent == 0, name),
        "blkio.prio.class" => format!("{}\n", PRIO_CLASS[g.io_conf.prio as usize]),
        _ => match name.strip_prefix("cpuacct.") {
            Some(n) => return acct_read(s, g.parent == 0, n),
            None => return blkio_read(g.io, g.parent == 0, name),
        },
    })
}

/// v1 の blkio.* (Linux の throtl_legacy_files): 上限は決めたものだけ "MAJ:MIN 値" (Linux の tg_prfill_conf_u64 と
/// tg_prfill_conf_uint)。数は Read、Write、Sync、Async、Discard、Total の行と、終わりに Total (Linux の
/// __blkg_prfill_rwstat。aios の読み書きはみな同期: Linux も読みと fsync の書き出しは REQ_SYNC)
fn blkio_read(s: u16, root: bool, name: &str) -> Result<String, i64> {
    use crate::blkcg::{BPS_MAX, IOPS_MAX, RBPS, RBYTES, RIOPS, RIOS, WBPS, WBYTES, WIOPS, WIOS};
    let devs = crate::block::io_disks();
    let conf = |k: usize, max: u64| {
        let one = |&(n, (ma, mi)): &(u8, (u32, u32))| {
            let l = crate::blkcg::limits(s, n)[k];
            (l < max && crate::blkcg::stat_v1(s, n, false, root).is_some()).then(|| format!("{ma}:{mi} {l}\n"))
        };
        devs.iter().filter_map(one).collect()
    };
    let rw = |recursive: bool, (r, w): (usize, usize)| {
        let (mut t, mut all) = (String::new(), 0);
        for &(n, (ma, mi)) in &devs {
            if let Some(v) = crate::blkcg::stat_v1(s, n, recursive, root) {
                let (d, r, w) = (format!("{ma}:{mi}"), v[r], v[w]);
                t += &format!("{d} Read {r}\n{d} Write {w}\n{d} Sync {}\n{d} Async 0\n{d} Discard 0\n{d} Total {}\n", r + w, r + w);
                all += r + w;
            }
        }
        t + &format!("Total {all}\n")
    };
    Ok(match name {
        "blkio.throttle.read_bps_device" => conf(RBPS, BPS_MAX),
        "blkio.throttle.write_bps_device" => conf(WBPS, BPS_MAX),
        "blkio.throttle.read_iops_device" => conf(RIOPS, IOPS_MAX),
        "blkio.throttle.write_iops_device" => conf(WIOPS, IOPS_MAX),
        "blkio.throttle.io_service_bytes" => rw(false, (RBYTES, WBYTES)),
        "blkio.throttle.io_service_bytes_recursive" => rw(true, (RBYTES, WBYTES)),
        "blkio.throttle.io_serviced" => rw(false, (RIOS, WIOS)),
        "blkio.throttle.io_serviced_recursive" => rw(true, (RIOS, WIOS)),
        _ => return Err(crate::why::inval()),
    })
}

/// v1 の blkio.throttle.*_device に書く (Linux の tg_set_conf): ディスクのあとを sscanf "%llu" (読めなければ EINVAL)、
/// 0 は上限なし、iops は UINT_MAX まで。ディスクが合えば、値がまちがっていても入れものに行ができる (blkg_conf_prep)
fn blkio_write(s: u16, name: &str, text: &str) -> Result<(), i64> {
    use crate::blkcg::{BPS_MAX, IOPS_MAX, RBPS, RIOPS, WBPS, WIOPS};
    let (k, max) = match name {
        "blkio.throttle.read_bps_device" => (RBPS, BPS_MAX),
        "blkio.throttle.write_bps_device" => (WBPS, BPS_MAX),
        "blkio.throttle.read_iops_device" => (RIOPS, IOPS_MAX),
        "blkio.throttle.write_iops_device" => (WIOPS, IOPS_MAX),
        // Linux の blkcg_reset_stats (書いたものは見ない)
        "blkio.reset_stats" => {
            crate::blkcg::reset_v1(s);
            return Ok(());
        }
        _ => return Err(crate::why::inval()),
    };
    let (disk, rest) = io_dev(text)?;
    crate::blkcg::configure(s, disk, None);
    let (v, _) = scan_unsigned(rest).ok_or(-EINVAL)?;
    let mut l = crate::blkcg::limits(s, disk);
    l[k] = if v == 0 { max } else { v.min(max) };
    crate::blkcg::configure(s, disk, Some(l));
    Ok(())
}

/// v1 の controller のファイルに書く (Linux の cpu_legacy_files の write_u64 は kstrtoull、write_s64 は kstrtoll)。根の
/// cpu.* は EINVAL (Linux の root_task_group は変えられない)
pub fn v1_write(id: u64, name: &str, text: &str) -> Result<(), i64> {
    let s = V1 | id;
    let g = get(s).ok_or(-ENODEV)?;
    let root = g.parent == 0;
    let cpu = |s: u64| if root { Err(crate::why::inval()) } else { cpu_of(s).map(|c| *c).ok_or(-ENODEV) };
    match name {
        "pids.max" => pids_max_write(s, text),
        // Linux の sched_group_set_shares: 2 から 262144 に寄せる
        "cpu.shares" => {
            let v = kstrtoull(text)?;
            cpu(s)?;
            set_shares(s, v)
        }
        "cpu.idle" => {
            let v = kstrtoll(text)?;
            cpu(s)?;
            if !(0..=1).contains(&v) {
                return Err(crate::why::inval());
            }
            let c = cpu_of(s).ok_or(-ENODEV)?;
            if c.idle != (v == 1) {
                c.idle = v == 1;
                c.shares = if c.idle { 3 } else { 1024 };
                sched::group_weight(c.g, c.shares as u32);
            }
            Ok(())
        }
        // Linux の tg_set_cfs_quota: 負は上限なし
        "cpu.cfs_quota_us" => {
            let v = kstrtoll(text)?;
            let c = cpu(s)?;
            set_bandwidth(s, c.period / 1000, u64::try_from(v).ok(), c.burst / 1000)
        }
        "cpu.cfs_period_us" => {
            let v = kstrtoull(text)?;
            let c = cpu(s)?;
            set_bandwidth(s, v, c.quota.map(|q| q / 1000), c.burst / 1000)
        }
        "cpu.cfs_burst_us" => {
            let v = kstrtoull(text)?;
            let c = cpu(s)?;
            set_bandwidth(s, c.period / 1000, c.quota.map(|q| q / 1000), v)
        }
        // Linux の cpuusage_write: 0 だけ (CPU ごとの数を 0 に。根はシステムぜんたいなので変えない)
        "cpuacct.usage" => {
            if kstrtoull(text)? != 0 {
                return Err(crate::why::inval());
            }
            if let Some(a) = ACCT.get().get_mut(&s).filter(|_| !root) {
                a.cpu = [(0, 0); crate::smp::MAXCPU];
            }
            Ok(())
        }
        _ if name.starts_with("memory.") || name == "cgroup.event_control" => mem_v1_write(s, g.mem, root, name, text),
        "blkio.prio.class" => io_prio_write(&mut g.io_conf, text),
        _ => blkio_write(g.io, name, text),
    }
}

// ---- v1 の memory (Linux の mm/memcontrol-v1.c) ----

/// v1 の memory の入れもので、消したもの (rmdir、木を消した): charge したページがなくなるまで残す (sweep が空ける)
static V1_MEM_DYING: Bkl<Vec<u16>> = Bkl::new(Vec::new());

/// v1 の cgroup id に memory の入れものを作る (mkdir: 親の入れものの下に。根の影は持たない)
fn mem_v1_create(id: u64) {
    let up = get(id).and_then(|g| get(g.parent)).map_or(0, |p| p.mem);
    let Some(s) = mem_slot(up, id) else {
        crate::println!("cgroup: no room for another memory cgroup");
        return;
    };
    if let Some(m) = crate::memcg::get(s) {
        m.v1.store(true, Ordering::Relaxed);
    }
    if let Some(g) = get(id) {
        g.mem = s;
    }
}

/// v1 の cgroup id の memory の入れものを使わなくする (rmdir、木を消した)。ページがなくなるまで残る
fn mem_v1_destroy(id: u64) {
    let Some(g) = get(id).filter(|g| g.mem != 0) else { return };
    mem_events_gone(g.mem);
    crate::memcg::offline(g.mem);
    V1_MEM_DYING.get().push(g.mem);
    g.mem = 0;
    oom_recover();
}

/// 一度だけ kmsg に (Linux の pr_warn_once: 使わなくなっていくファイル)
fn warn_once(done: &AtomicBool, text: &str) {
    if !done.swap(true, Ordering::Relaxed) {
        crate::println!("{}", text);
    }
}

/// v1 の memory.stat の数 (Linux の memcg1_stats、memcg1_events と LRU の 5 つ): cache、rss、shmem、mapped_file、dirty、
/// writeback、workingset_refault_anon、workingset_refault_file、swap、swapcached (ページ)、pgpgin、pgpgout、pgfault、
/// pgmajfault (回数)、inactive_anon、active_anon、inactive_file、active_file、unevictable (ページ)。子孫のものもふくむ
const V1_STAT: [&str; 19] = [
    "cache",
    "rss",
    "shmem",
    "mapped_file",
    "dirty",
    "writeback",
    "workingset_refault_anon",
    "workingset_refault_file",
    "swap",
    "swapcached",
    "pgpgin",
    "pgpgout",
    "pgfault",
    "pgmajfault",
    "inactive_anon",
    "active_anon",
    "inactive_file",
    "active_file",
    "unevictable",
];

fn v1_counts(m: &crate::memcg::Memcg) -> [i64; 19] {
    use crate::memcg::*;
    let st = |i: usize| m.stat[i].load(Ordering::Relaxed).max(0);
    let vm = |i: usize| m.vm[i].load(Ordering::Relaxed) as i64;
    let (anon, file, shmem) = (st(S_ANON), st(S_FILE), st(S_SHMEM));
    let swap = m.swap.load(Ordering::Relaxed) as i64;
    [file, anon, shmem, 0, 0, 0, 0, vm(V_WS_REFAULT), swap, 0, vm(V_PGPGIN), vm(V_PGPGOUT), vm(V_PGFAULT), vm(V_PGMAJFAULT), anon + shmem, 0, (file - shmem).max(0), 0, 0]
}

/// 根の数 (システムぜんたい。回数は子の入れもののもの)
fn v1_root_counts() -> [i64; 19] {
    let r = root_pages();
    let swap = crate::vm::swap_totals();
    let mut ev = [0i64; 19];
    for k in crate::memcg::kids(0) {
        let c = v1_counts(k);
        for i in 10..14 {
            ev[i] += c[i];
        }
    }
    let (anon, file, shmem) = (r.anon as i64, r.file as i64, r.shmem as i64);
    [file, anon, shmem, 0, 0, 0, 0, crate::workingset::totals()[0] as i64, (swap.0 - swap.1) as i64, 0, ev[10], ev[11], ev[12], ev[13], anon + shmem, 0, (file - shmem).max(0), 0, 0]
}

/// v1 の memory.stat (Linux の memcg1_stat_format): その入れものだけの数 (子の入れもののものを引く)、hierarchical_memory_limit
/// と hierarchical_memsw_limit (祖先までの上限のいちばん小さいもの)、total_ のついた子孫もの。ページはバイトで
fn mem_v1_stat(s: u16, root: bool) -> Result<String, i64> {
    use crate::memcg;
    let total = if root { v1_root_counts() } else { v1_counts(memcg::get(s).ok_or(-ENODEV)?) };
    let mut local = total;
    for k in memcg::kids(s) {
        let c = v1_counts(k);
        for i in 0..local.len() {
            local[i] -= c[i];
        }
    }
    let pg = crate::memlayout::PGSIZE as i64;
    let val = |i: usize, v: i64| if [6, 7, 10, 11, 12, 13].contains(&i) { v.max(0) } else { v.max(0) * pg };
    let mut t = String::new();
    for (i, k) in V1_STAT.iter().enumerate() {
        t += &format!("{} {}\n", k, val(i, local[i]));
    }
    let (mut mem, mut sw) = (memcg::MAX, memcg::MAX);
    for (_, m) in memcg::chain(s) {
        mem = mem.min(m.max.load(Ordering::Relaxed));
        sw = sw.min(m.memsw_max.load(Ordering::Relaxed));
    }
    t += &format!("hierarchical_memory_limit {}\nhierarchical_memsw_limit {}\n", mem * pg as u64, sw * pg as u64);
    for (i, k) in V1_STAT.iter().enumerate() {
        t += &format!("total_{} {}\n", k, val(i, total[i]));
    }
    Ok(t)
}

/// v1 の memory.* を読む (Linux の mem_cgroup_read_u64 ほか)。根は上限なし (数はシステムぜんたい: Linux の
/// mem_cgroup_usage の根は NR_FILE_PAGES + NR_ANON_MAPPED とスワップ)。書くだけのもの (force_empty、cgroup.event_control)
/// と pressure_level は EINVAL
fn mem_v1_read(s: u16, root: bool, name: &str) -> Result<String, i64> {
    use crate::memcg::{self, MAX};
    let m = if root { None } else { Some(memcg::get(s).ok_or(-ENODEV)?) };
    let ld = |a: &core::sync::atomic::AtomicU64| a.load(Ordering::Relaxed);
    let (usage, memsw, kmem) = match m {
        Some(m) => (ld(&m.usage), m.memsw(), m.stat[memcg::S_KERNEL].load(Ordering::Relaxed).max(0) as u64),
        None => {
            let r = root_pages();
            let sw = crate::vm::swap_totals();
            (r.anon + r.file, r.anon + r.file + (sw.0 - sw.1) as u64, r.kernel)
        }
    };
    let bytes = |v: u64| format!("{}\n", v * crate::memlayout::PGSIZE as u64);
    let num = |v: u64| format!("{}\n", v);
    Ok(match name {
        "memory.usage_in_bytes" => bytes(usage),
        "memory.memsw.usage_in_bytes" => bytes(memsw),
        "memory.kmem.usage_in_bytes" => bytes(kmem),
        "memory.max_usage_in_bytes" => bytes(m.map_or(usage, |m| ld(&m.watermark))),
        "memory.memsw.max_usage_in_bytes" => bytes(m.map_or(memsw, |m| ld(&m.memsw_wm))),
        "memory.kmem.max_usage_in_bytes" => bytes(m.map_or(kmem, |m| ld(&m.kmem_wm))),
        "memory.limit_in_bytes" => bytes(m.map_or(MAX, |m| ld(&m.max))),
        "memory.memsw.limit_in_bytes" => bytes(m.map_or(MAX, |m| ld(&m.memsw_max))),
        "memory.kmem.tcp.limit_in_bytes" => bytes(m.map_or(MAX, |m| ld(&m.tcp_max))),
        "memory.soft_limit_in_bytes" | "memory.kmem.limit_in_bytes" => bytes(MAX),
        "memory.kmem.tcp.usage_in_bytes" | "memory.kmem.tcp.max_usage_in_bytes" => bytes(0),
        "memory.failcnt" => num(m.map_or(0, |m| ld(&m.failcnt))),
        "memory.memsw.failcnt" => num(m.map_or(0, |m| ld(&m.memsw_failcnt))),
        "memory.kmem.failcnt" | "memory.kmem.tcp.failcnt" | "memory.move_charge_at_immigrate" => num(0),
        "memory.use_hierarchy" => num(1),
        "memory.swappiness" => num(m.map_or(crate::vm::SWAPPINESS.load(Ordering::Relaxed) as u64, |m| m.swappiness.load(Ordering::Relaxed) as u64)),
        "memory.oom_control" => format!(
            "oom_kill_disable {}\nunder_oom {}\noom_kill {}\n",
            m.is_some_and(|m| m.oom_kill_disable.load(Ordering::Relaxed)) as u8,
            m.is_some_and(|m| m.under_oom.load(Ordering::Relaxed) > 0) as u8,
            m.map_or(0, |m| ld(&m.ev[memcg::E_OOM_KILL]))
        ),
        "memory.stat" => return mem_v1_stat(s, root),
        _ => return Err(crate::why::inval()),
    })
}

/// Linux の page_counter_memparse (前とうしろの空白をとってから): "-1" は max、ほかは memparse のバイトをページに
/// (切り捨て、max まで)。うしろに何か残れば EINVAL
fn memparse_v1(t: &str) -> Result<u64, i64> {
    if t == "-1" {
        return Ok(crate::memcg::MAX);
    }
    let (bytes, rest) = memparse(t);
    if !rest.is_empty() {
        return Err(crate::why::inval());
    }
    Ok((bytes / crate::memlayout::PGSIZE as u64).min(crate::memcg::MAX))
}

static WARN_SOFT: AtomicBool = AtomicBool::new(false);
static WARN_KMEM: AtomicBool = AtomicBool::new(false);
static WARN_TCP: AtomicBool = AtomicBool::new(false);
static WARN_HIER: AtomicBool = AtomicBool::new(false);
static WARN_MOVE: AtomicBool = AtomicBool::new(false);
static WARN_EMPTY: AtomicBool = AtomicBool::new(false);

/// v1 の memory.limit_in_bytes / memsw.limit_in_bytes を変える (Linux の mem_cgroup_resize_max): memory は memsw を
/// こえられず、memsw は memory より小さくできない (EINVAL)。使っているものが多ければ回収し (memsw なら無名のページは
/// 追い出さない)、空かなければ EBUSY。シグナルが来たら EINTR。上げたら oom_kill_disable で待っているものを起こす
fn mem_v1_resize(id: u64, s: u16, v: u64, memsw: bool) -> Result<(), i64> {
    let m = crate::memcg::get(s).ok_or(-ENODEV)?;
    let mut enlarge = false;
    loop {
        if crate::signal::deliverable(proc::current()) {
            return Err(-crate::proc::EINTR);
        }
        let (lim, other) = if memsw { (&m.memsw_max, &m.max) } else { (&m.max, &m.memsw_max) };
        let ok = if memsw { v >= other.load(Ordering::Relaxed) } else { v <= other.load(Ordering::Relaxed) };
        if !ok {
            return Err(crate::why::inval());
        }
        if v > lim.load(Ordering::Relaxed) {
            enlarge = true;
        }
        let used = if memsw { m.memsw() } else { m.usage.load(Ordering::Relaxed) };
        if used <= v {
            lim.store(v, Ordering::Relaxed);
            break;
        }
        if get(id).is_none_or(|g| g.mem != s) {
            return Err(-ENODEV);
        }
        let anon = !memsw && crate::memcg::may_swap(s);
        if mem_reclaim_as(s, 1, false, anon) == 0 {
            return Err(-EBUSY);
        }
    }
    if enlarge {
        oom_recover();
    }
    Ok(())
}

/// v1 の memory.* に書く (Linux の mem_cgroup_write、mem_cgroup_reset と write_u64 のもの: kstrtoull)。根の上限と
/// oom_control と force_empty は EINVAL。soft_limit と kmem.limit は読むだけで変えない
fn mem_v1_write(id: u64, s: u16, root: bool, name: &str, text: &str) -> Result<(), i64> {
    use crate::memcg;
    let m = if root { None } else { Some(memcg::get(s).ok_or(-ENODEV)?) };
    let set = |f: fn(&memcg::Memcg) -> (&core::sync::atomic::AtomicU64, u64)| {
        if let Some(m) = m {
            let (a, v) = f(m);
            a.store(v, Ordering::Relaxed);
        }
        Ok(())
    };
    match name {
        "memory.limit_in_bytes"
        | "memory.memsw.limit_in_bytes"
        | "memory.kmem.limit_in_bytes"
        | "memory.kmem.tcp.limit_in_bytes"
        | "memory.soft_limit_in_bytes" => {
            let v = memparse_v1(text.trim())?;
            match (name, m) {
                ("memory.soft_limit_in_bytes", _) => {
                    warn_once(
                        &WARN_SOFT,
                        "soft_limit_in_bytes is deprecated and will be removed. Please report your usecase to linux-mm@kvack.org if you depend on this functionality.",
                    );
                    Ok(())
                }
                (_, None) => Err(crate::why::inval()),
                ("memory.limit_in_bytes", _) => mem_v1_resize(id, s, v, false),
                ("memory.memsw.limit_in_bytes", _) => mem_v1_resize(id, s, v, true),
                ("memory.kmem.limit_in_bytes", _) => {
                    warn_once(
                        &WARN_KMEM,
                        "kmem.limit_in_bytes is deprecated and will be removed. Writing any value to this file has no effect. Please report your usecase to linux-mm@kvack.org if you depend on this functionality.",
                    );
                    Ok(())
                }
                (_, Some(m)) => {
                    warn_once(
                        &WARN_TCP,
                        "kmem.tcp.limit_in_bytes is deprecated and will be removed. Please report your usecase to linux-mm@kvack.org if you depend on this functionality.",
                    );
                    m.tcp_max.store(v, Ordering::Relaxed);
                    Ok(())
                }
            }
        }
        // いちばん多かったときを今の数に、上限に当たった数を 0 に (Linux の mem_cgroup_reset: 書いたものは見ない)
        "memory.max_usage_in_bytes" => set(|m| (&m.watermark, m.usage.load(Ordering::Relaxed))),
        "memory.memsw.max_usage_in_bytes" => set(|m| (&m.memsw_wm, m.memsw())),
        "memory.kmem.max_usage_in_bytes" => set(|m| (&m.kmem_wm, m.stat[memcg::S_KERNEL].load(Ordering::Relaxed).max(0) as u64)),
        "memory.failcnt" => set(|m| (&m.failcnt, 0)),
        "memory.memsw.failcnt" => set(|m| (&m.memsw_failcnt, 0)),
        "memory.kmem.failcnt" | "memory.kmem.tcp.failcnt" | "memory.kmem.tcp.max_usage_in_bytes" => Ok(()),
        // Linux の mem_cgroup_force_empty: 中を回収する (空かないことが 16 回まで)
        "memory.force_empty" => {
            let m = m.ok_or_else(crate::why::inval)?;
            warn_once(&WARN_EMPTY, "memory.force_empty is deprecated and will be removed. Let us know if it is needed in your usecase at linux-mm@kvack.org");
            let mut retries = MAX_RECLAIM_RETRIES;
            while retries > 0 && m.usage.load(Ordering::Relaxed) > 0 {
                if crate::signal::deliverable(proc::current()) {
                    return Err(-crate::proc::EINTR);
                }
                if mem_reclaim(s, 1, false) == 0 {
                    retries -= 1;
                }
            }
            Ok(())
        }
        "memory.use_hierarchy" => {
            if kstrtoull(text)? == 1 {
                return Ok(());
            }
            warn_once(&WARN_HIER, "Non-hierarchical mode is deprecated. Please report your usecase to linux-mm@kvack.org if you depend on this functionality.");
            Err(crate::why::inval())
        }
        "memory.move_charge_at_immigrate" => {
            warn_once(
                &WARN_MOVE,
                "Cgroup memory moving (move_charge_at_immigrate) is deprecated. Please report your usecase to linux-mm@kvack.org if you depend on this functionality.",
            );
            if kstrtoull(text)? != 0 {
                return Err(crate::why::inval());
            }
            Ok(())
        }
        // 200 まで (Linux の MAX_SWAPPINESS)。根は vm.swappiness
        "memory.swappiness" => {
            let v = kstrtoull(text)?;
            if v > 200 {
                return Err(crate::why::inval());
            }
            match m {
                Some(m) => m.swappiness.store(v as u32, Ordering::Relaxed),
                None => crate::vm::SWAPPINESS.store(v as usize, Ordering::Relaxed),
            }
            Ok(())
        }
        "memory.oom_control" => {
            let v = kstrtoull(text)?;
            let m = m.filter(|_| v <= 1).ok_or_else(crate::why::inval)?;
            m.oom_kill_disable.store(v == 1, Ordering::Relaxed);
            if v == 0 {
                oom_recover();
            }
            Ok(())
        }
        "cgroup.event_control" => mem_event_control(id & !V1, s, text),
        _ => Err(crate::why::inval()),
    }
}

// ---- v1 の cgroup.event_control (Linux の mm/memcontrol-v1.c: memcg_write_event_control と、しきい値、OOM、vmpressure
// の知らせ) ----

/// 知らせの種類
#[derive(Clone, Copy, PartialEq)]
enum MemEv {
    /// memory.usage_in_bytes のしきい値 (ページ)
    Usage(u64),
    /// memory.memsw.usage_in_bytes のしきい値 (ページ)
    Memsw(u64),
    /// memory.oom_control
    Oom,
    /// memory.pressure_level: level (0 low、1 medium、2 critical) と mode (0 default、1 hierarchy、2 local)
    Pressure(u8, u8),
}

/// 足した知らせ (Linux の mem_cgroup_event)。eventfd は弱く持つ: 閉じたら消えたものとする (Linux は EPOLLHUP で外す)
struct MemEvent {
    /// 入れもの (0 は根)
    slot: u16,
    ev: MemEv,
    efd: Weak<crate::cell::RefCell<crate::epoll::EventFd>>,
}

static MEM_EVENTS: Bkl<Vec<MemEvent>> = Bkl::new(Vec::new());
/// しきい値を最後に見たときの usage と memsw (入れものごと: Linux の current_threshold を決めた usage)
static THR_LAST: Bkl<BTreeMap<u16, (u64, u64)>> = Bkl::new(BTreeMap::new());
/// pressure の窓: 入れものごとの、まだ知らせていない回収で見たページと空けたページ (Linux の tree_scanned と
/// tree_reclaimed)
static PRESSURE: Bkl<BTreeMap<u16, (u64, u64)>> = Bkl::new(BTreeMap::new());
/// Linux の vmpressure_win (SWAP_CLUSTER_MAX * 16 ページ)
const PRESSURE_WIN: u64 = 512;
static WARN_OOMCTL: AtomicBool = AtomicBool::new(false);
static WARN_PRESSURE: AtomicBool = AtomicBool::new(false);

fn ev_signal(e: &MemEvent) {
    if let Some(r) = e.efd.upgrade() {
        crate::epoll::signal(&r);
    }
}

/// Linux の simple_strtoul (base 10): 頭の数字だけ (なければ 0)。(値, のこり)
fn strtoul10(s: &str) -> (u64, &str) {
    let n = s.bytes().take_while(u8::is_ascii_digit).count();
    (s.as_bytes()[..n].iter().fold(0u64, |v, d| v.wrapping_mul(10).wrapping_add((d - b'0') as u64)), &s[n..])
}

/// cgroup.event_control に "EFD CFD ARGS" を書く (Linux の memcg_write_event_control: 前後の空白をのぞき、数は
/// simple_strtoul)。形がちがえば EINVAL、EFD が開いていなければ EBADF、eventfd でなければ EINVAL、CFD が開いて
/// いなければ EBADF、読めなければそのしくじり、v1 の cgroup のファイルでない・知らせのない名前・ほかの cgroup のものは
/// EINVAL。ARGS は、しきい値 (memparse: -1 は max。ページにきりすて) か、pressure_level の "level[,mode]" (19 字まで)。
/// OOM の ARGS は見ない
fn mem_event_control(id: u64, s: u16, text: &str) -> Result<(), i64> {
    let inval = crate::why::inval;
    let buf = text.trim_matches(|c: char| c.is_ascii_whitespace() || c == '\x0b');
    let (efd, rest) = strtoul10(buf);
    let rest = rest.strip_prefix(' ').ok_or_else(inval)?;
    let (cfd, rest) = strtoul10(rest);
    let args = if rest.is_empty() { "" } else { rest.strip_prefix(' ').ok_or_else(inval)? };
    let me = proc::current();
    let ef = me.files().get(efd as u32 as u64).cloned().ok_or(-EBADF)?;
    let e = ef.borrow().kind.ops::<crate::epoll::EventFdFile>().ok_or_else(inval)?.0.clone();
    let cf = me.files().get(cfd as u32 as u64).cloned().ok_or(-EBADF)?;
    let ino = match &cf.borrow().kind {
        crate::file::Kind::Inode(i, _) => Some(i.clone()),
        _ => None,
    };
    if let Some(i) = &ino {
        may(i, &i.meta(), crate::cred::current(), crate::cred::R)?;
    }
    let (cid, name) = ino.as_ref().and_then(crate::cgroup1::file_of).ok_or_else(inval)?;
    let ev = match name {
        "memory.usage_in_bytes" => MemEv::Usage(0),
        "memory.memsw.usage_in_bytes" => MemEv::Memsw(0),
        "memory.oom_control" => {
            warn_once(
                &WARN_OOMCTL,
                "oom_control is deprecated and will be removed. Please report your usecase to linux-mm@kvack.org if you depend on this functionality.",
            );
            MemEv::Oom
        }
        "memory.pressure_level" => {
            warn_once(
                &WARN_PRESSURE,
                "pressure_level is deprecated and will be removed. Please report your usecase to linux-mm@kvack.org if you depend on this functionality.",
            );
            MemEv::Pressure(0, 0)
        }
        _ => return Err(inval()),
    };
    // 同じ cgroup のファイル (Linux の css_tryget_online_from_dir と比べる)
    if cid != id {
        return Err(inval());
    }
    let ev = match ev {
        MemEv::Usage(_) => MemEv::Usage(memparse_v1(args)?),
        MemEv::Memsw(_) => MemEv::Memsw(memparse_v1(args)?),
        MemEv::Pressure(..) => pressure_args(args)?,
        MemEv::Oom => MemEv::Oom,
    };
    let thr = matches!(ev, MemEv::Usage(_) | MemEv::Memsw(_));
    // しきい値: 足す前に、もうこえたものに知らせる (Linux の __mem_cgroup_usage_register_event)
    if thr {
        thr_check(s);
    }
    MEM_EVENTS.get().retain(|e| e.efd.strong_count() > 0);
    let new = MemEvent { slot: s, ev, efd: Rc::downgrade(&e) };
    // OOM で待っているところに足したら、すぐ知らせる (Linux の mem_cgroup_oom_register_event)
    if ev == MemEv::Oom && crate::memcg::get(s).is_some_and(|m| m.under_oom.load(Ordering::Relaxed) > 0) {
        ev_signal(&new);
    }
    MEM_EVENTS.get().push(new);
    if thr {
        let last = THR_LAST.get().get(&s).copied().unwrap_or_default();
        thr_window(s, last);
    }
    Ok(())
}

/// pressure_level の ARGS: "level[,mode]" (Linux の vmpressure_register_event: 19 字までを ',' で分けて、ちょうど同じ
/// 名前。3 つめからは見ない)
fn pressure_args(args: &str) -> Result<MemEv, i64> {
    let a = &args.as_bytes()[..args.len().min(19)];
    let mut it = a.split(|&c| c == b',');
    let level = match it.next() {
        Some(b"low") => 0,
        Some(b"medium") => 1,
        Some(b"critical") => 2,
        _ => return Err(crate::why::inval()),
    };
    let mode = match it.next() {
        None | Some(b"default") => 0,
        Some(b"hierarchy") => 1,
        Some(b"local") => 2,
        _ => return Err(crate::why::inval()),
    };
    Ok(MemEv::Pressure(level, mode))
}

/// 入れもの s の、前に見たときからこえたしきい値 (上へも下へも) に知らせて、窓を置きなおす (Linux の
/// __mem_cgroup_threshold)
fn thr_check(s: u16) {
    let Some(now) = thr_usage(s) else { return };
    let last = THR_LAST.get().insert(s, now).unwrap_or(now);
    for e in MEM_EVENTS.get().iter().filter(|e| e.slot == s) {
        let (t, a, b) = match e.ev {
            MemEv::Usage(t) => (t, last.0, now.0),
            MemEv::Memsw(t) => (t, last.1, now.1),
            _ => continue,
        };
        if (t <= a) != (t <= b) {
            ev_signal(e);
        }
    }
    thr_window(s, now);
}

/// しきい値とくらべる入れもの s の (usage, memsw) (ページ)。根はシステムぜんたい (mem_v1_read と同じ)
fn thr_usage(s: u16) -> Option<(u64, u64)> {
    if s == 0 {
        let (r, sw) = (root_pages(), crate::vm::swap_totals());
        return Some((r.anon + r.file, r.anon + r.file + (sw.0 - sw.1) as u64));
    }
    crate::memcg::get(s).map(|m| (m.usage.load(Ordering::Relaxed), m.memsw()))
}

/// 入れもの s のしきい値の窓を、last (usage, memsw) をはさむように置く: 下は last 以下のいちばん大きいしきい値、上は
/// last より大きいいちばん小さいしきい値 (なければ 0 と上なし)。しきい値がなければ見ない。根は窓でなく、ページの出入り
/// 128 ごとに見る (memcg.rs の ROOT_WATCH)
fn thr_window(s: u16, last: (u64, u64)) {
    let (mut thr, mut msw, mut any) = ((0, u64::MAX), (0, u64::MAX), false);
    for e in MEM_EVENTS.get().iter().filter(|e| e.slot == s && e.efd.strong_count() > 0) {
        let (t, w, l) = match e.ev {
            MemEv::Usage(t) => (t, &mut thr, last.0),
            MemEv::Memsw(t) => (t, &mut msw, last.1),
            _ => continue,
        };
        any = true;
        if t <= l {
            w.0 = w.0.max(t);
        } else {
            w.1 = w.1.min(t);
        }
    }
    if s == 0 {
        crate::memcg::ROOT_WATCH.store(any, Ordering::Relaxed);
    } else if let Some(m) = crate::memcg::get(s) {
        m.set_window(any, thr, msw);
    }
}

/// memcg.rs の events_due (ユーザーから大きなロックの道へ入ったところ): しきい値の窓を出た入れものと、ページの出入りが
/// 128 になった根の、こえたしきい値に知らせる (Linux の mem_cgroup_threshold は charge のその場で)。閉じた eventfd の
/// 知らせは外す
pub fn mem_thresholds() {
    MEM_EVENTS.get().retain(|e| e.efd.strong_count() > 0);
    let mut due: Vec<u16> =
        THR_LAST.get().keys().copied().filter(|&s| crate::memcg::get(s).is_some_and(|m| m.thr_due.swap(false, Ordering::Relaxed))).collect();
    if crate::memcg::ROOT_DUE.swap(false, Ordering::Relaxed) && THR_LAST.get().contains_key(&0) {
        due.push(0);
    }
    for s in due {
        thr_check(s);
    }
}

/// OOM になった入れもの over とその子孫の memory.oom_control の知らせ (Linux の mem_cgroup_oom_notify: 祖先には
/// 知らせない)
fn mem_oom_notify(over: u16) {
    if !MEM_EVENTS.get().iter().any(|e| e.ev == MemEv::Oom) {
        return;
    }
    let sub: Vec<u16> = crate::memcg::subtree(over).collect();
    for e in MEM_EVENTS.get().iter().filter(|e| e.ev == MemEv::Oom && sub.contains(&e.slot)) {
        ev_signal(e);
    }
}

/// Linux の vmpressure_calc_level: 見たページのうち空けられなかった割合が 95 % 以上は critical、60 % 以上は medium、
/// ほかは low
fn pressure_level(scanned: u64, reclaimed: u64) -> u8 {
    let mut p = 0;
    if reclaimed < scanned {
        let scale = scanned + reclaimed;
        p = (scale - reclaimed * scale / scanned) * 100 / scale;
    }
    if p >= 95 {
        2
    } else if p >= 60 {
        1
    } else {
        0
    }
}

/// 入れもの s の回収で scanned ページを見て reclaimed ページを空けた (Linux の vmpressure の木のもの)。窓 (512 ページ)
/// になったら level を出して、s から根へ pressure_level の知らせに (Linux の vmpressure_work_fn と vmpressure_event: 祖先の
/// local は知らせない。どこかで知らせたら、その上の default は知らせない。level より上のものは知らせない)
fn mem_pressure(s: u16, scanned: u64, reclaimed: u64) {
    if !MEM_EVENTS.get().iter().any(|e| matches!(e.ev, MemEv::Pressure(..))) {
        return;
    }
    let w = PRESSURE.get().entry(s).or_insert((0, 0));
    w.0 += scanned;
    w.1 += reclaimed;
    if w.0 < PRESSURE_WIN {
        return;
    }
    let (sc, re) = core::mem::take(w);
    let level = pressure_level(sc, re);
    let mut up: Vec<u16> = crate::memcg::chain(s).map(|(c, _)| c).collect();
    up.push(0);
    let (mut ancestor, mut signalled) = (false, false);
    for c in up {
        let mut sent = false;
        for e in MEM_EVENTS.get().iter().filter(|e| e.slot == c) {
            let MemEv::Pressure(lv, mode) = e.ev else { continue };
            if (ancestor && mode == 2) || (signalled && mode == 0) || level < lv {
                continue;
            }
            ev_signal(e);
            sent = true;
        }
        signalled |= sent;
        ancestor = true;
    }
}

/// 消した入れもの s の知らせを、みな 1 つずつ知らせて外す (Linux の memcg1_css_offline と memcg_event_remove: しきい値は
/// 外す前にもう一度見る)
fn mem_events_gone(s: u16) {
    if THR_LAST.get().contains_key(&s) {
        thr_check(s);
    }
    THR_LAST.get().remove(&s);
    PRESSURE.get().remove(&s);
    MEM_EVENTS.get().retain(|e| {
        if e.slot != s {
            return true;
        }
        ev_signal(e);
        false
    });
    if let Some(m) = crate::memcg::get(s) {
        m.set_window(false, (0, u64::MAX), (0, u64::MAX));
    }
}

// ---- /proc と /sys に見せるもの ----

/// /proc/PID/cgroup (Linux の proc_cgroup_show): "0::パス"。パスは読む人の cgroup の namespace の根から。消した cgroup に
/// いるゾンビは " (deleted)"。cgroup2 をかぶせたことがなければ空
pub fn proc_text(p: &proc::Proc) -> String {
    if !VISIBLE.load(Ordering::Relaxed) {
        return String::new();
    }
    let from = proc::current().cred.ns.cgroup_root();
    let dead = get(p.cgroup).is_some_and(|g| g.dead);
    format!("0::{}{}\n", path_from(p.cgroup, from), if dead { " (deleted)" } else { "" })
}

/// /proc/cgroups (Linux の proc_cgroupstats_show): v1 にもある controller ごとに (v1 の名前: io は blkio)、木の番号 (v2 の
/// 木は 0)、cgroup の数 (根と、消してもまだ残っているものをふくむ)、使えるか
pub fn proc_cgroups() -> String {
    let n = tree().len();
    let mut s = String::from("#subsys_name\thierarchy\tnum_cgroups\tenabled\n");
    for (name, bit) in [("cpu", C_CPU), ("cpuacct", C_CPUACCT), ("blkio", C_IO), ("memory", C_MEMORY), ("pids", C_PIDS)] {
        // v1 の木へ移したものは、その木の番号と cgroup の数 (Linux の ss->root の hierarchy_id と nr_cgrps)
        let (h, c) = match BOUND.get().iter().find(|b| b.1 & bit != 0) {
            Some(&(hid, _, _)) => (hid, V1MAP.get().values().filter(|g| g.hid == hid).count()),
            None => (0, n),
        };
        s += &format!("{}\t{}\t{}\t1\n", name, h, c);
    }
    s
}

/// /sys/kernel/cgroup/delegate (任せてよいファイル: Linux の CFTYPE_NS_DELEGATABLE のもの)
pub fn delegate_text() -> &'static str {
    "cgroup.procs\ncgroup.threads\ncgroup.subtree_control\nmemory.oom.group\nmemory.reclaim\n"
}

/// /sys/kernel/cgroup/features (マウントのオプションの名前)
pub fn features_text() -> &'static str {
    "nsdelegate\nfavordynmods\nmemory_localevents\nmemory_recursiveprot\nmemory_hugetlb_accounting\npids_localevents\n"
}

// ---- マウント ----

/// mount -t cgroup2 (Linux の cgroup2 の get_tree と parse_param): 根はいまの cgroup の namespace の根。オプションは
/// nsdelegate、pids_localevents、memory_localevents (memory.events を events.local のように) と、受けて見せるだけの
/// memory_recursiveprot、memory_hugetlb_accounting (favordynmods は受けるだけ)。知らないものは EINVAL
/// ("cgroup2: Unknown parameter")
pub fn mount(data: &str) -> Result<InodeRef, i64> {
    let mut deleg = None;
    let mut local = false;
    let (mut mlocal, mut rprot, mut hugetlb) = (false, false, false);
    for o in data.split(',').filter(|o| !o.is_empty()) {
        match o {
            "nsdelegate" => deleg = Some(true),
            "pids_localevents" => local = true,
            "memory_localevents" => mlocal = true,
            "memory_recursiveprot" => rprot = true,
            "memory_hugetlb_accounting" => hugetlb = true,
            "favordynmods" => {}
            _ => {
                crate::println!("cgroup2: Unknown parameter '{}'", o.split('=').next().unwrap_or(o));
                return Err(crate::why::inval());
            }
        }
    }
    crate::ns::may_mount(proc::current().cred.ns.cgroup.as_ref().map(|n| &n.own))?;
    // はじめの namespace でかぶせたときだけ変えられる (Linux の apply_cgroup_root_flags と同じく、中からは見ない)。
    // nsdelegate は書いたときだけ立て、pids_localevents はかぶせるたびにそのとおりに (Linux はどちらもかぶせるたび)
    if proc::current().cred.ns.cgroup.is_none() {
        if let Some(d) = deleg {
            NS_DELEGATE.store(d, Ordering::Relaxed);
        }
        PIDS_LOCAL.store(local, Ordering::Relaxed);
        crate::memcg::LOCAL_EVENTS.store(mlocal, Ordering::Relaxed);
        let mut o = String::new();
        if NS_DELEGATE.load(Ordering::Relaxed) {
            o.push_str(",nsdelegate");
        }
        // Linux の cgroup_show_options の順
        for (on, name) in [(mlocal, ",memory_localevents"), (rprot, ",memory_recursiveprot"), (hugetlb, ",memory_hugetlb_accounting"), (local, ",pids_localevents")] {
            if on {
                o.push_str(name);
            }
        }
        set_fs_opts(fs_id(), o);
    }
    VISIBLE.store(true, Ordering::Relaxed);
    let root = proc::current().cred.ns.cgroup_root();
    Ok(Rc::new(CgInode::new(Node::Dir(root))))
}

// ---- 移す ----

/// いまの人が src から dst へ移してよいか (Linux の cgroup_attach_permissions): 共通の祖先の cgroup.procs に書けるか
/// (EACCES)、nsdelegate なら両方が自分の namespace の中か (ENOENT)、行き先がタスクを持てるか (vet_dst: EOPNOTSUPP か
/// EBUSY)、スレッドだけなら同じ domain (threaded の subtree) の中か (EOPNOTSUPP)
fn may_attach(src: u64, dst: u64, threadgroup: bool) -> Result<(), i64> {
    let com = common(src, dst);
    let a = get(com).ok_or(-ENOENT)?.files[F_PROCS as usize];
    crate::cred::current().check(&Meta { ino: 0, mode: a.mode, nlink: 1, uid: a.uid, gid: a.gid, size: 0, rdev: 0, blocks: 0, mtime: 0, ctime: 0, atime: 0, btime: None }, crate::cred::W)?;
    if NS_DELEGATE.load(Ordering::Relaxed) {
        let r = proc::current().cred.ns.cgroup_root();
        if !descends(src, r) || !descends(dst, r) {
            return Err(-ENOENT);
        }
    }
    vet_dst(dst)?;
    if !threadgroup && dom(src) != dom(dst) {
        return Err(-EOPNOTSUPP);
    }
    Ok(())
}

/// clone3 の CLONE_INTO_CGROUP (Linux の cgroup_css_set_fork): fd が cgroup2 のディレクトリでなければ EBADF、消したもの
/// なら ENODEV、移してよいか (may_attach)。答えはその番号と、そこが凍っているか (子ははじめから凍る)
pub fn into_cgroup(fd: i64, threadgroup: bool) -> Result<(u64, bool), i64> {
    let f = proc::current().files().get(fd as u64).cloned().ok_or(-EBADF)?;
    let b = f.borrow();
    let crate::file::Kind::Inode(ino, _) = &b.kind else { return Err(-EBADF) };
    let Some(Node::Dir(id)) = ino.as_any().downcast_ref::<CgInode>().map(|c| c.node) else { return Err(-EBADF) };
    live_cg(id)?;
    may_attach(proc::current().cgroup, id, threadgroup)?;
    Ok((id, freezing(id)))
}

/// Linux の kstrtoint (base 0: 0x は 16 進、0 から始まれば 8 進。終わりの改行 1 つはよい)
pub fn kstrtoint(s: &str) -> Option<i32> {
    let s = s.strip_suffix('\n').unwrap_or(s);
    let (neg, s) = match s.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, s.strip_prefix('+').unwrap_or(s)),
    };
    let (radix, d) = if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        (16, h)
    } else if s.len() > 1 && s.starts_with('0') {
        (8, &s[1..])
    } else {
        (10, s)
    };
    if d.is_empty() {
        return None;
    }
    let v = i64::from_str_radix(d, radix).ok()?;
    let v = if neg { -v } else { v };
    i32::try_from(v).ok()
}

/// cgroup.procs と cgroup.threads に書く (Linux の __cgroup_procs_write)
fn procs_write(dst: u64, text: &str, threadgroup: bool) -> Result<(), i64> {
    live_cg(dst)?;
    let pid = kstrtoint(text.trim()).filter(|&p| p >= 0).ok_or_else(crate::why::inval)?;
    let t: &proc::Proc = if pid == 0 {
        proc::current()
    } else {
        let g = crate::ns::to_global(pid as u32).ok_or(-ESRCH)?;
        proc::find_any(g).ok_or(-ESRCH)?
    };
    let t: &proc::Proc = if threadgroup && !t.is_leader() { proc::find_leader_any(t.tgid).map_or(t, |l| &*l) } else { t };
    if t.kthread {
        return Err(crate::why::inval());
    }
    let src = t.cgroup;
    let (tgid, tid) = (t.tgid, t.pid);
    may_attach(src, dst, threadgroup)?;
    // 終わりかけ (ゾンビ) のものは移さない (Linux の cgroup_migrate_add_task は PF_EXITING を外す)。行き先が凍って
    // いれば凍らせ、そうでなければとかす (Linux の cgroup_freezer_migrate_task)
    let on = freezing(dst);
    let pick = |p: &proc::Proc| (if threadgroup { p.tgid == tgid } else { p.pid == tid }) && p.state != State::Unused && p.state != State::Zombie;
    // pids の数は移るものについていく (上限は見ない。peak は Linux の pids_can_attach のとおり)。スレッドは threaded の
    // subtree の中で、ちがう cgroup にいることがある。もう行き先にいるものは移らない
    // Linux はリーダーからスレッドの順にたどり、もとの cgroup (css_set) が出てきた順のまとまりごとに数える
    let mut ts: Vec<(bool, u32, u64)> = proc::group(tgid).filter(|p| pick(p) && p.cgroup != dst).map(|p| (!p.is_leader(), p.pid, p.cgroup)).collect();
    crate::sort::heap(&mut ts);
    let mut from: Vec<u64> = Vec::new();
    for &(_, _, c) in &ts {
        if !from.contains(&c) {
            from.push(c);
        }
    }
    let srcs: Vec<u64> = from.iter().flat_map(|&c| core::iter::repeat_n(eff(c), ts.iter().filter(|t| t.2 == c).count())).collect();
    migrate_peaks(&srcs, eff(dst));
    for p in proc::group(tgid) {
        if pick(p) {
            p.join_cgroup(dst);
            proc::set_freezing(p, on);
            // memory の入れものも行き先のものに (charge したページはもとの入れもののまま: Linux の v2 と同じ)。走る順番の組も
            refresh(p);
            proc::regroup(p);
        }
    }
    crate::heap::renamed();
    sweep();
    changed(src);
    for c in from {
        changed(c);
    }
    changed(dst);
    // cpu.max で止めているところへ入った・出た
    if THROTTLED.load(Ordering::Relaxed) {
        proc::resched_running(cpu_throttled_task);
        proc::kick_runnable();
    }
    Ok(())
}

/// cgroup.kill に 1 (Linux の cgroup_kill): 中と子孫のプロセスみなに SIGKILL
fn kill(id: u64) {
    let tgids: Vec<u32> = inside(id).filter(|p| p.state != State::Zombie && p.is_leader()).map(|p| p.tgid).collect();
    for t in tgids {
        let _ = crate::signal::send_group(t, crate::signal::SIGKILL, crate::signal::SigInfo::from(crate::signal::SI_USER));
    }
}

/// mkdir の上限 (Linux の cgroup_check_hierarchy_limits): 親から根まで、子孫の数と深さ
fn limits_ok(parent: u64) -> bool {
    let mut c = parent;
    let mut level = 0;
    while let Some(g) = get(c) {
        if g.nr_desc as i64 >= g.max_desc as i64 || level >= g.max_depth {
            return false;
        }
        level += 1;
        c = g.parent;
    }
    true
}

// ---- 中身 ----

/// (ユーザー, カーネル, nice) の ns: いまいるプロセスと、片づけたもの (根はみなの CPU の時間: Linux の root_cgroup_cputime)
fn cputime(id: u64) -> (u64, u64, u64) {
    if id == ROOT {
        let (mut u, mut s) = (0, 0);
        for c in 0..crate::smp::online() {
            let (run, sys) = proc::cpu_times(c);
            u += run.saturating_sub(sys);
            s += sys;
        }
        let nice: u64 = proc::live().filter(|p| p.state != State::Unused && p.is_leader() && p.nice > 0).map(|p| proc::user_sys_ns(p, false).0).sum();
        return (u, s, nice);
    }
    let ids = subtree(id);
    let (mut u, mut s, mut n) = (0, 0, 0);
    for &c in &ids {
        let d = proc::cgroup_dead(c);
        u += d[0];
        s += d[1];
        n += d[2];
    }
    for p in inside(id).filter(|p| p.is_leader()) {
        let (pu, ps) = proc::user_sys_ns(p, false);
        u += pu;
        s += ps;
        if p.nice > 0 {
            n += pu;
        }
    }
    (u, s, n)
}

fn max_text(v: i32) -> String {
    if v == i32::MAX { String::from("max\n") } else { format!("{}\n", v) }
}

fn events_text(v: u64) -> String {
    format!("max {}\n", v)
}

fn content(id: u64, f: u8) -> Result<String, i64> {
    let g = get(id).ok_or(-ENODEV)?;
    // pids.*: -pids したあとに開いたままの fd は ENODEV (Linux の kernfs の消えたファイル)
    let pids = || g.pids.ok_or(-ENODEV);
    let local = PIDS_LOCAL.load(Ordering::Relaxed);
    Ok(match f {
        // Linux の cgroup_type_show
        F_TYPE => String::from(if threaded(id) {
            "threaded\n"
        } else if !valid_domain(id) {
            "domain invalid\n"
        } else if thread_root(id) {
            "domain threaded\n"
        } else {
            "domain\n"
        }),
        F_CONTROLLERS => mask_text(control(id)),
        F_SUBTREE => mask_text(g.subtree),
        // cpu.*: -cpu したあとに開いたままの fd は ENODEV
        F_CPU_WEIGHT => format!("{}\n", weight_to_cgroup(g.cpu.ok_or(-ENODEV)?.shares)),
        F_CPU_NICE => format!("{}\n", nice_of(g.cpu.ok_or(-ENODEV)?.shares)),
        F_CPU_IDLE => format!("{}\n", g.cpu.ok_or(-ENODEV)?.idle as u8),
        F_CPU_MAX => {
            let c = g.cpu.ok_or(-ENODEV)?;
            match c.quota {
                Some(q) => format!("{} {}\n", q / 1000, c.period / 1000),
                None => format!("max {}\n", c.period / 1000),
            }
        }
        F_CPU_BURST => format!("{}\n", g.cpu.ok_or(-ENODEV)?.burst / 1000),
        F_PIDS_MAX => {
            let m = pids()?.max;
            if m >= PIDS_MAX { String::from("max\n") } else { format!("{}\n", m) }
        }
        F_PIDS_CURRENT => {
            pids()?;
            format!("{}\n", count(id))
        }
        F_PIDS_PEAK => format!("{}\n", pids()?.peak),
        // io.stat: 根はディスクの読み書き (Linux の blkcg_fill_root_iostats)、ほかは入れもの (と子孫) が読み書きしたもの
        F_IO_STAT if id == ROOT => io_root_stat_text(),
        F_IO_COST_QOS => io_cost_qos_text(),
        F_IO_COST_MODEL => io_cost_model_text(),
        F_IO_STAT | F_IO_MAX | F_IO_LATENCY | F_IO_WEIGHT | F_IO_PRIO if id != ROOT && g.io == 0 => return Err(-ENODEV),
        F_IO_PRIO => format!("{}\n", PRIO_CLASS[g.io_conf.prio as usize]),
        F_IO_STAT => io_stat_text(g.io),
        F_IO_MAX => io_max_text(g.io),
        F_IO_LATENCY => io_latency_text(&g.io_conf),
        F_IO_WEIGHT => io_weight_text(&g.io_conf),
        F_MEM_STAT => mem_stat_text(id)?,
        // memory.*: -memory したあとに開いたままの fd は ENODEV
        F_MEM_CURRENT => format!("{}\n", memcg_of(id)?.usage.load(Ordering::Relaxed) * crate::memlayout::PGSIZE as u64),
        F_MEM_MIN => tunable_text(memcg_of(id)?.min.load(Ordering::Relaxed)),
        F_MEM_LOW => tunable_text(memcg_of(id)?.low.load(Ordering::Relaxed)),
        F_MEM_HIGH => tunable_text(memcg_of(id)?.high.load(Ordering::Relaxed)),
        F_MEM_MAX => tunable_text(memcg_of(id)?.max.load(Ordering::Relaxed)),
        F_MEM_EVENTS => mem_events_text(&memcg_of(id)?.ev),
        F_MEM_EVENTS_LOCAL => mem_events_text(&memcg_of(id)?.ev_local),
        F_MEM_OOM_GROUP => format!("{}\n", memcg_of(id)?.oom_group.load(Ordering::Relaxed) as u8),
        F_SWAP_CURRENT => format!("{}\n", memcg_of(id)?.swap.load(Ordering::Relaxed) * crate::memlayout::PGSIZE as u64),
        F_SWAP_HIGH => tunable_text(memcg_of(id)?.swap_high.load(Ordering::Relaxed)),
        F_SWAP_MAX => tunable_text(memcg_of(id)?.swap_max.load(Ordering::Relaxed)),
        F_SWAP_EVENTS => {
            use crate::memcg::{E_SWAP_FAIL, E_SWAP_HIGH, E_SWAP_MAX};
            let ev = &memcg_of(id)?.ev;
            let r = |e: usize| ev[e].load(Ordering::Relaxed);
            format!("high {}\nmax {}\nfail {}\n", r(E_SWAP_HIGH), r(E_SWAP_MAX), r(E_SWAP_FAIL))
        }
        // pids_localevents なら、どちらもここで fork にしくじった数 (Linux の __pids_events_show)
        F_PIDS_EVENTS => {
            let p = pids()?;
            events_text(if local { p.forkfail } else { p.ev_max })
        }
        F_PIDS_EVENTS_LOCAL => {
            let p = pids()?;
            events_text(if local { p.forkfail } else { p.local_max })
        }
        // threaded の cgroup.procs は読めない (Linux の cgroup_procs_start: プロセスはみな domain のもの)。domain の
        // cgroup.procs は threaded の子孫にいるプロセスも (Linux の CSS_TASK_ITER_THREADED)
        F_PROCS if g.dom != 0 => return Err(-EOPNOTSUPP),
        F_PROCS | F_THREADS => {
            let mut v: Vec<u32> = inside(id)
                .filter(|p| if f == F_PROCS { dom(p.cgroup) == id } else { p.cgroup == id })
                .filter(|p| if f == F_PROCS { p.is_leader() && (p.state != State::Zombie || proc::threads_of(p.tgid).iter().any(|t| t.state != State::Zombie)) } else { p.state != State::Zombie })
                .map(|p| crate::ns::local_or_0(p.pid))
                .collect();
            crate::sort::heap(&mut v);
            v.iter().map(|p| format!("{}\n", p)).collect()
        }
        // 自分の cpu の入れものがあれば (根も: Linux の cpu_local_stat_show)
        F_CPU_STAT_LOCAL => match (id, g.cpu) {
            (ROOT, _) => String::from("throttled_usec 0\n"),
            (_, Some(c)) => {
                let now = c.self_at.map_or(0, |a| crate::timer::uptime_ns().saturating_sub(a));
                format!("throttled_usec {}\n", (c.self_ns + now) / 1000)
            }
            _ => String::new(),
        },
        F_EVENTS => format!("populated {}\nfrozen {}\n", populated(id) as u8, frozen(id) as u8),
        F_MAX_DESC => max_text(g.max_desc),
        F_MAX_DEPTH => max_text(g.max_depth),
        // controller ごとの入れものの数 (Linux の nr_subsys_*: 自分のものと、子孫の生きているもの。持たなければ 0)。
        // 消えかけ (nr_dying_*) は、消したけれどまだ残っている cgroup (ゾンビが指している、memory の入れものにページが
        // 残っている) と、使わなくなった memory の入れもの (ページがなくなるまで)
        F_STAT => {
            sweep();
            let sub = subtree(id);
            let all: Vec<u64> = tree().keys().copied().filter(|&t| t != id && descends(t, id)).collect();
            let gone = |c: u64| get(c).is_some_and(|k| k.dead);
            let dying = all.iter().filter(|&&c| gone(c)).count();
            // controller ごとに (cpu、io、memory、pids の順)。入れものを持つか (根はいつも)
            let on = |c: u64, bit: u8| {
                get(c).is_some_and(|k| match bit {
                    C_CPU => k.cpu.is_some(),
                    C_IO => k.io != 0,
                    C_MEMORY => k.mem != 0,
                    _ => k.pids.is_some(),
                })
            };
            let mut live = String::new();
            let mut dead = String::new();
            // v1 の木へ移したものは出さない (Linux の cgroup_stat_show: 根が v2 の木でない subsys)
            for &(name, bit) in CONTROLLERS.iter().filter(|c| V1_MASK.load(Ordering::Relaxed) & c.1 == 0) {
                let n = if id == ROOT || on(id, bit) { 1 + sub.iter().skip(1).filter(|&&c| on(c, bit) && !gone(c)).count() } else { 0 };
                let d = if bit == C_MEMORY {
                    get(id).map_or(0, |k| k.mem_dying.len()) + all.iter().map(|&c| get(c).map_or(0, |k| k.mem_dying.len())).sum::<usize>()
                } else {
                    all.iter().filter(|&&c| on(c, bit) && gone(c)).count()
                };
                live += &format!("nr_subsys_{} {}\n", name, n);
                dead += &format!("nr_dying_subsys_{} {}\n", name, d);
            }
            let g = get(id).ok_or(-ENODEV)?;
            format!("nr_descendants {}\n{}nr_dying_descendants {}\n{}", g.nr_desc, live, dying, dead)
        }
        // 凍らせていたあいだ (cgroup.freeze に 1 を書いてから 0 を書くまで)
        F_STAT_LOCAL => {
            let now = if g.freeze { crate::timer::uptime_ns().saturating_sub(g.freeze_at) } else { 0 };
            format!("frozen_usec {}\n", (g.frozen_ns + now) / 1000)
        }
        F_FREEZE => format!("{}\n", g.freeze as u8),
        F_PSI..=F_PSI_CPU => crate::psi::text(id, (f - F_PSI) as usize).ok_or(-ENODEV)?,
        F_PRESSURE => format!("{}\n", crate::psi::enabled(id) as u8),
        // 自分の cpu の入れものがあれば (根も)、上限の数も (Linux の cpu_extra_stat_show: 自分の上限で止めたものだけ)
        F_CPU_STAT => {
            let (u, s, n) = cputime(id);
            let mut t = format!("usage_usec {}\nuser_usec {}\nsystem_usec {}\nnice_usec {}\n", (u + s) / 1000, u / 1000, s / 1000, n / 1000);
            let c = if id == ROOT { Some(NEW_CPU) } else { g.cpu };
            if let Some(c) = c {
                let now = c.throttled_at.map_or(0, |a| crate::timer::uptime_ns().saturating_sub(a));
                t += &format!(
                    "nr_periods {}\nnr_throttled {}\nthrottled_usec {}\nnr_bursts {}\nburst_usec {}\n",
                    c.nr_periods,
                    c.nr_throttled,
                    (c.throttled_ns + now) / 1000,
                    c.nr_burst,
                    c.burst_ns / 1000
                );
            }
            t
        }
        // 書くだけのもの (Linux の cgroup_seqfile_show: 読み方がなければ EINVAL)
        _ => return Err(crate::why::inval()),
    })
}

/// nsdelegate のとき、自分の namespace の根のファイルは、任せてよいもの (procs、threads、subtree_control、
/// memory.oom.group、memory.reclaim) のほかは EPERM
fn may_write(id: u64, f: u8) -> Result<(), i64> {
    if NS_DELEGATE.load(Ordering::Relaxed) && !matches!(f, F_PROCS | F_THREADS | F_SUBTREE | F_MEM_OOM_GROUP | F_MEM_RECLAIM) {
        let ns = &proc::current().cred.ns;
        if ns.cgroup.is_some() && ns.cgroup_root() == id {
            return Err(-EPERM);
        }
    }
    Ok(())
}

fn write(id: u64, f: u8, b: &[u8]) -> Result<(), i64> {
    // 0 バイトはなにもしない (Linux も 0 を返す: pids.max に "" でも EINVAL にならない)
    if b.is_empty() {
        return Ok(());
    }
    let text = core::str::from_utf8(b).map_err(|_| crate::why::inval())?;
    may_write(id, f)?;
    let g = live_cg(id)?;
    match f {
        F_PROCS => procs_write(id, text, true),
        F_THREADS => procs_write(id, text, false),
        F_SUBTREE => subtree_write(id, text),
        F_PIDS_MAX => pids_max_write(id, text),
        // Linux の cgroup_file_write: write_u64 は kstrtoull、write_s64 は kstrtoll (base 0)
        F_CPU_WEIGHT => {
            let w = kstrtoull(text)?;
            if !(1..=10000).contains(&w) {
                return Err(-ERANGE);
            }
            set_shares(id, (w * 1024 + 50) / 100)
        }
        F_CPU_NICE => {
            let n = kstrtoll(text)?;
            if !(-20..=19).contains(&n) {
                return Err(-ERANGE);
            }
            set_shares(id, proc::NICE_WEIGHT[(n + 20) as usize] as u64)
        }
        // Linux の sched_group_set_idle: 0 か 1 (ほかは EINVAL)。idle の重みは 3 (WEIGHT_IDLEPRIO)、もどすと 1024
        F_CPU_IDLE => {
            let v = kstrtoll(text)?;
            if !(0..=1).contains(&v) {
                return Err(crate::why::inval());
            }
            let c = cpu_of(id).ok_or(-ENODEV)?;
            if c.idle != (v == 1) {
                c.idle = v == 1;
                c.shares = if c.idle { 3 } else { 1024 };
                sched::group_weight(c.g, c.shares as u32);
            }
            Ok(())
        }
        F_CPU_MAX => cpu_max_write(id, text),
        F_MEM_MAX => mem_max_write(id, text),
        F_MEM_HIGH => mem_high_write(id, text),
        F_IO_MAX => io_max_write(id, text),
        F_IO_LATENCY => io_latency_write(id, text),
        F_IO_WEIGHT => io_weight_write(id, text),
        F_IO_COST_QOS => io_cost_qos_write(text),
        F_IO_COST_MODEL => io_cost_model_write(text),
        F_IO_PRIO if id != ROOT && g.io == 0 => Err(-ENODEV),
        F_IO_PRIO => io_prio_write(&mut g.io_conf, text),
        // Linux の memory_min_write などと swap_high_write、swap_max_write
        F_MEM_MIN | F_MEM_LOW | F_SWAP_HIGH | F_SWAP_MAX => {
            let v = memparse_pages(text.trim())?;
            let m = memcg_of(id)?;
            let a = match f {
                F_MEM_MIN => &m.min,
                F_MEM_LOW => &m.low,
                F_SWAP_HIGH => &m.swap_high,
                _ => &m.swap_max,
            };
            a.store(v, Ordering::Relaxed);
            Ok(())
        }
        // Linux の memory_oom_group_write: kstrtoint で 0 か 1
        F_MEM_OOM_GROUP => {
            let v = kstrtoll(text.trim())?;
            if i32::try_from(v).is_err() {
                return Err(-ERANGE);
            }
            if !(0..=1).contains(&v) {
                return Err(crate::why::inval());
            }
            memcg_of(id)?.oom_group.store(v == 1, Ordering::Relaxed);
            Ok(())
        }
        F_MEM_RECLAIM => mem_reclaim_write(id, text),
        F_CPU_BURST => {
            let b = kstrtoull(text)?;
            let c = *cpu_of(id).ok_or(-ENODEV)?;
            set_bandwidth(id, c.period / 1000, c.quota.map(|q| q / 1000), b)
        }
        F_MAX_DEPTH | F_MAX_DESC => {
            let t = text.trim();
            let v = if t == "max" { i32::MAX } else { kstrtoint(t).ok_or_else(crate::why::inval)? };
            if v < 0 {
                return Err(-ERANGE);
            }
            if f == F_MAX_DEPTH {
                g.max_depth = v;
            } else {
                g.max_desc = v;
            }
            Ok(())
        }
        // threaded だけを受ける (Linux の cgroup_type_write: domain には戻せない)
        F_TYPE => {
            if text.trim() != "threaded" {
                return Err(crate::why::inval());
            }
            enable_threaded(id)
        }
        F_PRESSURE => {
            let v = kstrtoint(text.trim()).ok_or_else(crate::why::inval)?;
            if !(0..=1).contains(&v) {
                return Err(-ERANGE);
            }
            crate::psi::enable(id, v == 1);
            Ok(())
        }
        F_FREEZE => {
            let v = kstrtoint(text.trim()).ok_or_else(crate::why::inval)?;
            if !(0..=1).contains(&v) {
                return Err(-ERANGE);
            }
            let on = v == 1;
            if g.freeze != on {
                let now = crate::timer::uptime_ns();
                if on {
                    g.freeze_at = now;
                } else {
                    g.frozen_ns += now.saturating_sub(g.freeze_at);
                }
                g.freeze = on;
                apply_freeze(id);
                changed_tree(id);
            }
            Ok(())
        }
        F_KILL => {
            let v = kstrtoint(text.trim()).ok_or_else(crate::why::inval)?;
            if v != 1 {
                return Err(-ERANGE);
            }
            // プロセスごとのものなので、threaded では EOPNOTSUPP (Linux の cgroup_kill_write)
            if g.dom != 0 {
                return Err(-EOPNOTSUPP);
            }
            kill(id);
            Ok(())
        }
        _ => Err(crate::why::inval()),
    }
}

// ---- ファイルシステム ----

#[derive(Clone, Copy, PartialEq)]
enum Node {
    Dir(u64),
    File(u64, u8),
}

pub struct CgInode {
    node: Node,
    /// memory.peak と memory.swap.peak の口ごとの値 (ページ。Linux の cgroup_of_peak: u64::MAX はまだ書いていない)
    peak: Rc<Cell<u64>>,
    /// 開いた io.pressure など
    tap: Option<crate::psi::Tap>,
}

impl CgInode {
    fn new(node: Node) -> Self {
        CgInode { node, peak: Rc::new(Cell::new(u64::MAX)), tap: None }
    }

    fn ino(&self) -> u64 {
        match self.node {
            Node::Dir(id) => id,
            Node::File(id, f) => id + 1 + f as u64,
        }
    }

    fn attr(&self) -> Option<Attr> {
        match self.node {
            Node::Dir(id) => get(id).map(|g| g.dir),
            Node::File(id, f) => get(id).map(|g| g.files[f as usize]),
        }
    }

    fn set_attr(&self, f: impl FnOnce(&mut Attr)) -> Result<(), i64> {
        let a = match self.node {
            Node::Dir(id) => &mut get(id).ok_or(-ENOENT)?.dir,
            Node::File(id, i) => &mut get(id).ok_or(-ENOENT)?.files[i as usize],
        };
        f(a);
        a.ctime = crate::timer::epoch_ns();
        Ok(())
    }
}

/// id にそのファイルがあるか (controller のものは、その入れものを持つあいだだけ。根は根にもあるものだけ)
fn file_on(id: u64, f: usize) -> bool {
    let g = get(id);
    match f as u8 {
        F_PSI..=F_PSI_CPU => crate::psi::enabled(id),
        F_PIDS_MAX..=F_PIDS_EVENTS_LOCAL => id != ROOT && g.is_some_and(|g| g.pids.is_some()),
        F_MEM_CURRENT..=F_SWAP_EVENTS if id == ROOT => FILES[f].2,
        F_MEM_CURRENT..=F_SWAP_EVENTS => g.is_some_and(|g| g.mem != 0),
        F_IO_STAT | F_IO_PRIO => id == ROOT || g.is_some_and(|g| g.io != 0),
        F_IO_MAX | F_IO_LATENCY | F_IO_WEIGHT => id != ROOT && g.is_some_and(|g| g.io != 0),
        F_IO_COST_QOS | F_IO_COST_MODEL => id == ROOT,
        F_CPU_WEIGHT..=F_CPU_BURST => id != ROOT && g.is_some_and(|g| g.cpu.is_some()),
        _ => id != ROOT || FILES[f].2,
    }
}

impl Inode for CgInode {
    fn id(&self) -> (usize, u64) {
        (fs_id(), self.ino())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn meta(&self) -> Meta {
        let a = self.attr().unwrap_or(Attr { mode: S_IFREG, uid: 0, gid: 0, mtime: 0, ctime: 0 });
        let nlink = match self.node {
            Node::Dir(id) => 2 + get(id).map_or(0, |g| g.kids.len() as u32),
            Node::File(..) => 1,
        };
        Meta { ino: self.ino(), mode: a.mode, nlink, uid: a.uid, gid: a.gid, size: 0, rdev: 0, blocks: 0, mtime: a.mtime, ctime: a.ctime, atime: a.mtime, btime: None }
    }

    fn read_at(&self, off: usize, buf: &mut [u8]) -> Result<usize, i64> {
        let Node::File(id, f) = self.node else { return Err(-EISDIR) };
        if self.tap.as_ref().is_some_and(|t| t.over()) {
            return Err(-ENODEV);
        }
        let s = if matches!(f, F_MEM_PEAK | F_SWAP_PEAK) { peak_text(id, f, self.peak.get())? } else { content(id, f)? };
        let b = s.as_bytes();
        if off >= b.len() {
            return Ok(0);
        }
        let n = buf.len().min(b.len() - off);
        buf[..n].copy_from_slice(&b[off..off + n]);
        Ok(n)
    }

    fn write_at(&self, _off: usize, b: &[u8]) -> Result<usize, i64> {
        let Node::File(id, f) = self.node else { return Err(-EISDIR) };
        // memory.peak と memory.swap.peak は口ごと (何を書いても、その口を数えなおす)
        if let Some(t) = self.tap.as_ref().filter(|_| !b.is_empty()) {
            may_write(id, f)?;
            live_cg(id)?;
            t.write(b)?;
        } else if matches!(f, F_MEM_PEAK | F_SWAP_PEAK) && !b.is_empty() {
            peak_write(id, f, &self.peak)?;
        } else {
            write(id, f, b)?;
        }
        Ok(b.len())
    }

    fn whole_write(&self) -> bool {
        true
    }

    fn gathers(&self) -> bool {
        true
    }

    fn open_file(&self, _: u32) -> Option<Result<InodeRef, i64>> {
        let Node::File(id, f @ F_PSI..=F_PSI_CPU) = self.node else { return None };
        Some(Ok(Rc::new(CgInode { tap: Some(crate::psi::Tap::new(id, (f - F_PSI) as usize)), ..CgInode::new(self.node) })))
    }

    fn tap(&self) -> Option<&crate::psi::Tap> {
        self.tap.as_ref()
    }

    /// cgroup のファイルはどれも poll できる (Linux の kernfs_generic_poll): 数は知らせのあるものだけ増え、ほかは 1 の
    /// まま (開いたばかりの口は 0 なので、読むまで PRI)。消えたもの (rmdir した、-pids した) はいつも PRI と ERR
    fn poll_event(&self) -> Option<(u64, usize)> {
        let Node::File(id, f) = self.node else { return None };
        if self.tap.is_some() {
            return None;
        }
        let ev = match get(id) {
            Some(g) if !g.dead && file_on(id, f as usize) => ev_slot(f).map_or(1, |s| g.ev[s]),
            _ => u64::MAX,
        };
        Some((ev, ev_key()))
    }

    /// 位置 0 から読むと印を消す (Linux の kernfs_seq_show)。cgroup.procs と cgroup.threads は 1 行ずつ作るので、
    /// なにも読めなければ消えない
    fn poll_seen(&self, off: usize, n: usize) -> bool {
        let Node::File(_, f) = self.node else { return false };
        off == 0 && (n > 0 || !matches!(f, F_PROCS | F_THREADS))
    }

    fn truncate(&self, _: usize) -> Result<(), i64> {
        // O_TRUNC で開くのはかまわない (echo PID > cgroup.procs)
        Ok(())
    }

    fn readlink(&self) -> Result<String, i64> {
        Err(crate::why::inval())
    }

    fn lookup(&self, name: &str) -> Result<InodeRef, i64> {
        let Node::Dir(id) = self.node else { return Err(-ENOTDIR) };
        let g = get(id).ok_or(-ENOENT)?;
        if g.dead {
            return Err(-ENOENT);
        }
        if let Some(f) = FILES.iter().position(|(n, _, _)| *n == name).filter(|&f| file_on(id, f)) {
            return Ok(Rc::new(CgInode::new(Node::File(id, f as u8))));
        }
        let k = *g.names.get(name).ok_or(-ENOENT)?;
        Ok(Rc::new(CgInode::new(Node::Dir(k))))
    }

    fn readdir(&self) -> Result<Vec<DirEntry>, i64> {
        let Node::Dir(id) = self.node else { return Err(-ENOTDIR) };
        let g = get(id).ok_or(-ENOENT)?;
        let mut v = Vec::new();
        for (f, (name, _, _)) in FILES.iter().enumerate().filter(|&(f, _)| file_on(id, f)) {
            v.push(DirEntry { name: (*name).into(), ino: id + 1 + f as u64, mode: g.files[f].mode });
        }
        for &k in &g.kids {
            if let Some(c) = get(k) {
                v.push(DirEntry { name: c.name.clone(), ino: k, mode: c.dir.mode });
            }
        }
        Ok(v)
    }

    /// mkdir (Linux の cgroup_mkdir)。ファイルは作れない (kernfs に create がない: EACCES)、ほか (シンボリックリンク、
    /// 装置) は EPERM
    fn create(&self, name: &str, mode: u32, node: NewNode) -> Result<InodeRef, i64> {
        let Node::Dir(parent) = self.node else { return Err(-ENOTDIR) };
        match node {
            NewNode::Dir => {}
            NewNode::File => return Err(-EACCES),
            _ => return Err(-EPERM),
        }
        if name.contains('\n') {
            return Err(crate::why::inval());
        }
        let p = live_cg(parent)?;
        if FILES.iter().any(|(n, _, _)| *n == name) || p.names.contains_key(name) {
            return Err(-EEXIST);
        }
        if !limits_ok(parent) {
            return Err(-EAGAIN);
        }
        let id = *NEXT.get();
        *NEXT.get() += STRIDE;
        let c = crate::cred::current();
        tree().insert(id, new_cg(parent, name.into(), c.fsuid, c.fsgid, mode & 0o7777));
        crate::psi::add(id, parent);
        let now = crate::timer::epoch_ns();
        if let Some(p) = get(parent) {
            p.kids.insert(id);
            p.names.insert(name.into(), id);
            p.dir.mtime = now;
            p.dir.ctime = now;
        }
        let mut a = parent;
        while let Some(g) = get(a) {
            g.nr_desc += 1;
            a = g.parent;
        }
        // 親が +pids していれば、はじめから pids を持つ (ほかも)
        let m = get(parent).map_or(0, |g| g.subtree);
        if m & C_CPU != 0 {
            cpu_create(id);
        }
        if m & C_IO != 0 {
            io_create(id);
        }
        if m & C_MEMORY != 0 {
            mem_create(id);
        }
        if m & C_PIDS != 0 {
            pids_create(id);
        }
        // 凍らせている cgroup の中に作ったものは、はじめから凍っている (知らせない: Linux の cgroup_create)
        let fz = frozen(id);
        if let Some(g) = get(id) {
            g.ev_state = (false, fz);
        }
        Ok(Rc::new(CgInode::new(Node::Dir(id))))
    }

    fn link(&self, _: &str, _: &InodeRef) -> Result<(), i64> {
        Err(-EPERM)
    }

    /// rmdir (Linux の cgroup_rmdir: 中にプロセスか子の cgroup があれば EBUSY)。ファイルは消せない (EPERM)
    fn unlink(&self, name: &str, rmdir: bool) -> Result<(), i64> {
        let Node::Dir(parent) = self.node else { return Err(-ENOTDIR) };
        let p = get(parent).ok_or(-ENOENT)?;
        let Some(&k) = p.names.get(name) else {
            return Err(if FILES.iter().any(|(n, _, _)| *n == name) { if rmdir { -ENOTDIR } else { -EPERM } } else { -ENOENT });
        };
        if !rmdir {
            return Err(-EISDIR);
        }
        if populated(k) || get(k).is_some_and(|c| c.kids.iter().any(|&kk| get(kk).is_some_and(|x| !x.dead))) {
            return Err(-EBUSY);
        }
        if let Some(c) = get(k) {
            c.dead = true;
            // 期間のタイマを止める (Linux の destroy_cfs_bandwidth)
            if let Some(x) = c.cpu.as_mut() {
                let on = x.flags() != (false, false);
                x.quota = None;
                x.active = false;
                x.throttled_at = None;
                sched::group_stop(x.g, false);
                if on {
                    cpu_flags();
                }
            }
        }
        crate::psi::gone(k);
        io_destroy(k);
        mem_destroy(k);
        let now = crate::timer::epoch_ns();
        if let Some(p) = get(parent) {
            p.kids.remove(&k);
            p.names.remove(name);
            p.dir.mtime = now;
            p.dir.ctime = now;
        }
        DEAD.get().push(k);
        let mut a = parent;
        while let Some(g) = get(a) {
            g.nr_desc = g.nr_desc.saturating_sub(1);
            a = g.parent;
        }
        sweep();
        Ok(())
    }

    fn rename(&self, _: &str, _: &InodeRef, _: &str) -> Result<(), i64> {
        Err(-EPERM)
    }

    fn set_mode(&self, mode: u32) -> Result<(), i64> {
        self.set_attr(|a| a.mode = (a.mode & S_IFMT) | (mode & 0o7777))
    }

    fn set_owner(&self, uid: Option<u32>, gid: Option<u32>) -> Result<(), i64> {
        self.set_attr(|a| {
            if let Some(u) = uid {
                a.uid = u;
            }
            if let Some(g) = gid {
                a.gid = g;
            }
        })
    }

    fn set_mtime(&self, ns: u64) -> Result<(), i64> {
        self.set_attr(|a| a.mtime = ns)
    }

    fn statfs(&self) -> [u8; 120] {
        crate::tmpfs::statfs_bytes(CGROUP2_SUPER_MAGIC, 4096, 0, 0, 0, 0)
    }
}
