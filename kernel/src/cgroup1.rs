// cgroup v1 の木 (Linux の kernel/cgroup/cgroup-v1.c): controller のない名前つきの木 (systemd の name=systemd や古い
// コンテナの道具が使う) と、v2 で使っていない controller (cpu、blkio、memory、pids) を移した木と、v1 にだけある
// cpuacct の木。手本の test/linux.config の CGROUPS、CGROUP_CPUACCT、MEMCG_V1
//
//   マウント  mount -t cgroup -o none,name=NAME は新しい木、name=NAME (none なし) はある木をかぶせる (なければ EINVAL)。
//             NAME は [A-Za-z0-9._-] で 63 字まで (空、二度、ほかの字は EINVAL)。none だけ、知らない言葉も EINVAL。
//             controller (cpu、cpuacct、blkio、memory、pids。all となにも書かないときはみな) は、同じ組の木があればそれ、名前が
//             同じで組がちがえば EBUSY。新しい木は cgroup.rs の v1_bind が v2 から移す (Linux の rebind_subsystems: v2 の子が
//             使っているか、ほかの v1 の木にあれば EBUSY)。新しい木は cgroup の namespace のはじめのものの中だけ (EPERM)。
//             release_agent= ははじめのユーザーの namespace の CAP_SYS_ADMIN (EINVAL)。ある木をかぶせるときは、名前と
//             controller のほかのオプションを見ない。木の番号は 1 から (v2 は 0。Linux の idr_alloc_cyclic と同じく
//             使いまわさない。移せなかった新しい木も番号を使う)。木ごとに 1 つのファイルシステム (同じところに同じ木を
//             もう一度は EBUSY)。statfs は CGROUP_SUPER_MAGIC。mountinfo の終わりのオプションは controller、noprefix、
//             xattr、cpuset_v2_mode、favordynmods、release_agent=、clone_children (根のもの)、name= の順 (Linux の
//             cgroup1_show_options)
//   ファイル  根: cgroup.clone_children、cgroup.procs、cgroup.sane_behavior (0)、notify_on_release、release_agent、
//             tasks。子: cgroup.clone_children、cgroup.procs、notify_on_release、tasks。mkdir の子は親の
//             notify_on_release と clone_children を受けつぐ。持ち主は作った人 (fsuid)。cgroup.procs と tasks は番号の
//             小さい順で同じものは 1 つ (Linux の pidlist): cgroup.procs はスレッドのいるプロセス、tasks はスレッド。
//             notify_on_release と clone_children は kstrtoull (0 でなければ立つ)。release_agent に書くのははじめの
//             ユーザーの namespace の CAP_SYS_ADMIN (EPERM)、前後の空白をのぞく。cgroup.sane_behavior に書くと EINVAL。
//             0 バイトの書きこみはなにもしない。controller のファイル (cpu.*、cpuacct.*、blkio.*、memory.* と
//             cgroup.event_control、pids.*) は木がその controller を持つときだけ
//             (中身は cgroup.rs の v1_read と v1_write: v1 の cgroup ごとの影の入れもの)
//   移す      cgroup.procs (プロセスのスレッドみな) か tasks (スレッド 1 つ) に pid を書く: 前後の空白をのぞいた
//             kstrtoint (0 は自分)。数でない・負は EINVAL、いなければ ESRCH、カーネルのスレッドは EINVAL、書く人の
//             euid が root か相手の uid か suid でなければ EACCES (Linux の __cgroup1_procs_write)。終わりかけのもの
//             (ゾンビ) は移さない。fork とスレッドは親のところ (Proc の cg1: 根でない木ごとの cgroup の番号)
//   rmdir     中にタスクか子の cgroup があれば EBUSY。ファイルは ENOTDIR
//   外す      どこにもマウントがなくなったとき (Linux の cgroup_kill_sb)、子の cgroup がなければ木を消す (controller は
//             v2 へ戻る)。あれば残り、名前か同じ controller でかぶせなおせる
//   /proc/PID/cgroup は新しい木から "番号:cpu,pids,name=NAME:パス" (v2 の 0:: の前: procfs が cgroup.rs のものの前に出す)
// release_agent は覚えて見せるだけで、空になっても動かさない (aios に usermode helper がない)。xattr は見せるだけ。
// cgroup の namespace は v2 だけ (v1 のパスは木の根から)
use crate::cell::Bkl;
use crate::cgroup::{C_CPU, C_CPUACCT, C_IO, C_MEMORY, C_PIDS};
use crate::proc::{self, State};
use crate::vfs::*;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::any::Any;

const ESRCH: i64 = 3;
const EACCES: i64 = 13;
const EBUSY: i64 = 16;
const CGROUP_SUPER_MAGIC: u64 = 0x27e0eb;
/// 木の名前の長さ (Linux の MAX_CGROUP_ROOT_NAMELEN 64: 終わりの 0 をのぞいて 63 字)
const NAME_MAX: usize = 63;
/// release_agent の長さ (Linux の PATH_MAX: 終わりの 0 をのぞいて)
const AGENT_MAX: usize = 4095;
/// v1 にもある controller の名前 (Linux の legacy_name: /proc/cgroups と同じ) と cgroup.rs のビット (ssid の順)
const SUBSYS: [(&str, u8); 5] = [("cpu", C_CPU), ("cpuacct", C_CPUACCT), ("blkio", C_IO), ("memory", C_MEMORY), ("pids", C_PIDS)];
const ALL: u8 = C_CPU | C_CPUACCT | C_IO | C_MEMORY | C_PIDS;

const F_CLONE: u8 = 0;
const F_PROCS: u8 = 1;
const F_SANE: u8 = 2;
const F_NOTIFY: u8 = 3;
const F_AGENT: u8 = 4;
const F_TASKS: u8 = 5;
/// どこにあるか (Linux の CFTYPE_ONLY_ON_ROOT と CFTYPE_NOT_ON_ROOT)
const ANY: u8 = 0;
const ROOT_ONLY: u8 = 1;
const NOT_ROOT: u8 = 2;
/// (名前, 許し, どこにあるか, controller: 0 は cgroup のもの。木がその controller を持つときだけ)。controller のものは
/// Linux の cpu_legacy_files、cpuacct.c の files、blkcg_legacy_files と throtl_legacy_files と ioprio_files、
/// mem_cgroup_legacy_files と memsw_files (NUMA と SLUB_DEBUG のないとき)、pids_files_legacy (中身は cgroup.rs の v1_read
/// と v1_write)
const FILES: [(&str, u32, u8, u8); 60] = [
    ("cgroup.clone_children", 0o644, ANY, 0),
    ("cgroup.procs", 0o644, ANY, 0),
    ("cgroup.sane_behavior", 0o444, ROOT_ONLY, 0),
    ("notify_on_release", 0o644, ANY, 0),
    ("release_agent", 0o644, ROOT_ONLY, 0),
    ("tasks", 0o644, ANY, 0),
    ("cpu.shares", 0o644, ANY, C_CPU),
    ("cpu.idle", 0o644, ANY, C_CPU),
    ("cpu.cfs_period_us", 0o644, ANY, C_CPU),
    ("cpu.cfs_quota_us", 0o644, ANY, C_CPU),
    ("cpu.cfs_burst_us", 0o644, ANY, C_CPU),
    ("cpu.stat", 0o444, ANY, C_CPU),
    ("cpu.stat.local", 0o444, ANY, C_CPU),
    ("cpuacct.usage", 0o644, ANY, C_CPUACCT),
    ("cpuacct.usage_user", 0o444, ANY, C_CPUACCT),
    ("cpuacct.usage_sys", 0o444, ANY, C_CPUACCT),
    ("cpuacct.usage_percpu", 0o444, ANY, C_CPUACCT),
    ("cpuacct.usage_percpu_user", 0o444, ANY, C_CPUACCT),
    ("cpuacct.usage_percpu_sys", 0o444, ANY, C_CPUACCT),
    ("cpuacct.usage_all", 0o444, ANY, C_CPUACCT),
    ("cpuacct.stat", 0o444, ANY, C_CPUACCT),
    ("blkio.reset_stats", 0o200, ANY, C_IO),
    ("blkio.throttle.read_bps_device", 0o644, ANY, C_IO),
    ("blkio.throttle.write_bps_device", 0o644, ANY, C_IO),
    ("blkio.throttle.read_iops_device", 0o644, ANY, C_IO),
    ("blkio.throttle.write_iops_device", 0o644, ANY, C_IO),
    ("blkio.throttle.io_service_bytes", 0o444, ANY, C_IO),
    ("blkio.throttle.io_service_bytes_recursive", 0o444, ANY, C_IO),
    ("blkio.throttle.io_serviced", 0o444, ANY, C_IO),
    ("blkio.throttle.io_serviced_recursive", 0o444, ANY, C_IO),
    ("blkio.prio.class", 0o644, ANY, C_IO),
    ("memory.usage_in_bytes", 0o444, ANY, C_MEMORY),
    ("memory.max_usage_in_bytes", 0o644, ANY, C_MEMORY),
    ("memory.limit_in_bytes", 0o644, ANY, C_MEMORY),
    ("memory.soft_limit_in_bytes", 0o644, ANY, C_MEMORY),
    ("memory.failcnt", 0o644, ANY, C_MEMORY),
    ("memory.stat", 0o444, ANY, C_MEMORY),
    ("memory.force_empty", 0o200, ANY, C_MEMORY),
    ("memory.use_hierarchy", 0o644, ANY, C_MEMORY),
    ("cgroup.event_control", 0o200, ANY, C_MEMORY),
    ("memory.swappiness", 0o644, ANY, C_MEMORY),
    ("memory.move_charge_at_immigrate", 0o644, ANY, C_MEMORY),
    ("memory.oom_control", 0o644, ANY, C_MEMORY),
    ("memory.pressure_level", 0o444, ANY, C_MEMORY),
    ("memory.kmem.limit_in_bytes", 0o644, ANY, C_MEMORY),
    ("memory.kmem.usage_in_bytes", 0o444, ANY, C_MEMORY),
    ("memory.kmem.failcnt", 0o644, ANY, C_MEMORY),
    ("memory.kmem.max_usage_in_bytes", 0o644, ANY, C_MEMORY),
    ("memory.kmem.tcp.limit_in_bytes", 0o644, ANY, C_MEMORY),
    ("memory.kmem.tcp.usage_in_bytes", 0o444, ANY, C_MEMORY),
    ("memory.kmem.tcp.failcnt", 0o644, ANY, C_MEMORY),
    ("memory.kmem.tcp.max_usage_in_bytes", 0o644, ANY, C_MEMORY),
    ("memory.memsw.usage_in_bytes", 0o444, ANY, C_MEMORY),
    ("memory.memsw.max_usage_in_bytes", 0o644, ANY, C_MEMORY),
    ("memory.memsw.limit_in_bytes", 0o644, ANY, C_MEMORY),
    ("memory.memsw.failcnt", 0o644, ANY, C_MEMORY),
    ("pids.max", 0o644, NOT_ROOT, C_PIDS),
    ("pids.current", 0o444, NOT_ROOT, C_PIDS),
    ("pids.peak", 0o444, NOT_ROOT, C_PIDS),
    ("pids.events", 0o444, NOT_ROOT, C_PIDS),
];
/// cgroup ごとの番号の幅 (ディレクトリと、そのあとにファイルの ino)
const STRIDE: u64 = 64;
const _: () = assert!(FILES.len() < STRIDE as usize);

/// 許しと持ち主と時刻 (Linux の kernfs の iattr)
#[derive(Clone, Copy)]
struct Attr {
    mode: u32,
    uid: u32,
    gid: u32,
    mtime: u64,
    ctime: u64,
}

/// 木 (Linux の cgroup_root)
struct Root {
    hid: u32,
    /// controller (cgroup.rs のビット: v2 から移したもの)
    mask: u8,
    name: String,
    /// ファイルシステムの番号 (vfs::new_fs_id: 木ごとに 1 つ)
    fs: usize,
    /// 根の cgroup の番号
    top: u64,
    agent: String,
    noprefix: bool,
    xattr: bool,
    v2mode: bool,
    dynmods: bool,
}

struct Cg {
    hid: u32,
    /// 親 (根は 0)
    parent: u64,
    name: String,
    /// 子の cgroup (作った順)
    kids: Vec<u64>,
    /// notify_on_release と cgroup.clone_children (Linux の CGRP_NOTIFY_ON_RELEASE と CGRP_CPUSET_CLONE_CHILDREN)
    notify: bool,
    clone: bool,
    dir: Attr,
    /// ファイルごと (別に置く: Cg を小さくして、BTreeMap の入れかえで大きなものをカーネルのスタックに積まない。16 KiB を
    /// こえるととなりをこわす)
    files: Box<[Attr; FILES.len()]>,
}

/// 木の一覧 (新しいものが前: Linux の cgroup_roots に list_add)
static ROOTS: Bkl<Vec<Root>> = Bkl::new(Vec::new());
static TREE: Bkl<BTreeMap<u64, Cg>> = Bkl::new(BTreeMap::new());
static NEXT: Bkl<u64> = Bkl::new(STRIDE);
static NEXT_HID: Bkl<u32> = Bkl::new(1);

fn attr(mode: u32, uid: u32, gid: u32) -> Attr {
    let now = crate::timer::epoch_ns();
    Attr { mode, uid, gid, mtime: now, ctime: now }
}

fn new_cg(hid: u32, parent: u64, name: String, mode: u32, (duid, dgid): (u32, u32), (fuid, fgid): (u32, u32)) -> u64 {
    let id = *NEXT.get();
    *NEXT.get() += STRIDE;
    let (notify, clone) = get(parent).map_or((false, false), |p| (p.notify, p.clone));
    let files = Box::new(FILES.map(|(_, m, _, _)| attr(S_IFREG | m, fuid, fgid)));
    TREE.get().insert(id, Cg { hid, parent, name, kids: Vec::new(), notify, clone, dir: attr(S_IFDIR | mode, duid, dgid), files });
    id
}

fn get(id: u64) -> Option<&'static mut Cg> {
    TREE.get().get_mut(&id)
}

fn root_of(hid: u32) -> Option<&'static mut Root> {
    ROOTS.get().iter_mut().find(|r| r.hid == hid)
}

/// p のいる、木 hid の cgroup (Proc の cg1 になければ根の top)
fn cg_in(p: &proc::Proc, hid: u32, top: u64) -> u64 {
    p.cg1.iter().copied().find(|&c| get(c).is_some_and(|g| g.hid == hid)).unwrap_or(top)
}

/// 木の根からのパス (Linux の cgroup_path_ns: v1 は木の根から)
pub fn path_of(id: u64) -> String {
    let mut names = Vec::new();
    let mut c = id;
    while let Some(g) = get(c).filter(|g| g.parent != 0) {
        names.push(g.name.as_str());
        c = g.parent;
    }
    if names.is_empty() {
        return String::from("/");
    }
    names.iter().rev().map(|n| format!("/{}", n)).collect()
}

/// /proc/PID/cgroup の v1 の行 (Linux の proc_cgroup_show: 新しい木から。controller (ssid の順) と name=NAME)
pub fn proc_text(p: &proc::Proc) -> String {
    let mut s = String::new();
    for r in ROOTS.get().iter() {
        let mut v: Vec<String> = SUBSYS.iter().filter(|c| r.mask & c.1 != 0).map(|c| String::from(c.0)).collect();
        if !r.name.is_empty() {
            v.push(format!("name={}", r.name));
        }
        s += &format!("{}:{}:{}\n", r.hid, v.join(","), path_of(cg_in(p, r.hid, r.top)));
    }
    s
}

/// マウントのオプションの値 (Linux の seq_show_option: ",= \t\n\\" は 8 進に)
fn escape(s: &str) -> String {
    let mut o = String::new();
    for c in s.chars() {
        if matches!(c, ',' | '=' | ' ' | '\t' | '\n' | '\\') {
            o += &format!("\\{:03o}", c as u32);
        } else {
            o.push(c);
        }
    }
    o
}

/// mountinfo の終わりのオプション (Linux の cgroup1_show_options)
fn show_opts(hid: u32) {
    let Some(r) = root_of(hid) else { return };
    let mut s = String::new();
    for (name, _) in SUBSYS.iter().filter(|c| r.mask & c.1 != 0) {
        s += ",";
        s += name;
    }
    for (on, name) in [(r.noprefix, ",noprefix"), (r.xattr, ",xattr"), (r.v2mode, ",cpuset_v2_mode"), (r.dynmods, ",favordynmods")] {
        if on {
            s += name;
        }
    }
    if !r.agent.is_empty() {
        s += ",release_agent=";
        s += &escape(&r.agent);
    }
    if get(r.top).is_some_and(|g| g.clone) {
        s += ",clone_children";
    }
    if !r.name.is_empty() {
        s += ",name=";
        s += &escape(&r.name);
    }
    set_fs_opts(r.fs, s);
}

// ---- マウント ----

#[derive(Default)]
struct Opts {
    none: bool,
    all: bool,
    /// controller (SUBSYS の順のビット)
    mask: u8,
    name: Option<String>,
    agent: Option<String>,
    clone: bool,
    noprefix: bool,
    xattr: bool,
    v2mode: bool,
    dynmods: bool,
}

fn invalf(why: &str) -> i64 {
    crate::println!("cgroup: {}", why);
    crate::why::inval()
}

/// オプション (Linux の cgroup1_parse_param と check_cgroupfs_options)
fn parse(data: &str) -> Result<Opts, i64> {
    let mut o = Opts::default();
    for t in data.split(',').filter(|t| !t.is_empty()) {
        let (k, v) = t.split_once('=').map_or((t, None), |(k, v)| (k, Some(v)));
        match k {
            "none" => o.none = true,
            "all" => o.all = true,
            "noprefix" => o.noprefix = true,
            "clone_children" => o.clone = true,
            "cpuset_v2_mode" => o.v2mode = true,
            "xattr" => o.xattr = true,
            "favordynmods" => o.dynmods = true,
            "nofavordynmods" => o.dynmods = false,
            "release_agent" => {
                if o.agent.is_some() {
                    return Err(invalf("release_agent respecified"));
                }
                // release_agent はすべての力で動くので (Linux と同じく、はじめのユーザーの namespace の CAP_SYS_ADMIN)
                if !crate::cred::current().capable(crate::cred::CAP_SYS_ADMIN) {
                    return Err(invalf("Setting release_agent not allowed"));
                }
                o.agent = Some(v.unwrap_or("").into());
            }
            "name" => {
                let v = v.unwrap_or("");
                if v.is_empty() {
                    return Err(invalf("Empty name"));
                }
                if v.len() > NAME_MAX {
                    return Err(invalf("Name too long"));
                }
                if !v.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_')) {
                    return Err(invalf("Invalid name"));
                }
                if o.name.is_some() {
                    return Err(invalf("name respecified"));
                }
                o.name = Some(v.into());
            }
            _ => match SUBSYS.iter().find(|s| s.0 == k) {
                Some(s) => o.mask |= s.1,
                None => return Err(invalf(&format!("Unknown subsys name '{}'", k))),
            },
        }
    }
    // none も name= も controller もなければ all
    if o.mask == 0 && !o.none && o.name.is_none() {
        o.all = true;
    }
    if o.all {
        if o.mask != 0 {
            return Err(invalf("subsys name conflicts with all"));
        }
        o.mask = ALL;
    }
    if o.mask == 0 && o.name.is_none() {
        return Err(invalf("Need name or subsystem set"));
    }
    // noprefix は cpuset だけのとき (aios に cpuset はない)
    if o.noprefix && o.mask != 0 {
        return Err(invalf("noprefix used incorrectly"));
    }
    if o.mask != 0 && o.none {
        return Err(invalf("none used incorrectly"));
    }
    Ok(o)
}

/// mount -t cgroup (Linux の cgroup1_get_tree と cgroup1_root_to_use)
pub fn mount(data: &str) -> Result<InodeRef, i64> {
    let o = parse(data)?;
    // ある木: 名前があれば同じ名前のもの (controller がちがえば EBUSY)、なければ同じ controller のもの
    for r in ROOTS.get().iter() {
        let name_match = match &o.name {
            Some(n) if *n != r.name => continue,
            Some(_) => true,
            None => false,
        };
        if (o.mask != 0 || o.none) && o.mask != r.mask {
            if !name_match {
                continue;
            }
            return Err(-EBUSY);
        }
        return Ok(Rc::new(Cg1Inode { node: Node::Dir(r.top), fs: r.fs }));
    }
    // 新しい木 (name= だけでは作れない)
    if o.mask == 0 && !o.none {
        return Err(invalf("No subsys list or none specified"));
    }
    if proc::current().cred.ns.cgroup.is_some() {
        return Err(-EPERM);
    }
    if !o.none && !crate::cred::current().capable(crate::cred::CAP_SYS_ADMIN) {
        return Err(-EPERM);
    }
    let hid = *NEXT_HID.get();
    *NEXT_HID.get() += 1;
    let c = crate::cred::current();
    // 根のディレクトリは root の 0755 (Linux の kernfs_create_root)、ファイルはかぶせた人のもの (cgroup_add_file)
    let top = new_cg(hid, 0, String::new(), 0o755, (0, 0), (c.fsuid, c.fsgid));
    // controller を v2 から移す (Linux の rebind_subsystems: v2 の子が使っていれば EBUSY。木の番号はもう使ったまま)
    if let Err(e) = crate::cgroup::v1_bind(hid, top, o.mask) {
        TREE.get().remove(&top);
        return Err(e);
    }
    if let Some(g) = get(top) {
        g.clone = o.clone;
    }
    let fs = new_fs_id();
    let agent: String = o.agent.as_deref().unwrap_or("").trim().chars().take(AGENT_MAX).collect();
    let r = Root {
        hid,
        mask: o.mask,
        name: o.name.unwrap_or_default(),
        fs,
        top,
        agent,
        noprefix: o.noprefix,
        xattr: o.xattr,
        v2mode: o.v2mode,
        dynmods: o.dynmods,
    };
    ROOTS.get().insert(0, r);
    show_opts(hid);
    Ok(Rc::new(Cg1Inode { node: Node::Dir(top), fs }))
}

/// 木を消す (どこにもマウントがなく、子の cgroup がないとき: Linux の cgroup_kill_sb → cgroup_destroy_root)
fn maybe_destroy(fs: usize) {
    let Some(i) = ROOTS.get().iter().position(|r| r.fs == fs) else { return };
    let top = ROOTS.get()[i].top;
    if get(top).is_some_and(|g| !g.kids.is_empty()) {
        return;
    }
    TREE.get().remove(&top);
    let r = ROOTS.get().remove(i);
    crate::cgroup::v1_unbind(r.hid);
    set_fs_opts(fs, String::new());
}

// ---- 移す ----

/// tasks と cgroup.procs に書く (Linux の __cgroup1_procs_write)
fn attach(dst: u64, text: &str, threadgroup: bool) -> Result<(), i64> {
    let g = get(dst).ok_or(-ENODEV)?;
    let (hid, is_top) = (g.hid, g.parent == 0);
    let pid = crate::cgroup::kstrtoint(text.trim()).filter(|&p| p >= 0).ok_or_else(crate::why::inval)?;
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
    // 書く人の euid が root か、相手の uid か suid
    let c = crate::cred::current();
    if c.euid != 0 && c.euid != t.cred.uid && c.euid != t.cred.suid {
        return Err(-EACCES);
    }
    let (tgid, tid) = (t.tgid, t.pid);
    let pick = |p: &proc::Proc| (if threadgroup { p.tgid == tgid } else { p.pid == tid }) && p.state != State::Zombie && !p.kthread;
    crate::cgroup::v1_pre_attach(hid, dst, &pick);
    for p in proc::live() {
        if pick(p) {
            p.cg1.retain(|&c| get(c).is_some_and(|x| x.hid != hid));
            if !is_top {
                p.cg1.push(dst);
            }
        }
    }
    crate::cgroup::v1_post_attach(hid);
    Ok(())
}

/// 中にタスク (ゾンビでないもの) がいるか
fn has_tasks(id: u64) -> bool {
    proc::live().any(|p| p.state != State::Zombie && !p.kthread && p.cg1.contains(&id))
}

/// cgroup.procs (tasks でなければ) と tasks の中身: 番号の小さい順で、同じものは 1 つ (Linux の pidlist_array_load)
fn pids_text(id: u64, procs: bool) -> String {
    let Some(g) = get(id) else { return String::new() };
    let (hid, top) = (g.hid, if g.parent == 0 { id } else { 0 });
    let mut v: Vec<u32> = proc::live()
        .filter(|p| p.state != State::Zombie && !p.kthread && (if top != 0 { cg_in(p, hid, top) == top } else { p.cg1.contains(&id) }))
        .map(|p| crate::ns::local_or_0(if procs { p.tgid } else { p.pid }))
        .filter(|&n| n > 0)
        .collect();
    crate::sort::heap(&mut v);
    v.dedup();
    v.iter().map(|p| format!("{}\n", p)).collect()
}

fn content(id: u64, f: u8) -> Result<String, i64> {
    let g = get(id).ok_or(-ENODEV)?;
    if FILES[f as usize].3 != 0 {
        return crate::cgroup::v1_read(id, FILES[f as usize].0);
    }
    Ok(match f {
        F_CLONE => format!("{}\n", g.clone as u8),
        F_NOTIFY => format!("{}\n", g.notify as u8),
        F_SANE => String::from("0\n"),
        F_AGENT => format!("{}\n", root_of(g.hid).map_or("", |r| r.agent.as_str())),
        F_PROCS => pids_text(id, true),
        _ => pids_text(id, false),
    })
}

fn write(id: u64, f: u8, b: &[u8]) -> Result<(), i64> {
    // 0 バイトはなにもしない (Linux の cgroup_file_write)
    if b.is_empty() {
        return Ok(());
    }
    let g = get(id).ok_or(-ENODEV)?;
    let text = core::str::from_utf8(b).map_err(|_| crate::why::inval())?;
    if FILES[f as usize].3 != 0 {
        return crate::cgroup::v1_write(id, FILES[f as usize].0, text);
    }
    match f {
        F_PROCS => attach(id, text, true),
        F_TASKS => attach(id, text, false),
        F_NOTIFY => {
            g.notify = crate::cgroup::kstrtoull(text)? != 0;
            Ok(())
        }
        F_CLONE => {
            g.clone = crate::cgroup::kstrtoull(text)? != 0;
            if g.parent == 0 {
                show_opts(g.hid);
            }
            Ok(())
        }
        F_AGENT => {
            if !crate::cred::current().capable(crate::cred::CAP_SYS_ADMIN) {
                return Err(-EPERM);
            }
            let hid = g.hid;
            if let Some(r) = root_of(hid) {
                r.agent = text.trim().chars().take(AGENT_MAX).collect();
            }
            show_opts(hid);
            Ok(())
        }
        // 読むだけのもの (Linux の cgroup_file_write: 書き方がなければ EINVAL)
        _ => Err(crate::why::inval()),
    }
}

// ---- ファイル ----

#[derive(Clone, Copy)]
enum Node {
    Dir(u64),
    File(u64, u8),
}

pub struct Cg1Inode {
    node: Node,
    fs: usize,
}

impl Cg1Inode {
    fn ino(&self) -> u64 {
        match self.node {
            Node::Dir(id) => id,
            Node::File(id, f) => id + 1 + f as u64,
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

/// ino が v1 の cgroup のファイルなら、その cgroup の番号と名前 (cgroup.event_control が知らせのファイルを見る: Linux の
/// memcg_write_event_control。ディレクトリやほかのファイルシステムのものは None)
pub fn file_of(ino: &InodeRef) -> Option<(u64, &'static str)> {
    match ino.as_any().downcast_ref::<Cg1Inode>()?.node {
        Node::File(id, f) => Some((id, FILES[f as usize].0)),
        Node::Dir(_) => None,
    }
}

/// id にそのファイルがあるか (根だけのものは根に、根にないものは根でないところに、controller のものはその木に)
fn file_on(id: u64, f: usize) -> bool {
    let Some(g) = get(id) else { return false };
    let (_, _, place, ctl) = FILES[f];
    let top = g.parent == 0;
    (ctl == 0 || root_of(g.hid).is_some_and(|r| r.mask & ctl != 0)) && !(place == ROOT_ONLY && !top) && !(place == NOT_ROOT && top)
}

fn kid(id: u64, name: &str) -> Option<u64> {
    get(id)?.kids.iter().copied().find(|&k| get(k).is_some_and(|c| c.name == name))
}

impl Inode for Cg1Inode {
    fn id(&self) -> (usize, u64) {
        (self.fs, self.ino())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn meta(&self) -> Meta {
        let (a, nlink) = match self.node {
            Node::Dir(id) => get(id).map_or((None, 2), |g| (Some(g.dir), 2 + g.kids.len() as u32)),
            Node::File(id, f) => (get(id).map(|g| g.files[f as usize]), 1),
        };
        let a = a.unwrap_or(Attr { mode: S_IFREG, uid: 0, gid: 0, mtime: 0, ctime: 0 });
        Meta { ino: self.ino(), mode: a.mode, nlink, uid: a.uid, gid: a.gid, size: 0, rdev: 0, blocks: 0, mtime: a.mtime, ctime: a.ctime, atime: a.mtime, btime: None }
    }

    fn read_at(&self, off: usize, buf: &mut [u8]) -> Result<usize, i64> {
        let Node::File(id, f) = self.node else { return Err(-EISDIR) };
        let s = content(id, f)?;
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
        write(id, f, b)?;
        Ok(b.len())
    }

    fn whole_write(&self) -> bool {
        true
    }

    fn gathers(&self) -> bool {
        true
    }

    fn truncate(&self, _: usize) -> Result<(), i64> {
        // O_TRUNC で開くのはかまわない (echo PID > tasks)
        Ok(())
    }

    fn readlink(&self) -> Result<String, i64> {
        Err(crate::why::inval())
    }

    fn lookup(&self, name: &str) -> Result<InodeRef, i64> {
        let Node::Dir(id) = self.node else { return Err(-ENOTDIR) };
        get(id).ok_or(-ENOENT)?;
        if let Some(f) = FILES.iter().position(|(n, _, _, _)| *n == name).filter(|&f| file_on(id, f)) {
            return Ok(Rc::new(Cg1Inode { node: Node::File(id, f as u8), fs: self.fs }));
        }
        let k = kid(id, name).ok_or(-ENOENT)?;
        Ok(Rc::new(Cg1Inode { node: Node::Dir(k), fs: self.fs }))
    }

    fn readdir(&self) -> Result<Vec<DirEntry>, i64> {
        let Node::Dir(id) = self.node else { return Err(-ENOTDIR) };
        let g = get(id).ok_or(-ENOENT)?;
        let mut v = Vec::new();
        for (f, (name, _, _, _)) in FILES.iter().enumerate().filter(|&(f, _)| file_on(id, f)) {
            v.push(DirEntry { name: (*name).into(), ino: id + 1 + f as u64, mode: g.files[f].mode });
        }
        for &k in &g.kids {
            if let Some(c) = get(k) {
                v.push(DirEntry { name: c.name.clone(), ino: k, mode: c.dir.mode });
            }
        }
        Ok(v)
    }

    /// mkdir (Linux の cgroup_mkdir)。ファイルは作れない (EACCES)、ほかは EPERM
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
        let hid = get(parent).ok_or(-ENODEV)?.hid;
        if FILES.iter().enumerate().any(|(f, (n, _, _, _))| *n == name && file_on(parent, f)) || kid(parent, name).is_some() {
            return Err(-EEXIST);
        }
        let c = crate::cred::current();
        let id = new_cg(hid, parent, name.into(), mode & 0o7777, (c.fsuid, c.fsgid), (c.fsuid, c.fsgid));
        crate::cgroup::v1_create(hid, id, parent);
        let now = crate::timer::epoch_ns();
        if let Some(p) = get(parent) {
            p.kids.push(id);
            p.dir.mtime = now;
            p.dir.ctime = now;
        }
        Ok(Rc::new(Cg1Inode { node: Node::Dir(id), fs: self.fs }))
    }

    fn link(&self, _: &str, _: &InodeRef) -> Result<(), i64> {
        Err(-EPERM)
    }

    /// rmdir (Linux の cgroup_destroy_locked: 中にタスクか子の cgroup があれば EBUSY)。ファイルは消せない
    fn unlink(&self, name: &str, rmdir: bool) -> Result<(), i64> {
        let Node::Dir(parent) = self.node else { return Err(-ENOTDIR) };
        get(parent).ok_or(-ENOENT)?;
        let Some(k) = kid(parent, name) else {
            let file = FILES.iter().enumerate().any(|(f, (n, _, _, _))| *n == name && file_on(parent, f));
            return Err(if file { if rmdir { -ENOTDIR } else { -EPERM } } else { -ENOENT });
        };
        if !rmdir {
            return Err(-EISDIR);
        }
        if has_tasks(k) || get(k).is_some_and(|c| !c.kids.is_empty()) {
            return Err(-EBUSY);
        }
        TREE.get().remove(&k);
        crate::cgroup::v1_destroy(k);
        // まだ指しているゾンビは木の根に
        for p in proc::live() {
            p.cg1.retain(|&c| c != k);
        }
        let now = crate::timer::epoch_ns();
        if let Some(p) = get(parent) {
            p.kids.retain(|&x| x != k);
            p.dir.mtime = now;
            p.dir.ctime = now;
        }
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
        crate::tmpfs::statfs_bytes(CGROUP_SUPER_MAGIC, 4096, 0, 0, 0, 0)
    }

    fn unmounted(&self) {
        maybe_destroy(self.fs);
    }
}
