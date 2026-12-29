// namespace: プロセスから見える世界を分ける (Linux と同じ CLONE_NEW* と unshare)
//   UTS  ホスト名 (uname の nodename、sethostname)
//   NET  ネットワーク: 中にあるのは lo だけ (Linux の新しい netns と同じ)。lo ははじめ DOWN で番地も道もなく
//        (127.0.0.1 へは ENETUNREACH、bind は EADDRNOTAVAIL)、SIOCSIFFLAGS か RTM_NEWLINK で UP にすると 127.0.0.1/8 と
//        ::1 ができる (DOWN にもどすと ::1 は消え、127.0.0.1 は残る)。netlink、ioctl、/proc/net に見えるのもそれだけ。
//        TCP と UDP は中どうしでだけ。外へはどこへも送れない (ENETUNREACH)。抽象名前空間の unix ソケット (@...) も分かれる
//   PID  プロセスの番号: 中では 1 から数え、中のプロセスだけが見える (getpid、kill、wait、/proc ...)。
//        unshare(CLONE_NEWPID) はそのあとに作る子から (Linux と同じ)。中の 1 番が終わると中のみなが終わる。
//        入れ子にでき、外のどの段からも、その段の番号で見える (はじめの namespace からは本当の番号)
//   CGROUP  cgroup の根: 作ったときにいた cgroup (Proc の cgroup の番号) を根に見せる (/proc/PID/cgroup のパスと、中で
//        かぶせた cgroup2 の根: cgroup.rs)。中身 (cgroup の木) は分けない
// clone(CLONE_NEW*) か unshare(CLONE_NEW*) で新しいものを作る。fork と exec で引き継ぐ (cred の中に持つ)
// 作るには root か no_new_privs が要る (aios には user namespace がないので、Linux のように root 以外を
// 止めるのではなく、できることが減るだけの namespace は、setuid のプログラムをだませない no_new_privs で許す)。
// 新しい UTS の中ではホスト名を変えられる (外には見えないので、root でなくても)
// /proc/PID/ns/uts は「uts:[番号]」へのリンク (同じものか見分けるため)。開くと nsfs の口 (NsInode: その namespace を
// 持っておく) になり、setns でそこへ入れる (下の「setns と nsfs」)
use crate::cell::{Bkl, Once, RefCell};
use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::Cell;

pub const CLONE_NEWUTS: u64 = 0x0400_0000;
pub const CLONE_NEWNET: u64 = 0x4000_0000;
pub const CLONE_NEWPID: u64 = 0x2000_0000;
pub const CLONE_NEWNS: u64 = 0x0002_0000;
pub const CLONE_NEWUSER: u64 = 0x1000_0000;
pub const CLONE_NEWIPC: u64 = 0x0800_0000;
pub const CLONE_NEWCGROUP: u64 = 0x0200_0000;

const EPERM: i64 = 1;
const EACCES: i64 = 13;

/// はじめからある namespace の番号 (Linux と同じ)
pub const INIT_UTS: u64 = 4026531838;
pub const INIT_NET: u64 = 4026531840;
pub const INIT_PID: u64 = 4026531836;
pub const INIT_MNT: u64 = 4026531841;
pub const INIT_USER: u64 = 4026531837;
pub const INIT_IPC: u64 = 4026531839;
pub const INIT_CGROUP: u64 = 4026531835;

static NEXT_ID: Bkl<u64> = Bkl::new(4026532000);

pub fn next_id() -> u64 {
    *NEXT_ID.get() += 1;
    *NEXT_ID.get()
}

/// UTS: ホスト名と、uname の形 (Uname: aios か linux)
pub struct Uts {
    pub id: u64,
    pub own: Own,
    pub name: RefCell<([u8; 64], usize)>,
    /// NIS のドメイン名 (uname の domainname、setdomainname)
    pub domain: RefCell<([u8; 64], usize)>,
    pub uname: core::cell::Cell<Uname>,
}

/// IPC: 番号だけ (System V の IPC (ipc.rs) の表は番号ごと。なくなったら、そこのものも消える)
pub struct Ipc {
    pub id: u64,
    pub own: Own,
}

impl Drop for Ipc {
    fn drop(&mut self) {
        if let Some(f) = *IPC_GONE.get() {
            f(self.id);
        }
    }
}

/// IPC の namespace がなくなったときに呼ぶもの (ipc.rs)
static IPC_GONE: crate::cell::Early<Option<fn(u64)>> = crate::cell::Early::new(None);

pub fn register_ipc_gone(f: fn(u64)) {
    IPC_GONE.set(Some(f));
}

/// NET: 番号 (中のソケットは番号で分ける) と lo の様子 (lo_state)
pub struct Net {
    pub id: u64,
    pub own: Own,
}

impl Drop for Net {
    fn drop(&mut self) {
        LO.get().remove(&self.id);
        if let Some(f) = *NET_GONE.get() {
            f(self.id);
        }
    }
}

/// NET の namespace がなくなったときに呼ぶもの (gate.rs)
static NET_GONE: crate::cell::Early<Option<fn(u64)>> = crate::cell::Early::new(None);

pub fn register_net_gone(f: fn(u64)) {
    NET_GONE.set(Some(f));
}

/// 分けた NET の lo: New ははじめ (DOWN、番地なし)、Up、Down は UP のあと DOWN か、番地だけ先に置いたもの (127.0.0.1/8 と local の道がある)
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lo {
    New,
    Up,
    Down,
}

impl Lo {
    /// 127.0.0.1/8 があるか (Linux の inetdev は DOWN にしても番地を消さない)
    pub fn has_v4(self) -> bool {
        self != Lo::New
    }
}

static LO: Bkl<alloc::collections::BTreeMap<u64, Lo>> = Bkl::new(alloc::collections::BTreeMap::new());

/// NET の番号 netns (0 ははじめのもの: lo はいつも UP) の lo の様子
pub fn lo_state(netns: u64) -> Lo {
    if netns == 0 { Lo::Up } else { LO.get().get(&netns).copied().unwrap_or(Lo::New) }
}

/// いまのプロセスが分けた NET の中なら、その lo の様子
pub fn net_lo() -> Option<Lo> {
    net().map(lo_state)
}

/// 分けた NET の中の口を変えてよいか (Linux の ns_capable(net->user_ns, CAP_NET_ADMIN)。Own::may)。はじめの NET は root
/// (CAP_NET_ADMIN)
pub fn net_admin() -> bool {
    let c = &crate::proc::current().cred;
    match &c.ns.net {
        Some(n) => n.own.may(c, crate::cred::CAP_NET_ADMIN),
        None => c.capable(crate::cred::CAP_NET_ADMIN),
    }
}

/// いまのプロセスの NET の lo を UP / DOWN に (分けた NET の中だけ。はじめの NET の lo は変えられない)
pub fn set_lo(up: bool) -> Result<(), i64> {
    let id = net().ok_or(-95)?; // EOPNOTSUPP
    if !net_admin() {
        return Err(-EPERM);
    }
    let now = lo_state(id);
    let next = match (up, now) {
        (true, _) => Lo::Up,
        (false, Lo::New) => Lo::New,
        (false, _) => Lo::Down,
    };
    LO.get().insert(id, next);
    Ok(())
}

/// いまのプロセスの分けた NET の lo に、UP にする前に 127.0.0.1/8 を置く (New のときだけ)
pub fn give_lo() -> Result<(), i64> {
    let id = net().ok_or(-95)?; // EOPNOTSUPP
    if lo_state(id) == Lo::New {
        LO.get().insert(id, Lo::Down);
    }
    Ok(())
}

/// PID: 中の番号を配る
/// CGROUP: 根の cgroup の番号 (cgroup のディレクトリの ino。はじめのものは 1: cgroup の木の根)
pub struct Cgroup {
    pub id: u64,
    pub own: Own,
    pub root: u64,
}

/// はじめの cgroup の namespace の根 (cgroup の木の根の番号)
pub const CGROUP_ROOT: u64 = 1;

/// PID の namespace (Linux の struct pid_namespace)。入れ子にでき、中のプロセスは外のどの段からも、その段の番号で見える
/// (Proc の vpid がいちばん内の番号、vpids が外の段のもの。はじめからあるものの番号は pid)
pub struct Pid {
    pub id: u64,
    pub own: Own,
    /// ひとつ外のもの (None は、はじめからあるもの)
    parent: Option<Rc<Pid>>,
    /// 深さ (はじめからあるもののすぐ内が 1)
    level: u32,
    next: Cell<u32>,
    /// 1 番のプロセス (child reaper) の大もとの番号。まだいなければ 0
    init: Cell<u32>,
    /// 1 番が終わった (終わるところ): もうプロセスを作れない (fork は ENOMEM)
    dead: Cell<bool>,
    /// 1 番は、中からは既定の動作のシグナルで終わらない (Linux の SIGNAL_UNKILLABLE)。フォールトなどの逃げられないもの
    /// (signal::force) が来たら外れる
    unkillable: Cell<bool>,
    /// 中からの reboot(2): 1 番の終わりの status にするシグナル
    reboot: Cell<i32>,
    /// 終わって回収されたが、そのグループかセッションにまだ人がいるもの (本当の番号, 中の番号)。Linux の struct pid は、
    /// PGID や SID として使われているあいだ残るので (a | b の a が先に終わっても、fg や kill(-a) がその番号でできる)
    gone: RefCell<Vec<(u32, u32)>>,
}

/// PID の namespace の深さの上限 (Linux の MAX_PID_NS_LEVEL)
const MAX_PID_NS_LEVEL: u32 = 32;

impl Pid {
    fn new(c: &crate::cred::Cred, parent: Option<Rc<Pid>>) -> Result<Rc<Pid>, i64> {
        const ENOSPC: i64 = 28;
        let level = parent.as_ref().map_or(0, |p| p.level) + 1;
        // 外の PID の namespace の持ち主が、いまのユーザーの namespace の外側 (か同じ) でなければだめ (create_pid_namespace の
        // in_userns)
        if parent.as_ref().is_some_and(|p| !inside_of(p.own.id(), &c.ns.user)) {
            return Err(crate::why::inval());
        }
        if level > MAX_PID_NS_LEVEL {
            return Err(-ENOSPC);
        }
        let own = Own::new(c, PID)?;
        Ok(Rc::new(Pid {
            id: next_id(),
            own,
            parent,
            level,
            next: Cell::new(0),
            init: Cell::new(0),
            dead: Cell::new(false),
            unkillable: Cell::new(true),
            reboot: Cell::new(0),
            gone: Default::default(),
        }))
    }

    fn gone(&self, f: impl Fn(&(u32, u32)) -> bool) -> Option<(u32, u32)> {
        self.gone.borrow().iter().copied().find(f)
    }

    /// さいごに渡した番号 (/proc/sys/kernel/ns_last_pid)
    pub fn last(&self) -> u32 {
        self.next.get()
    }

    /// 次は v の次から (前にはもどさない: 番号は使いまわさない)
    pub fn set_last(&self, v: u32) {
        self.next.set(self.next.get().max(v));
    }

    fn alloc(&self) -> u32 {
        let n = self.next.get() + 1;
        self.next.set(n);
        n
    }

    /// 1 番のプロセスの大もとの番号 (まだいなければ 0)
    pub fn init(&self) -> u32 {
        self.init.get()
    }

    /// 1 番が終わるところ: もうプロセスを作れなくする
    pub fn close(&self) {
        self.dead.set(true);
    }

    /// 中からの reboot(2) で決まった、1 番の終わりのシグナル (なければ 0)
    pub fn reboot(&self) -> i32 {
        self.reboot.get()
    }
}

/// これから子を作れるか (fork のはじめに)。1 番が終わったところには作れず (ENOMEM)、まだだれもいないところのはじめの人は
/// 1 番でなければならない (ns_last_pid を先に書いていれば EINVAL: Linux の alloc_pid)
pub fn may_fork(v: &Option<Rc<Pid>>) -> Result<(), i64> {
    const ENOMEM: i64 = 12;
    let Some(v) = v else { return Ok(()) };
    if v.dead.get() {
        return Err(-ENOMEM);
    }
    if v.init.get() == 0 && v.next.get() != 0 {
        return Err(crate::why::inval());
    }
    Ok(())
}

/// 作った子に、v とその外のそれぞれの段の番号をつける (Linux の alloc_pid)。はじめの人は 1 番 (child reaper) に
pub fn number(child: &mut crate::proc::Proc, v: Option<Rc<Pid>>) {
    if let Some(v) = &v {
        child.vpid = v.alloc();
        let mut up = v.parent.as_ref();
        while let Some(u) = up {
            child.vpids.push(u.alloc());
            up = u.parent.as_ref();
        }
        child.vpids.reverse();
        if v.init.get() == 0 && child.is_leader() {
            v.init.set(child.pid);
        }
    }
    child.pid_ns = v;
}

/// 2 つが同じ PID の namespace か
pub fn same_pid_ns(a: &Option<Rc<Pid>>, b: &Option<Rc<Pid>>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => Rc::ptr_eq(a, b),
        _ => false,
    }
}

/// p の番号を、PID の namespace v で (見えなければ None: Linux の task_pid_nr_ns)
pub fn nr_in(p: &crate::proc::Proc, v: &Option<Rc<Pid>>) -> Option<u32> {
    let Some(v) = v else { return Some(p.pid) };
    let mut t = p.pid_ns.as_ref()?;
    if Rc::ptr_eq(t, v) {
        return Some(p.vpid);
    }
    while t.level > v.level {
        t = t.parent.as_ref()?;
    }
    if Rc::ptr_eq(t, v) { p.vpids.get(v.level as usize - 1).copied() } else { None }
}

/// p は PID の namespace の 1 番 (中のプロセスの child reaper) か。なら、その namespace
pub fn init_of(p: &crate::proc::Proc) -> Option<&Rc<Pid>> {
    p.pid_ns.as_ref().filter(|v| v.init.get() == p.tgid)
}

/// 大もとの init (PID 1) も、逃げられないシグナルが来るまでは終わらせられない
static INIT_KILLABLE: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// 既定の動作のシグナルで終わらない人か (init と、PID の namespace の 1 番: Linux の SIGNAL_UNKILLABLE)
pub fn unkillable(p: &crate::proc::Proc) -> bool {
    if p.tgid == 1 {
        return !INIT_KILLABLE.load(core::sync::atomic::Ordering::Relaxed);
    }
    init_of(p).is_some_and(|v| v.unkillable.get())
}

/// 逃げられないシグナル (フォールトなど) が来た: もう守らない (Linux の force_sig_info_to_task)
pub fn make_killable(p: &crate::proc::Proc) {
    if p.tgid == 1 {
        INIT_KILLABLE.store(true, core::sync::atomic::Ordering::Relaxed);
    } else if let Some(v) = init_of(p) {
        v.unkillable.set(false);
    }
}

/// いまのプロセス (シグナルを送る人) が、t の PID の namespace から見えるか (外側にいれば見えない)
pub fn sees(t: &crate::proc::Proc) -> bool {
    nr_in(crate::proc::current(), &t.pid_ns).is_some()
}

/// PID の namespace の中からの reboot(2) (Linux の reboot_pid_ns): 1 番を SIGKILL で終わらせ、その親には RESTART なら
/// SIGHUP、POWER_OFF と HALT なら SIGINT で終わったように見せる。ほかの cmd は EINVAL
pub fn reboot(v: &Pid, sig: i32) {
    v.reboot.set(sig);
    crate::proc::kill_group(v.init.get(), crate::signal::SIGKILL);
}

/// プロセスの namespace (None ははじめからあるもの)。pid はこれから作る子の PID (自分のは Proc の pid_ns)
#[derive(Clone)]
pub struct Ns {
    pub uts: Option<Rc<Uts>>,
    pub net: Option<Rc<Net>>,
    pub pid: Option<Rc<Pid>>,
    /// マウントの表 (vfs.rs)
    pub mnt: Option<Rc<crate::vfs::MountNs>>,
    /// ユーザー (下の「ユーザーの namespace」)
    pub user: Option<Rc<User>>,
    pub ipc: Option<Rc<Ipc>>,
    pub cgroup: Option<Rc<Cgroup>>,
}

impl Ns {
    pub const INIT: Ns = Ns { uts: None, net: None, pid: None, mnt: None, user: None, ipc: None, cgroup: None };

    pub fn user_id(&self) -> u64 {
        self.user.as_ref().map_or(INIT_USER, |u| u.id)
    }

    pub fn mnt_id(&self) -> u64 {
        self.mnt.as_ref().map_or(INIT_MNT, |m| m.id)
    }

    pub fn pid_children_id(&self) -> u64 {
        self.pid.as_ref().map_or(INIT_PID, |p| p.id)
    }

    /// 番号 (/proc/PID/ns と lsns)
    pub fn uts_id(&self) -> u64 {
        self.uts.as_ref().map_or(INIT_UTS, |u| u.id)
    }

    pub fn net_id(&self) -> u64 {
        self.net.as_ref().map_or(INIT_NET, |n| n.id)
    }

    pub fn ipc_id(&self) -> u64 {
        self.ipc.as_ref().map_or(INIT_IPC, |n| n.id)
    }

    /// cgroup の namespace の根の cgroup (はじめのものは木の根)
    pub fn cgroup_root(&self) -> u64 {
        self.cgroup.as_ref().map_or(CGROUP_ROOT, |c| c.root)
    }
}

/// いまのプロセスの IPC の namespace の番号
pub fn ipc() -> u64 {
    crate::proc::current().cred.ns.ipc_id()
}

/// いまのプロセスが、いる IPC の namespace に cap の力を持つか
pub fn ipc_may(cap: u32) -> bool {
    let c = &crate::proc::current().cred;
    c.ns.ipc.as_ref().map_or_else(|| c.capable(cap), |n| n.own.may(c, cap))
}

/// 外の uid と gid が、いまの IPC の namespace の持ち主のユーザーの namespace に写っているか
pub fn ipc_maps(uid: u32, gid: u32) -> bool {
    crate::proc::current().cred.ns.ipc.as_ref().and_then(|n| n.own.by.user.as_ref()).is_none_or(|u| u.has(uid, gid))
}

/// いまのプロセスが分けた NET の中なら、その番号
pub fn net() -> Option<u64> {
    crate::proc::current().cred.ns.net.as_ref().map(|n| n.id)
}

/// flags の CLONE_NEW* のうち、扱えるもの
pub const SUPPORTED: u64 = CLONE_NEWUTS | CLONE_NEWNET | CLONE_NEWPID | CLONE_NEWNS | CLONE_NEWUSER | CLONE_NEWIPC | CLONE_NEWCGROUP;

/// cred の namespace を flags のぶん新しくする (clone の子と unshare)
pub fn renew(c: &mut crate::cred::Cred, flags: u64) -> Result<(), i64> {
    if flags & SUPPORTED == 0 {
        return Ok(());
    }
    // namespace を切っていれば (aios.off=ns)、入れずに作った Linux と同じ EINVAL
    if crate::parts::off(crate::parts::Part::Ns) {
        return Err(crate::why::inval());
    }
    // ユーザーの namespace はだれでも作れる (先に作る。中ではほかの namespace も、もうひとつ内のユーザーの namespace も作れる)。
    // Linux の create_user_ns の順: 深さと数の限り (ENOSPC)、chroot の中と、いまのところに写っていない人 (EPERM)
    if flags & CLONE_NEWUSER != 0 {
        const ENOSPC: i64 = 28;
        let level = c.ns.user.as_ref().map_or(0, |u| u.level) + 1;
        if level > MAX_USER_NS_LEVEL {
            return Err(-ENOSPC);
        }
        let by = Count::new(c, USER)?;
        if !crate::proc::current_root().is_empty() || !inode_mapped(c, c.euid, c.egid) {
            return Err(-EPERM);
        }
        // LSM (landlock の NAMESPACE_USE: Linux の security_namespace_init)
        crate::security::namespace_init(c, CLONE_NEWUSER)?;
        // setgroups を禁じたところの内では、はじめから禁じる
        let deny = c.ns.user.as_ref().is_some_and(|u| u.maps.deny());
        let setfcap = c.cap_eff >> crate::cred::CAP_SETFCAP & 1 != 0;
        let max = core::array::from_fn(|_| Cell::new(i32::MAX as u32));
        let (id, payer) = (next_id(), payer(c));
        let payer = if payer == 0 { 1 << 63 | id } else { payer };
        let u = Rc::new(User { id, by, level, payer, setfcap, max, maps: Maps::new(deny) });
        USERS.get().insert(u.id, Rc::downgrade(&u));
        c.ns.user = Some(u);
        c.enter_user_ns();
    }
    if flags & !CLONE_NEWUSER & SUPPORTED != 0 {
        // Linux の ns_capable(CAP_SYS_ADMIN): capability と LSM みな (landlock の CAPABILITY_USE、AppArmor の capability)。
        // ユーザーの namespace の中は、その中の CAP_SYS_ADMIN (exec で落としたものはだめ)。no_new_privs のときも、LSM は聞く
        if c.ns.user.is_some() {
            if !c.ns_cap(crate::cred::CAP_SYS_ADMIN) {
                return Err(-EPERM);
            }
        } else if !c.no_new_privs {
            if !c.capable(crate::cred::CAP_SYS_ADMIN) {
                return Err(-EPERM);
            }
        } else if !crate::security::capable(c, crate::cred::CAP_SYS_ADMIN, true) {
            return Err(-EPERM);
        }
        crate::security::namespace_init(c, flags & !CLONE_NEWUSER)?;
    }
    // 持ち主は、いっしょに作ったユーザーの namespace (あれば)。作る順 (番号の順: listns の並び) は Linux の
    // create_new_namespaces と同じ mnt、uts、ipc、pid、cgroup、net。数の限りをこえれば ENOSPC (Own::new)
    if flags & CLONE_NEWNS != 0 {
        // 根のマウントだけのもの: 根と cwd も / になり chroot から出るので、chroot の中では CAP_SYS_CHROOT も (setns と同じ)
        let empty = flags & crate::proc::CLONE_EMPTY_MNTNS != 0;
        if empty && crate::proc::chrooted() && !ns_capable(c, c.ns.user_id(), crate::cred::CAP_SYS_CHROOT) {
            return Err(-EPERM);
        }
        c.ns.mnt = Some(crate::vfs::new_mnt_ns(next_id(), Own::new(c, MNT)?, empty)?);
    }
    if flags & CLONE_NEWUTS != 0 {
        let name = current_name(c);
        let domain = current_domain(c);
        c.ns.uts = Some(Rc::new(Uts { id: next_id(), own: Own::new(c, UTS)?, name: RefCell::new(name), domain: RefCell::new(domain), uname: core::cell::Cell::new(current_uname(c)) }));
    }
    if flags & CLONE_NEWIPC != 0 {
        c.ns.ipc = Some(Rc::new(Ipc { id: next_id(), own: Own::new(c, IPC)? }));
    }
    if flags & CLONE_NEWPID != 0 {
        // これから作る子のところを、もう分けたか setns で変えていればだめ (Linux の copy_pid_ns)
        let active = &crate::proc::current().pid_ns;
        if !same_pid_ns(&c.ns.pid, active) {
            return Err(crate::why::inval());
        }
        c.ns.pid = Some(Pid::new(c, active.clone())?);
    }
    // 根は、いま (作るとき) いる cgroup (clone なら親のもの: Linux の copy_cgroup_ns は current の css_set)
    if flags & CLONE_NEWCGROUP != 0 {
        c.ns.cgroup = Some(Rc::new(Cgroup { id: next_id(), own: Own::new(c, CGROUP)?, root: crate::proc::current().cgroup }));
    }
    if flags & CLONE_NEWNET != 0 {
        c.ns.net = Some(Rc::new(Net { id: next_id(), own: Own::new(c, NET)? }));
    }
    Ok(())
}

// ---- ホスト名 ----

static HOSTNAME: Bkl<([u8; 64], usize)> = Bkl::new({
    let mut b = [0u8; 64];
    b[0] = b'a';
    b[1] = b'i';
    b[2] = b'o';
    b[3] = b's';
    (b, 4)
});

fn current_name(c: &crate::cred::Cred) -> ([u8; 64], usize) {
    match &c.ns.uts {
        Some(u) => *u.name.borrow(),
        None => *HOSTNAME.get(),
    }
}

/// いまのプロセスから見たホスト名
pub fn hostname() -> ([u8; 64], usize) {
    current_name(&crate::proc::current().cred)
}

/// ドメイン名 (Linux の UTS_DOMAINNAME の既定は "(none)")
static DOMAIN: Bkl<([u8; 64], usize)> = Bkl::new({
    let mut b = [0u8; 64];
    let s = b"(none)";
    let mut i = 0;
    while i < s.len() {
        b[i] = s[i];
        i += 1;
    }
    (b, s.len())
});

fn current_domain(c: &crate::cred::Cred) -> ([u8; 64], usize) {
    match &c.ns.uts {
        Some(u) => *u.domain.borrow(),
        None => *DOMAIN.get(),
    }
}

/// いまのプロセスから見たドメイン名
pub fn domainname() -> ([u8; 64], usize) {
    current_domain(&crate::proc::current().cred)
}

/// sethostname と setdomainname がしてよいか (Linux の ns_capable(uts_ns->user_ns, CAP_SYS_ADMIN))。はじめの UTS は
/// root だけ、新しく作った UTS では Own::may
pub fn uts_may_set() -> bool {
    let c = &crate::proc::current().cred;
    match &c.ns.uts {
        Some(u) => u.own.may(c, crate::cred::CAP_SYS_ADMIN),
        None => c.capable(crate::cred::CAP_SYS_ADMIN),
    }
}

/// ホスト名 (domain なら ドメイン名) を変える。check なら uts_may_set を見る (sysctl の書き手は呼ぶほうで見る)
pub fn set_uts_name(name: &[u8], domain: bool, check: bool) -> Result<(), i64> {
    if check && !uts_may_set() {
        return Err(-EPERM);
    }
    if name.len() > 64 {
        return Err(-22);
    }
    let mut b = [0u8; 64];
    b[..name.len()].copy_from_slice(name);
    let c = &crate::proc::current().cred;
    match (&c.ns.uts, domain) {
        (Some(u), false) => *u.name.borrow_mut() = (b, name.len()),
        (Some(u), true) => *u.domain.borrow_mut() = (b, name.len()),
        (None, false) => *HOSTNAME.get() = (b, name.len()),
        (None, true) => *DOMAIN.get() = (b, name.len()),
    }
    Ok(())
}

/// ホスト名を変える
pub fn set_hostname(name: &[u8], check: bool) -> Result<(), i64> {
    set_uts_name(name, false, check)
}

// ---- uname の形 ----

/// aios が手本にしている Linux の版 (test/linux-vm.sh の mainline、7.4)。linux の形の uname の release の頭と、vDSO の
/// 「Linux」の注釈 (glibc が起きるときに読む) に出す。手本を上げたらここも
pub const LINUX_VERSION: (u32, u32, u32) = (7, 4, 0);

/// uname (と /proc/sys/kernel/ostype、osrelease、/proc/version) の形。UTS の namespace ごとに持ち、新しい UTS は親のものを
/// 受けつぐ。/proc/sys/kernel/uname で切りかえる (書けるのはホスト名と同じ人)。
///   Aios (既定): sysname は aios、release は aios の版 (AIOS_RELEASE)
///   Linux: sysname は Linux、release は 7.4.0-aios-AIOS_RELEASE (手本の Linux の版が頭)。Linux のためのプログラムが
///     Linux だと思って動くように: glibc を静的につないだもの (公式の protoc など) は release の版を見て、3.7.0 より古いと
///     「FATAL: kernel too old」で止まる。config.guess などは uname -s で Linux を見る。aibox --image は中をこれにする
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Uname {
    Aios,
    Linux,
}

static UNAME: Bkl<Uname> = Bkl::new(Uname::Aios);

fn current_uname(c: &crate::cred::Cred) -> Uname {
    match &c.ns.uts {
        Some(u) => u.uname.get(),
        None => *UNAME.get(),
    }
}

/// いまのプロセスから見た uname の形 (起動のとき、まだプロセスがなければ、はじめの UTS のもの)
pub fn uname() -> Uname {
    current_uname(crate::proc::current_cred_ref())
}

/// uname の形を変える (いまのプロセスの UTS の)。許しは呼ぶほう (sysctl の書き手) で見る (ホスト名と同じ)
pub fn set_uname(u: Uname) {
    match &crate::proc::current().cred.ns.uts {
        Some(x) => x.uname.set(u),
        None => *UNAME.get() = u,
    }
}

/// いまのプロセスが自分の UTS の namespace の中で、それを変えてよいか (set_hostname の自分の UTS と同じ: CAP_SYS_ADMIN を
/// 持つものとして、LSM に聞く)
pub fn uts_admin() -> bool {
    let c = &crate::proc::current().cred;
    c.ns.uts.as_ref().is_some_and(|u| u.own.may(c, crate::cred::CAP_SYS_ADMIN))
}

/// UTS の namespace ごとの /proc/sys の値 (kernel/uname) の持ち主に見せるもの: 自分の UTS の中なら、いまのユーザーの
/// namespace の root (の外の番号。地図になければ 0)、ほかは root
pub fn uts_owner() -> (u32, u32) {
    if crate::proc::current_cred_ref().ns.uts.is_none() {
        return (0, 0);
    }
    (take_uid(0).unwrap_or(0), take_gid(0).unwrap_or(0))
}

/// NET の namespace ごとの /proc/sys/net の値 (sysctl.rs の NET_SCOPED) の持ち主に見せるもの (Linux の net_ctl_set_ownership):
/// 自分の NET の中なら、いまのユーザーの namespace の root、ほかは root
pub fn net_owner() -> (u32, u32) {
    if net().is_none() {
        return (0, 0);
    }
    (take_uid(0).unwrap_or(0), take_gid(0).unwrap_or(0))
}

/// uname の sysname (/proc/sys/kernel/ostype)
pub fn sysname() -> &'static str {
    match uname() {
        Uname::Aios => "aios",
        Uname::Linux => "Linux",
    }
}

/// uname の release (/proc/sys/kernel/osrelease)
pub fn release() -> alloc::string::String {
    match uname() {
        Uname::Aios => env!("AIOS_RELEASE").into(),
        Uname::Linux => {
            let (a, b, c) = LINUX_VERSION;
            alloc::format!("{}.{}.{}-aios-{}", a, b, c, env!("AIOS_RELEASE"))
        }
    }
}

/// uname の version。ここにカーネルの名前を出す (sysname は OS の名前の aios)
pub fn version() -> &'static str {
    match uname() {
        Uname::Aios => "#1 aikernel",
        Uname::Linux => "#1 SMP aikernel",
    }
}

// ---- PID の番号の読みかえ ----

/// 本当の番号 g のプロセス (スレッド) は、PID の namespace v から見ると何番か (見えなければ None)
fn global_in(g: u32, v: &Option<Rc<Pid>>) -> Option<u32> {
    let Some(n) = v else { return Some(g) };
    match crate::proc::find_any(g) {
        Some(t) => nr_in(t, v),
        None => n.gone(|x| x.0 == g).map(|x| x.1),
    }
}

/// いま、番号を見せる PID の namespace: いまのプロセスのもの (/proc を読んでいるあいだは、そのマウントのもの: view)
fn viewer() -> &'static Option<Rc<Pid>> {
    let p = crate::proc::current();
    p.pid_view.as_ref().unwrap_or(&p.pid_ns)
}

/// 落とすまで、to_local と to_global を PID の namespace v で。いまのままでよければ None
pub fn view(v: &Option<Rc<Pid>>) -> Option<View> {
    if same_pid_ns(v, viewer()) { None } else { Some(View(crate::proc::current().pid_view.replace(v.clone()))) }
}

pub struct View(Option<Option<Rc<Pid>>>);

impl Drop for View {
    fn drop(&mut self) {
        crate::proc::current().pid_view = self.0.take();
    }
}

/// いまのプロセスが、PID の namespace n の /proc をマウントしてよいか (Linux の proc_parse_pidns_param: 持ち主の CAP_SYS_ADMIN と、
/// 自分のか、その内のもの)
pub fn may_show(n: &Option<Rc<Pid>>) -> bool {
    let p = crate::proc::current();
    let mut at = n;
    let inside = loop {
        match at {
            _ if same_pid_ns(at, &p.pid_ns) => break true,
            Some(x) => at = &x.parent,
            None => break false,
        }
    };
    inside && may_mount(n.as_ref().map(|n| &n.own)).is_ok()
}

/// 持ち主が own (None ははじめから) の namespace のものを見せるファイルシステム (proc は PID、sysfs は NET、cgroup2 は cgroup) を、いまの
/// プロセスがマウントしてよいか (Linux の mount_capable: fc->user_ns の CAP_SYS_ADMIN)。だめなら EPERM。マウントの namespace だけを
/// 自分で作った人に、外のプロセスや cgroup の木は見せない
pub fn may_mount(own: Option<&Own>) -> Result<(), i64> {
    let Some(p) = crate::proc::try_current() else { return Ok(()) };
    if own.unwrap_or(&Own::INIT).may(&p.cred, crate::cred::CAP_SYS_ADMIN) { Ok(()) } else { Err(-crate::cred::EPERM) }
}

/// 本当の番号 g のプロセス (スレッド) は、いまのプロセスから見ると何番か (見えなければ None)
pub fn to_local(g: u32) -> Option<u32> {
    global_in(g, viewer())
}

/// 本当の番号 g の、いまのプロセスの PID の namespace から p のいる namespace までの、それぞれの段の番号 (タブで区切る。
/// 見えなければ 0。/proc/PID/status の NSpid や NSpgid、pidfd の fdinfo: Linux の task_state)
pub fn numbers(g: u32, p: &crate::proc::Proc) -> alloc::string::String {
    let me = viewer();
    let mut s = alloc::format!("{}", global_in(g, me).unwrap_or(0));
    let mut inner = Vec::new();
    let mut v = p.pid_ns.as_ref();
    while let Some(n) = v {
        if me.as_ref().is_some_and(|m| n.level <= m.level) {
            break;
        }
        inner.push(Some(n.clone()));
        v = n.parent.as_ref();
    }
    for n in inner.iter().rev() {
        s += &alloc::format!("\t{}", global_in(g, n).unwrap_or(0));
    }
    s
}

/// 親 (いまのプロセス) から見た、作ったばかりの子の番号 (まだ走らせていないので to_local では見つからない)
pub fn child_seen(child: &crate::proc::Proc) -> u32 {
    nr_in(child, &crate::proc::current().pid_ns).unwrap_or(child.pid)
}

/// 見えなければ 0 (getppid など)
pub fn local_or_0(g: u32) -> u32 {
    to_local(g).unwrap_or(0)
}

/// いまのプロセスから見た番号 l の、本当の番号 (なければ None)。終わって回収されていないもの (ゾンビ) も: Linux の
/// struct pid は回収されるまで残る (waitid(WNOWAIT) で待ったあとの wait4(pid)、kill(ゾンビ, 0)、/proc/PID)。
/// 前はゾンビを見ず、Go の os/exec (pidfd がないとき: waitid(P_PID, WNOWAIT) → wait4(pid)) が PID の namespace の中で
/// ECHILD になった (aibox --image の gitea が git を待てなかった)。中の番号は使いまわさないので、同じ番号はひとつだけ
pub fn to_global(l: u32) -> Option<u32> {
    global_of(l, viewer())
}

/// PID の namespace v の番号 l の、本当の番号 (なければ None)
fn global_of(l: u32, v: &Option<Rc<Pid>>) -> Option<u32> {
    let Some(n) = v else { return Some(l) };
    crate::proc::live().find(|p| nr_in(p, v) == Some(l)).map(|p| p.pid).or_else(|| n.gone(|x| x.1 == l).map(|x| x.0))
}

/// p を回収する (proc.rs の free_slot): グループかセッションの先頭で、まだ人がいれば、番号を覚えておく
pub fn reaped(p: &crate::proc::Proc) {
    if p.pid_ns.is_none() {
        return;
    }
    let first = p.is_leader() && (p.pgid == p.pid || p.sid == p.pid);
    let used = |g: u32| crate::proc::live().any(|q| q.is_leader() && q.pid != g && (q.pgid == g || q.sid == g));
    let keep = first && used(p.pid);
    let mut v = p.pid_ns.as_ref();
    while let Some(n) = v {
        if first {
            let nr = if n.level as usize > p.vpids.len() { p.vpid } else { p.vpids[n.level as usize - 1] };
            let mut l = n.gone.borrow_mut();
            l.retain(|x| used(x.0));
            if keep {
                l.push((p.pid, nr));
            }
        }
        // 終わるところで、中のみながいなくなるのを待っている 1 番を起こす (proc::zap_pid_ns)
        if n.dead.get() && n.init.get() != p.tgid {
            crate::proc::wake_parent(n.init.get());
        }
        v = n.parent.as_ref();
    }
}

/// システムコールの引数の pid (0 と -1 はそのまま、負は pgid)。見えなければ ESRCH
pub fn arg_pid(pid: i64) -> Result<i64, i64> {
    const ESRCH: i64 = 3;
    match pid {
        0 | -1 => Ok(pid),
        p if p > 0 => to_global(p as u32).map(|g| g as i64).ok_or(-ESRCH),
        p => to_global((-p) as u32).map(|g| -(g as i64)).ok_or(-ESRCH),
    }
}

// ---- ユーザーの namespace ----
// 中では、外の uid / gid を地図 (uid_map / gid_map) で読みかえて見せる (地図にない番号は 65534)。
// カーネルの中の資格情報 (cred) はいつも外の本当の番号のままなので、ファイルのパーミッションは外の番号で
// 判定する: 中の root (地図で 0 に見える人) でも、外の自分にできないことはできない。中の root にできるのは、
// その中だけのこと: ほかの namespace を作る (no_new_privs なしで)、その中で作ったマウントの namespace でのマウント。
// setuid / setgid のプログラムは、中では効かない (no_new_privs と同じ)。
// 地図は /proc/PID/uid_map と gid_map に一度だけ書く。root でない人は、作った人の uid (gid) 1 つだけを、
// gid_map は先に /proc/PID/setgroups に deny を書いてから (Linux と同じ)。入れ子にでき (コンテナの中のコンテナ)、地図の外の番号は
// ひとつ外の namespace のもの。中では、はじめの namespace の番号に直して持つ (Linux の uid_gid_map と同じ)

/// 地図にない番号 (Linux の overflowuid)
pub const OVERFLOW: u32 = 65534;

/// 入れ子の深さの限り (Linux の create_user_ns: はじめのものが 0 で、33 まで)
const MAX_USER_NS_LEVEL: u32 = 33;

pub struct User {
    pub id: u64,
    /// ひとつ外のユーザーの namespace と、そこで作った人 (euid。はじめの namespace の番号)
    by: Count,
    level: u32,
    payer: u64,
    /// 作った人が CAP_SETFCAP を持っていた (外の 0 を、自分で地図に書ける: Linux の parent_could_setfcap)
    setfcap: bool,
    /// ここと、この内で作れるものの数 (user.max_*)
    max: [Cell<u32>; KINDS],
    pub maps: Maps,
}

impl User {
    /// 外の uid と gid がどちらも写っているか (Linux の kuid_has_mapping と kgid_has_mapping)。show_uid の答えではわからない:
    /// 65536 個写した中 (コンテナ) では、写っている 65534 (nobody) も、写っていない番号と同じ OVERFLOW に見える
    // [lockless]
    fn has(&self, uid: u32, gid: u32) -> bool {
        up(&self.maps.uid, uid).is_some() && up(&self.maps.gid, gid).is_some()
    }
}

/// CPU をだれの分にするか (sched.rs の人ごとの組): root は 0、ほかの人は uid。ユーザーの namespace の中は、いちばん外のものを作った人の分で、
/// 作ったのが root なら、その namespace がまとめて 1 人 (中の uid は、作った人がいくつでも使えるので数えない)
pub fn payer(c: &crate::cred::Cred) -> u64 {
    c.ns.user.as_ref().map_or(c.uid as u64, |u| u.payer)
}

/// ユーザーの namespace を番号から (ns_capable が、持ち主の namespace を作った人を見る)
static USERS: Bkl<alloc::collections::BTreeMap<u64, alloc::rc::Weak<User>>> = Bkl::new(alloc::collections::BTreeMap::new());

impl Drop for User {
    fn drop(&mut self) {
        USERS.get().remove(&self.id);
    }
}

fn id_of(u: &Option<Rc<User>>) -> u64 {
    u.as_ref().map_or(INIT_USER, |u| u.id)
}

/// ユーザーの namespace u が、番号 out のものか、その内のものか (Linux の in_userns)
fn inside_of(out: u64, u: &Option<Rc<User>>) -> bool {
    let mut at = u;
    while id_of(at) != out {
        let Some(n) = at else { return false };
        at = &n.by.user;
    }
    true
}

/// c のいるユーザーの namespace が、番号 out のものか、その内のものか (Linux の current_in_userns)
pub fn in_userns(c: &crate::cred::Cred, out: u64) -> bool {
    inside_of(out, &c.ns.user)
}

// ---- 数の限り (Linux の kernel/ucount.c) ----
// namespace を 1 つ作ると、作った人 (いまのユーザーの namespace の euid) の数と、そのユーザーの namespace を作った人の (ひとつ
// 外での) 数、と、はじめのものまで足す。どこかで限り (user.max_*_namespaces) をこえれば ENOSPC。中の root が限りを下げれば、
// 中のみなが作れなくなる (bwrap --disable-userns は max_user_namespaces を 1 にして、もう 1 度入る)。inotify と、本当の uid だけで数える
// epoll とパイプ (Linux の user_struct) も、同じ表に: どれもカーネルのメモリにだけたまり、rss にも RLIMIT_AS にも出ない

const USER: usize = 0;
const PID: usize = 1;
const UTS: usize = 2;
const IPC: usize = 3;
const NET: usize = 4;
const MNT: usize = 5;
const CGROUP: usize = 6;
/// inotify の数 (user.max_inotify_instances) と見張りの数 (user.max_inotify_watches)
pub const INOTIFY: usize = 7;
pub const WATCHES: usize = 8;
/// ここから先は、ユーザーの namespace によらず本当の uid ごと (Linux の user_struct): epoll の登録 (fs.epoll.max_user_watches) と、
/// パイプのページ (fs.pipe-user-pages-hard)
pub const EPOLL: usize = 9;
pub const PIPES: usize = 10;
pub const KINDS: usize = 11;

/// はじめの限り (Linux の fork_init: max_threads / 2、inotify_user_setup: 見張りは RAM の 1% まで、eventpoll_init: 登録は RAM の 4% まで)
/// aios がえらんだちがい (pipe-hard): パイプのページは、はじめから RAM の 1/8 まで (Linux の既定は 0: 限りなし)
fn first_max(kind: usize) -> usize {
    let ram = crate::memlayout::ram_size();
    match kind {
        INOTIFY => 128,
        WATCHES => (ram / 100 / 1280).clamp(8192, 1 << 20),
        EPOLL => ram / 25 / 192,
        PIPES => ram / crate::memlayout::PGSIZE / 8,
        _ => (crate::proc::max_threads() / 2) as usize,
    }
}

/// はじめのユーザーの namespace の限り
static INIT_MAX: Bkl<[Option<u32>; KINDS]> = Bkl::new([None; KINDS]);
/// (ユーザーの namespace, uid) の、いまある数
static COUNTS: Bkl<alloc::collections::BTreeMap<(u64, u32), [u32; KINDS]>> = Bkl::new(alloc::collections::BTreeMap::new());

fn limit(u: &Option<Rc<User>>, kind: usize) -> u32 {
    match u {
        Some(u) => u.max[kind].get(),
        None => init_max(kind),
    }
}

/// はじめのユーザーの namespace の限り (/proc/sys/fs のもの)
pub fn init_max(kind: usize) -> u32 {
    INIT_MAX.get()[kind].unwrap_or_else(|| first_max(kind) as u32)
}

pub fn set_init_max(kind: usize, v: u32) {
    INIT_MAX.get()[kind] = Some(v);
}

/// いまのプロセスのユーザーの namespace の限り (/proc/sys/user/max_*)
pub fn max(kind: usize) -> u32 {
    limit(&crate::proc::current_cred_ref().ns.user, kind)
}

pub fn set_max(kind: usize, v: u32) {
    match &crate::proc::current_cred_ref().ns.user {
        Some(u) => u.max[kind].set(v),
        None => set_init_max(kind, v),
    }
}

/// n こぶんの数: なくなると返す。user は作った人のいたユーザーの namespace (これがあるあいだ、なくならない)
pub struct Count {
    user: Option<Rc<User>>,
    uid: u32,
    n: u32,
    kind: usize,
}

impl Default for Count {
    fn default() -> Count {
        Count::INIT
    }
}

impl Count {
    /// はじめからあるもの (数えない)
    const INIT: Count = Count { user: None, uid: 0, n: 0, kind: 0 };

    /// c の数 (まだ 0 こ)。kind が EPOLL から先なら、本当の uid だけの
    pub fn of(c: &crate::cred::Cred, kind: usize) -> Count {
        let flat = kind >= EPOLL;
        Count { user: if flat { None } else { c.ns.user.clone() }, uid: if flat { c.uid } else { c.euid }, n: 0, kind }
    }

    fn new(c: &crate::cred::Cred, kind: usize) -> Result<Count, i64> {
        let mut n = Count::of(c, kind);
        n.resize(1)?;
        Ok(n)
    }

    /// n こにする。ふやすと、どこかで限りをこえるなら ENOSPC (そのまま)
    pub fn resize(&mut self, n: u32) -> Result<(), i64> {
        const ENOSPC: i64 = 28;
        let more = n.saturating_sub(self.n);
        if more != 0 && self.chain().any(|(u, uid)| COUNTS.get().get(&(id_of(u), uid)).map_or(0, |a| a[self.kind]).saturating_add(more) > limit(u, self.kind)) {
            return Err(-ENOSPC);
        }
        self.put(n);
        Ok(())
    }

    /// 限りを見ずに n こにする。答えは、この人がいま持っている数
    pub fn put(&mut self, n: u32) -> u32 {
        let mut held = 0;
        for (i, (u, uid)) in self.chain().enumerate() {
            let key = (id_of(u), uid);
            let a = COUNTS.get().entry(key).or_default();
            a[self.kind] = a[self.kind].saturating_sub(self.n).saturating_add(n);
            if i == 0 {
                held = a[self.kind];
            }
            if a.iter().all(|&n| n == 0) {
                COUNTS.get().remove(&key);
            }
        }
        self.n = n;
        held
    }

    /// (ユーザーの namespace, そこでの作った人) を、はじめのものまで
    fn chain(&self) -> impl Iterator<Item = (&Option<Rc<User>>, u32)> {
        core::iter::successors(Some(self), |c| c.user.as_ref().map(|u| &u.by)).map(|c| (&c.user, c.uid))
    }
}

impl Drop for Count {
    fn drop(&mut self) {
        if self.n != 0 {
            self.put(0);
        }
    }
}

/// namespace (ユーザーのもののほか) の持ち主 (Linux の ns->user_ns)
pub struct Own {
    by: Count,
    /// 作った人は no_new_privs だった (aios は、力がなくても作らせる: renew)
    nnp: bool,
}

impl Own {
    /// はじめからあるもの
    pub const INIT: Own = Own { by: Count::INIT, nnp: false };

    fn new(c: &crate::cred::Cred, kind: usize) -> Result<Own, i64> {
        Ok(Own { by: Count::new(c, kind)?, nnp: c.no_new_privs })
    }

    /// 持ち主のユーザーの namespace の番号
    pub fn id(&self) -> u64 {
        id_of(&self.by.user)
    }

    /// c が、この namespace のものに cap の力を持つか (Linux の ns_capable(ns->user_ns, cap))。no_new_privs の人が力なしに
    /// 作ったものでは、その中の no_new_privs の人も (外には見えないし、setuid のプログラムをだませない)。LSM は聞く
    pub fn may(&self, c: &crate::cred::Cred, cap: u32) -> bool {
        self.lent(c) && crate::security::capable(c, cap, true) || capable_in(c, &self.by.user, cap)
    }

    /// no_new_privs の人が力なしに作ったものの、no_new_privs の人か
    pub fn lent(&self, c: &crate::cred::Cred) -> bool {
        self.nnp && c.no_new_privs
    }
}

/// (中の番号, 外の番号, いくつ) の並び。どれも書けるのは 1 度だけなので、Once に (大きなロックなしの stat や許しも読む:
/// syscall::fast)。入っていなければ、まだ書いていない
pub struct Maps {
    pub uid: Once<Map>,
    pub gid: Once<Map>,
    /// projid_map (ディスクの割りあての project id: aios は使わない。覚えて見せるだけ)
    pub projid: Once<Map>,
    pub setgroups_deny: core::sync::atomic::AtomicBool,
}

impl Maps {
    fn of(&self, f: IdFile) -> &Once<Map> {
        match f {
            IdFile::Uid => &self.uid,
            IdFile::Gid => &self.gid,
            _ => &self.projid,
        }
    }

    fn new(deny: bool) -> Maps {
        Maps { uid: Once::new(), gid: Once::new(), projid: Once::new(), setgroups_deny: core::sync::atomic::AtomicBool::new(deny) }
    }

    fn deny(&self) -> bool {
        self.setgroups_deny.load(core::sync::atomic::Ordering::Relaxed)
    }
}

/// 地図の 1 行: (中の番号, 外の番号, いくつ)
type Line = (u32, u32, u32);

/// 地図 1 つ (Linux の uid_gid_map)。5 行 (UID_GID_MAP_MAX_BASE_EXTENTS) までは、ここに。それより多ければ (340 行まで)、中の番号の
/// 順と外の番号の順の 2 つの表に
pub struct Map {
    n: usize,
    e: [Line; 5],
    more: Option<alloc::boxed::Box<[Vec<Line>; 2]>>,
}

impl Map {
    fn new(mut v: Vec<Line>) -> Map {
        let mut m = Map { n: v.len(), e: [(0, 0, 0); 5], more: None };
        if let Some(e) = m.e.get_mut(..v.len()) {
            e.copy_from_slice(&v);
        } else {
            v.sort_unstable_by_key(|e| e.0);
            let mut out = v.clone();
            out.sort_unstable_by_key(|e| e.1);
            m.more = Some(alloc::boxed::Box::new([v, out]));
        }
        m
    }

    fn lines(&self) -> &[Line] {
        self.more.as_ref().map_or_else(|| &self.e[..self.n], |m| &m[0])
    }

    /// 番号 x (out なら外の、でなければ中の) の行
    // [lockless]
    fn find(&self, out: bool, x: u32) -> Option<&Line> {
        let key = |e: &Line| if out { e.1 } else { e.0 };
        let hit = |e: &&Line| x >= key(e) && x - key(e) < e.2;
        match &self.more {
            None => self.e[..self.n].iter().find(hit),
            Some(m) => {
                let v = &m[out as usize];
                v[..v.partition_point(|e| key(e) <= x)].last().filter(hit)
            }
        }
    }
}

/// /proc/PID/uid_map などに書いたもの (1 行に 1 つ: 中、外、いくつ)。1 ページより短く、340 行 (UID_GID_MAP_MAX_EXTENTS) まで
fn parse_map(text: &[u8]) -> Result<Vec<Line>, i64> {
    let text = core::str::from_utf8(text).ok().filter(|t| t.len() < 4096).ok_or_else(crate::why::inval)?;
    let mut v: Vec<Line> = Vec::new();
    for l in text.strip_suffix('\n').unwrap_or(text).split('\n') {
        let f: Option<Vec<u32>> = l.split_ascii_whitespace().map(|x| x.parse().ok()).collect();
        let Some(&[i, o, n]) = f.as_deref() else { return Err(crate::why::inval()) };
        // 中の番号も外の番号も、重なってはいけない (mappings_overlap)
        let over = |a: u32, b: u32, m: u32| a < b + m && b < a + n;
        if n == 0 || i.checked_add(n).is_none() || o.checked_add(n).is_none() || v.len() == 340 || v.iter().any(|&(a, b, m)| over(i, a, m) || over(o, b, m)) {
            return Err(crate::why::inval());
        }
        v.push((i, o, n));
    }
    Ok(v)
}

/// 中の番号の続き (ins から n こ) を外の番号に (Linux の map_id_range_down: まるごと 1 つの行に入っていなければ、ない)
// [lockless]
fn down(map: &Once<Map>, ins: u32, n: u32) -> Option<u32> {
    map.get()?.find(false, ins).filter(|e| n <= e.2 - (ins - e.0)).map(|e| e.1 + (ins - e.0))
}

/// 外の番号を中の番号に
// [lockless]
fn up(map: &Once<Map>, out: u32) -> Option<u32> {
    map.get()?.find(true, out).map(|e| e.0 + (out - e.1))
}

// [lockless]
fn inside(map: &Once<Map>, out: u32) -> u32 {
    up(map, out).unwrap_or(OVERFLOW)
}

// [lockless]
fn outside(map: &Once<Map>, ins: u32) -> Option<u32> {
    down(map, ins, 1)
}

/// いまのプロセスから見た uid (外の番号 u を中の番号に)
// [lockless]
pub fn show_uid(u: u32) -> u32 {
    match &crate::proc::current_cred_ref().ns.user {
        Some(n) => inside(&n.maps.uid, u),
        None => u,
    }
}

/// show_uid と同じだが、地図にないものは -1 (from_kuid: /proc/PID/loginuid)
pub fn show_uid_raw(u: u32) -> u32 {
    match &crate::proc::current_cred_ref().ns.user {
        Some(n) => up(&n.maps.uid, u).unwrap_or(u32::MAX),
        _ => u,
    }
}

/// show_uid_raw の gid
pub fn show_gid_raw(g: u32) -> u32 {
    match &crate::proc::current_cred_ref().ns.user {
        Some(n) => up(&n.maps.gid, g).unwrap_or(u32::MAX),
        _ => g,
    }
}

// [lockless]
pub fn show_gid(g: u32) -> u32 {
    match &crate::proc::current_cred_ref().ns.user {
        Some(n) => inside(&n.maps.gid, g),
        None => g,
    }
}

/// c のユーザーの namespace の root (中の 0) が外の uid u か (Linux の uid_eq(u, make_kuid(ns, 0)))。はじめの namespace
/// なら 0。中で 0 を写していなければ、だれも root でない
// [lockless]
pub fn is_root_kuid(c: &crate::cred::Cred, u: u32) -> bool {
    match &c.ns.user {
        Some(n) => outside(&n.maps.uid, 0) == Some(u),
        None => u == 0,
    }
}

/// setgroups ができる namespace か (Linux の userns_may_setgroups: gid_map を書いたあとで、setgroups が deny でない)。
/// はじめの namespace ならいつも
pub fn may_setgroups(c: &crate::cred::Cred) -> bool {
    match &c.ns.user {
        Some(n) => {
            n.maps.gid.get().is_some() && !n.maps.deny()
        }
        None => true,
    }
}

/// 外の uid u が、c のユーザーの namespace かその外の namespace の root か (Linux の rootid_owns_currentns: ファイルの
/// capability の rootid)
pub fn rootid_owns(c: &crate::cred::Cred, u: u32) -> bool {
    let mut at = &c.ns.user;
    while let Some(n) = at {
        if outside(&n.maps.uid, 0) == Some(u) {
            return true;
        }
        at = &n.by.user;
    }
    u == 0
}

/// 持ち主 uid と組 gid の inode が、c のユーザーの namespace に写っているか (Linux の privileged_wrt_inode_uidgid)。
/// はじめの namespace ならいつも
// [lockless]
pub fn inode_mapped(c: &crate::cred::Cred, uid: u32, gid: u32) -> bool {
    match &c.ns.user {
        Some(n) => n.has(uid, gid),
        None => true,
    }
}

/// システムコールの引数の uid (中の番号) を外の番号に。地図になければ EINVAL。-1 はどこでも EINVAL (Linux の uid_valid: 「変えない」
/// の -1 は、呼ぶほうが先に分ける)。前は -1 をそのまま通していて、中の root が setuid(-1) でだれでもない番号になれた
pub fn take_uid(u: u32) -> Result<u32, i64> {
    match &crate::proc::current_cred_ref().ns.user {
        _ if u == u32::MAX => Err(crate::why::inval()),
        Some(n) => outside(&n.maps.uid, u).ok_or_else(|| crate::why::inval()),
        None => Ok(u),
    }
}

pub fn take_gid(g: u32) -> Result<u32, i64> {
    match &crate::proc::current_cred_ref().ns.user {
        _ if g == u32::MAX => Err(crate::why::inval()),
        Some(n) => outside(&n.maps.gid, g).ok_or_else(|| crate::why::inval()),
        None => Ok(g),
    }
}

/// /proc/PID の uid_map、gid_map、setgroups、projid_map
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IdFile {
    Uid,
    Gid,
    Setgroups,
    Projid,
}

/// それを開いた口: 開いたときの、そのプロセスのユーザーの namespace と、開いた人 (Linux の seq->private と file->f_cred)。力は
/// 書く人でなく、開いた人のものでも見る: 開いた口を setuid のプログラムにわたして、書かせられない
pub struct MapFile {
    ns: Option<Rc<User>>,
    by: crate::cred::Cred,
}

impl MapFile {
    /// c の uid_map などを、いまのプロセスが開く。setgroups を書くためなら、そのユーザーの namespace に CAP_SYS_ADMIN が要る
    /// (proc_setgroups_open: EACCES)
    pub fn open(c: &crate::cred::Cred, f: IdFile, write: bool) -> Result<Rc<MapFile>, i64> {
        let by = crate::proc::current_cred_ref().clone();
        if f == IdFile::Setgroups && write && !capable_in(&by, &c.ns.user, crate::cred::CAP_SYS_ADMIN) {
            return Err(-EACCES);
        }
        Ok(Rc::new(MapFile { ns: c.ns.user.clone(), by }))
    }

    /// 中身 (はじめの namespace は 0 0 4294967295)。外の番号は、開いた人の namespace のもの (同じ namespace から見るなら、ひとつ
    /// 外のもの)。写っていなければ -1 (Linux の uid_m_show)
    pub fn text(&self, f: IdFile) -> alloc::string::String {
        if f == IdFile::Setgroups {
            return if self.ns.as_ref().is_some_and(|u| u.maps.deny()) { "deny\n" } else { "allow\n" }.into();
        }
        let Some(u) = &self.ns else { return "         0          0 4294967295\n".into() };
        let low = if id_of(&self.by.ns.user) == u.id { &u.by.user } else { &self.by.ns.user };
        let show = |o: u32| match low {
            Some(l) => up(l.maps.of(f), o).unwrap_or(u32::MAX),
            None => o,
        };
        u.maps.of(f).get().map_or(&[][..], Map::lines).iter().map(|&(i, o, n)| alloc::format!("{:>10} {:>10} {:>10}\n", i, show(o), n)).collect()
    }

    /// 書く (Linux の map_write と proc_setgroups_write)
    pub fn write(&self, f: IdFile, off: usize, text: &[u8]) -> Result<(), i64> {
        if off != 0 {
            return Err(crate::why::inval());
        }
        if f == IdFile::Setgroups { self.write_setgroups(text) } else { self.write_map(f, text) }
    }

    /// 地図は 1 度だけ。開いた人は、その namespace かひとつ外にいて、その namespace に力 (CAP_SYS_ADMIN) を持つ人。写してよいのは
    /// (new_idmap_permitted)、作った人なら自分の番号 1 つだけ (gid は setgroups を禁じてから)、ほかは開いた人も書く人も外に
    /// CAP_SETUID (CAP_SETGID) を持つときだけ。projid には、ケーパビリティは要らない
    fn write_map(&self, f: IdFile, text: &[u8]) -> Result<(), i64> {
        use crate::cred::{CAP_SETFCAP, CAP_SETGID, CAP_SETUID, CAP_SYS_ADMIN};
        let u = self.ns.as_ref().ok_or(-EPERM)?;
        let (by, out) = (&self.by, &u.by.user);
        let inside = by.ns.user_id() == u.id;
        let m = u.maps.of(f);
        if !inside && by.ns.user_id() != id_of(out) || m.get().is_some() || f != IdFile::Projid && !capable_in(by, &self.ns, CAP_SYS_ADMIN) {
            return Err(-EPERM);
        }
        let mut map = parse_map(text)?;
        let low = |id: u32, n: u32| out.as_ref().map_or(Some(id), |o| down(o.maps.of(f), id, n));
        // 外の 0 を写せるのは、外に CAP_SETFCAP を持つ (持っていた) 人だけ (verify_root_map: 中で作ったファイルの capability が、
        // 外の root のものとして効くので)
        let zero = f == IdFile::Uid && map.iter().any(|e| e.1 == 0);
        if zero && !if inside { u.setfcap } else { capable_in(by, out, CAP_SETFCAP) } {
            return Err(-EPERM);
        }
        let own = |id: u32| u.by.uid == by.euid && matches!(map[..], [(_, o, 1)] if low(o, 1) == Some(id));
        let both = |cap: u32| capable_in(crate::proc::current_cred_ref(), out, cap) && capable_in(by, out, cap);
        let ok = match f {
            IdFile::Uid => own(by.euid) || both(CAP_SETUID),
            IdFile::Gid => own(by.egid) && u.maps.deny() || both(CAP_SETGID),
            _ => true,
        };
        if !ok {
            return Err(-EPERM);
        }
        for e in &mut map {
            e.1 = low(e.1, e.2).ok_or(-EPERM)?;
        }
        // もう書いてあれば EPERM
        if m.set(Map::new(map)) { Ok(()) } else { Err(-EPERM) }
    }

    /// "allow" か "deny"。禁じられるのは gid_map を書く前だけで、禁じたものは、もう許せない
    fn write_setgroups(&self, text: &[u8]) -> Result<(), i64> {
        // はじめの namespace は、gid_map がもうあって、禁じていない
        let (set, deny) = self.ns.as_ref().map_or((true, false), |u| (u.maps.gid.get().is_some(), u.maps.deny()));
        match core::str::from_utf8(text).map(|t| t.trim_end()) {
            Ok("allow") if !deny => {}
            Ok("deny") if !set => {
                if let Some(u) = &self.ns {
                    u.maps.setgroups_deny.store(true, core::sync::atomic::Ordering::Relaxed);
                }
            }
            Ok("deny" | "allow") => return Err(-EPERM),
            _ => return Err(crate::why::inval()),
        }
        Ok(())
    }
}

// ---- setns と nsfs (Linux の kernel/nsproxy.c と fs/nsfs.c) ----

/// namespace そのもの (None ははじめからあるもの)。nsfs の口が持ち、setns がそれへ入れる
#[derive(Clone)]
pub enum Which {
    Uts(Option<Rc<Uts>>),
    Ipc(Option<Rc<Ipc>>),
    Net(Option<Rc<Net>>),
    Mnt(Option<Rc<crate::vfs::MountNs>>),
    Pid(Option<Rc<Pid>>),
    User(Option<Rc<User>>),
    Cgroup(Option<Rc<Cgroup>>),
}

impl Which {
    /// CLONE_NEW* (Linux の ns_type)
    pub fn flag(&self) -> u64 {
        match self {
            Which::Uts(_) => CLONE_NEWUTS,
            Which::Ipc(_) => CLONE_NEWIPC,
            Which::Net(_) => CLONE_NEWNET,
            Which::Mnt(_) => CLONE_NEWNS,
            Which::Pid(_) => CLONE_NEWPID,
            Which::User(_) => CLONE_NEWUSER,
            Which::Cgroup(_) => CLONE_NEWCGROUP,
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Which::Uts(_) => "uts",
            Which::Ipc(_) => "ipc",
            Which::Net(_) => "net",
            Which::Mnt(_) => "mnt",
            Which::Pid(_) => "pid",
            Which::User(_) => "user",
            Which::Cgroup(_) => "cgroup",
        }
    }

    /// 番号 (/proc/PID/ns のリンクの [N] と、nsfs の inode の番号)
    pub fn id(&self) -> u64 {
        match self {
            Which::Uts(u) => u.as_ref().map_or(INIT_UTS, |u| u.id),
            Which::Ipc(i) => i.as_ref().map_or(INIT_IPC, |i| i.id),
            Which::Net(n) => n.as_ref().map_or(INIT_NET, |n| n.id),
            Which::Mnt(m) => m.as_ref().map_or(INIT_MNT, |m| m.id),
            Which::Pid(p) => p.as_ref().map_or(INIT_PID, |p| p.id),
            Which::User(u) => u.as_ref().map_or(INIT_USER, |u| u.id),
            Which::Cgroup(c) => c.as_ref().map_or(INIT_CGROUP, |c| c.id),
        }
    }

    /// 持ち主のユーザーの namespace (ユーザーの namespace はそれ自身: 入るには、その中の CAP_SYS_ADMIN)
    fn owner(&self) -> &Option<Rc<User>> {
        let own = match self {
            Which::Uts(u) => u.as_ref().map(|u| &u.own),
            Which::Ipc(i) => i.as_ref().map(|i| &i.own),
            Which::Net(n) => n.as_ref().map(|n| &n.own),
            Which::Mnt(m) => m.as_ref().map(|m| &m.own),
            Which::Pid(p) => p.as_ref().map(|p| &p.own),
            Which::Cgroup(c) => c.as_ref().map(|c| &c.own),
            Which::User(u) => return u,
        };
        own.map_or(&None, |o| &o.by.user)
    }
}

/// c が、番号 owner のユーザーの namespace の持ち物に cap の力を持つか (Linux の ns_capable)。もうない namespace のものは、はじめの
/// namespace の人だけ
pub fn ns_capable(c: &crate::cred::Cred, owner: u64, cap: u32) -> bool {
    if owner == INIT_USER {
        return c.capable(cap);
    }
    capable_in(c, &USERS.get().get(&owner).and_then(|w| w.upgrade()), cap)
}

/// c が、ユーザーの namespace u の持ち物に cap の力を持つか (Linux の cap_capable)。自分のところのものは capability で。内のものは、
/// ひとつ外でそれを作った人 (euid が同じ) ならみな、でなければ自分のところまで外へたどって capability で。外のものと、となりの
/// ものにはない。LSM は聞く
fn capable_in(c: &crate::cred::Cred, u: &Option<Rc<User>>, cap: u32) -> bool {
    let (mine, level) = (c.ns.user_id(), c.ns.user.as_ref().map_or(0, |u| u.level));
    let mut at = u;
    while let Some(n) = at {
        if n.id == mine {
            return c.ns_cap(cap);
        }
        if n.level <= level {
            return false;
        }
        if id_of(&n.by.user) == mine && n.by.uid == c.euid {
            return crate::security::capable(c, cap, true);
        }
        at = &n.by.user;
    }
    c.capable(cap)
}

/// nsfs の口 (/proc/PID/ns/X を開いたもの): namespace を持っておく (閉じるまでなくならない)。0444 のふつうのファイルで、
/// inode の番号が namespace の番号。読み書きはできない (EINVAL)
pub struct NsInode {
    pub which: Which,
}

/// nsfs のハンドルの種類 (name_to_handle_at)
const FILEID_NSFS: i32 = 0xf1;
static NSFS: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

fn nsfs_id() -> usize {
    use core::sync::atomic::Ordering::Relaxed;
    match NSFS.load(Relaxed) {
        0 => {
            let id = crate::vfs::new_fs_id();
            NSFS.store(id, Relaxed);
            id
        }
        id => id,
    }
}

impl crate::vfs::Inode for NsInode {
    fn id(&self) -> (usize, u64) {
        (nsfs_id(), self.which.id())
    }

    fn meta(&self) -> crate::vfs::Meta {
        crate::vfs::Meta { ino: self.which.id(), mode: crate::vfs::S_IFREG | 0o444, nlink: 1, uid: 0, gid: 0, size: 0, rdev: 0, blocks: 0, mtime: 0, ctime: 0, atime: 0, btime: None }
    }

    fn as_any(&self) -> &dyn core::any::Any {
        self
    }

    fn read_at(&self, _off: usize, _buf: &mut [u8]) -> Result<usize, i64> {
        Err(crate::why::inval())
    }

    fn write_at(&self, _off: usize, _buf: &[u8]) -> Result<usize, i64> {
        Err(crate::why::inval())
    }

    fn truncate(&self, _len: usize) -> Result<(), i64> {
        Err(crate::why::inval())
    }

    fn readlink(&self) -> Result<alloc::string::String, i64> {
        Err(crate::why::inval())
    }

    fn lookup(&self, _name: &str) -> Result<crate::vfs::InodeRef, i64> {
        Err(-20)
    }

    fn readdir(&self) -> Result<Vec<crate::vfs::DirEntry>, i64> {
        Err(-20)
    }

    fn create(&self, _name: &str, _mode: u32, _node: crate::vfs::NewNode) -> Result<crate::vfs::InodeRef, i64> {
        Err(-20)
    }

    fn link(&self, _name: &str, _target: &crate::vfs::InodeRef) -> Result<(), i64> {
        Err(-20)
    }

    fn unlink(&self, _name: &str, _rmdir: bool) -> Result<(), i64> {
        Err(-20)
    }

    fn rename(&self, _old: &str, _newdir: &crate::vfs::InodeRef, _new: &str) -> Result<(), i64> {
        Err(-20)
    }

    fn set_mode(&self, _mode: u32) -> Result<(), i64> {
        Err(-EPERM)
    }

    fn set_owner(&self, _uid: Option<u32>, _gid: Option<u32>) -> Result<(), i64> {
        Err(-EPERM)
    }

    fn set_mtime(&self, _ns: u64) -> Result<(), i64> {
        Err(-EPERM)
    }

    /// ハンドル (struct nsfs_file_handle): ns_id (使いまわさない番号)、種類、番号
    fn can_decode_fh(&self) -> (bool, bool) {
        (true, false)
    }

    fn encode_fh(&self, parent: Option<&crate::vfs::InodeRef>) -> Option<(i32, Vec<u8>)> {
        let (w, id) = (&self.which, self.which.id());
        parent.is_none().then(|| (FILEID_NSFS, [&ns_id(id).to_le_bytes()[..], &(w.flag() as u32).to_le_bytes(), &(id as u32).to_le_bytes()].concat()))
    }

    /// NSFS_MAGIC
    fn statfs(&self) -> [u8; 120] {
        crate::tmpfs::statfs_bytes(0x6e73_6673, 4096, 0, 0, 0, 0)
    }
}

/// nsfs の口のマウントの namespace (statmount と listmount の mnt_ns_fd)。nsfs でないか、ほかの種類なら None (EINVAL)
pub fn mnt_ns_of(ino: &crate::vfs::InodeRef) -> Option<Rc<crate::vfs::MountNs>> {
    match &ino.as_any().downcast_ref::<NsInode>()?.which {
        Which::Mnt(m) => Some(m.clone().unwrap_or_else(crate::vfs::init_mnt_ns)),
        _ => None,
    }
}

/// ino が、マウントの表にいない nsfs の口 (/proc/PID/ns/X と、それを開いた fd。path はその名前 "net:[N]") なら、その名前。どこかに
/// bind したもの (path はそこ) は、そのマウントの中のふつうのもの
pub fn bare(ino: &crate::vfs::InodeRef, path: &str) -> Option<alloc::string::String> {
    let w = &ino.as_any().downcast_ref::<NsInode>()?.which;
    let name = alloc::format!("{}:[{}]", w.name(), w.id());
    (crate::home::split(path).is_none_or(|(m, _)| m == 0) && crate::home::plain(path) == name).then_some(name)
}

/// /proc/PID/ns/KIND を開いたもの: (名前 "uts:[N]", nsfs の口)。pid はそのプロセスのもの、pid_for_children はこれから
/// 作る子のもの
pub fn ns_file(kind: &str, p: &crate::proc::Proc) -> (alloc::string::String, crate::vfs::InodeRef) {
    let n = &p.cred.ns;
    let w = match kind {
        "uts" => Which::Uts(n.uts.clone()),
        "ipc" => Which::Ipc(n.ipc.clone()),
        "net" => Which::Net(n.net.clone()),
        "mnt" => Which::Mnt(n.mnt.clone()),
        "pid" => Which::Pid(p.pid_ns.clone()),
        "pid_for_children" => Which::Pid(n.pid.clone()),
        "cgroup" => Which::Cgroup(n.cgroup.clone()),
        _ => Which::User(n.user.clone()),
    };
    (alloc::format!("{}:[{}]", w.name(), w.id()), Rc::new(NsInode { which: w }))
}

/// ひとつの namespace へ入れる (Linux の ops->install)。c は入ったあとの資格情報 (pidfd でいくつも入れるときは、先に
/// 入れたユーザーの namespace の中から次のものを見る)。mnt なら true (cwd と root をその / に)
fn install(c: &mut crate::cred::Cred, w: &Which) -> Result<bool, i64> {
    use crate::cred::{CAP_SYS_ADMIN, CAP_SYS_CHROOT};
    let me = crate::proc::current();
    let mine = c.ns.user_id();
    // cwd と root (fs) をほかのプロセスと分けていない (Linux の fs->users == 1)
    let fs_private = me.files.as_ref().is_some_and(|f| f.private());
    if let Which::User(u) = w {
        // 同じところへもう一度入って力を得ることはできない。スレッドがいても、fs を分けていてもだめ
        if w.id() == mine || crate::proc::threads_of(me.tgid).len() > 1 || !fs_private {
            return Err(crate::why::inval());
        }
        if !capable_in(c, u, CAP_SYS_ADMIN) {
            return Err(-EPERM);
        }
        c.ns.user = u.clone();
        // 入ったユーザーの namespace の中ではみな持つ (Linux の userns_install の set_cred_user_ns)
        c.enter_user_ns();
        return Ok(false);
    }
    if !capable_in(c, w.owner(), CAP_SYS_ADMIN) {
        return Err(-EPERM);
    }
    if matches!(w, Which::Mnt(_)) && !ns_capable(c, mine, CAP_SYS_CHROOT) {
        return Err(-EPERM);
    }
    if !ns_capable(c, mine, CAP_SYS_ADMIN) {
        return Err(-EPERM);
    }
    match w {
        Which::Uts(u) => c.ns.uts = u.clone(),
        Which::Ipc(i) => c.ns.ipc = i.clone(),
        Which::Net(n) => c.ns.net = n.clone(),
        Which::Mnt(m) => {
            if !fs_private {
                return Err(crate::why::inval());
            }
            c.ns.mnt = m.clone();
            return Ok(true);
        }
        Which::Pid(p) => {
            // いまの (自分の) PID の namespace か、その下のものだけ (Linux の pidns_is_ancestor)
            let mut up = p.clone();
            while !same_pid_ns(&up, &me.pid_ns) {
                up = up.ok_or_else(crate::why::inval)?.parent.clone();
            }
            c.ns.pid = p.clone();
        }
        // 同じところへは何もしない (Linux の cgroupns_install)
        Which::Cgroup(g) => c.ns.cgroup = g.clone(),
        Which::User(_) => {}
    }
    Ok(false)
}

/// setns(fd, flags) (Linux の kernel/nsproxy.c): fd は nsfs の口 (flags は 0 かその種類: ちがえば EINVAL) か pidfd (flags は
/// 入る種類の組: 0 や知らないものは EINVAL。相手を ptrace で読めなければ EPERM、終わっていれば ESRCH。ユーザー、mnt、uts、
/// ipc、pid、cgroup、net の順に入れる)。ほかの fd は EINVAL。みな入れられたときだけ変える (Linux の nsset)。mnt に入ると cwd と
/// root はその /
pub fn setns(fd: i64, flags: u64) -> Result<i64, i64> {
    const EBADF: i64 = 9;
    const ESRCH: i64 = 3;
    let me = crate::proc::current();
    let f = me.files().get(fd as u64).cloned().ok_or(-EBADF)?;
    let mut c = me.cred.clone();
    let mut mnt = false;
    let b = f.borrow();
    match &b.kind {
        crate::file::Kind::Inode(ino, _) if ino.as_any().is::<NsInode>() => {
            let w = &ino.as_any().downcast_ref::<NsInode>().unwrap().which;
            if flags != 0 && flags != w.flag() {
                return Err(crate::why::inval());
            }
            mnt = install(&mut c, w)?;
        }
        crate::file::Kind::PidFd(pid) => {
            if flags == 0 || flags & !SUPPORTED != 0 {
                return Err(crate::why::inval());
            }
            let t = crate::proc::find_any(*pid).ok_or(-ESRCH)?;
            // PTRACE_MODE_READ_REALCREDS
            if !crate::cred::ptrace_may_access(t, false, false) {
                return Err(-EPERM);
            }
            if t.state == crate::proc::State::Zombie {
                return Err(-ESRCH);
            }
            let n = &t.cred.ns;
            let all = [
                Which::User(n.user.clone()),
                Which::Mnt(n.mnt.clone()),
                Which::Uts(n.uts.clone()),
                Which::Ipc(n.ipc.clone()),
                Which::Pid(t.pid_ns.clone()),
                Which::Cgroup(n.cgroup.clone()),
                Which::Net(n.net.clone()),
            ];
            for w in all.iter().filter(|w| flags & w.flag() != 0) {
                mnt |= install(&mut c, w)?;
            }
        }
        _ => return Err(crate::why::inval()),
    }
    drop(b);
    let ipc = c.ns.ipc_id() != me.cred.ns.ipc_id();
    me.cred = c;
    me.sync_cred_work();
    crate::proc::regroup(me);
    if ipc {
        crate::proc::leave_sem();
    }
    if mnt {
        let files = me.files();
        files.set_root(alloc::string::String::new(), None);
        files.set_cwd(alloc::string::String::new());
    }
    Ok(0)
}

// ---- listns と nsfs の ioctl (Linux 6.19、7.4 の形: kernel/nstree.c と fs/nsfs.c) ----

/// Linux の ns_id (listns、nsfs の NS_GET_ID、statmount の mnt_ns_id): はじめのものは Linux と同じ 1〜8 (ipc 1、uts 2、
/// user 3、pid 4、cgroup 5、net 7、mnt 8。time 6 は aios にない)、新しいものは作った順 (aios の番号の順。種類によらず
/// 1 つの数) に 10 から (Linux の ns_tree_gen_id)
pub fn ns_id(inum: u64) -> u64 {
    match inum {
        INIT_IPC => 1,
        INIT_UTS => 2,
        INIT_USER => 3,
        INIT_PID => 4,
        INIT_CGROUP => 5,
        INIT_NET => 7,
        INIT_MNT => 8,
        n => n.saturating_sub(4026532000) + 9,
    }
}

/// 使われている (Linux の active な) namespace をみな f に (同じものが何度か来る)。はじめのものはいつも。プロセスが入って
/// いるもの (cred の ns、pid は入っているものと子のためのもの)、nsfs の口 (開いた fd) のもの、それらの持ち主のユーザーの
/// namespace と、その外のもの (Linux の __ns_ref_active_get が持ち主をたどる)
fn each_active(mut f: impl FnMut(&Which)) {
    let mut add = |w: Which| {
        let mut at = w.owner().clone();
        if !matches!(w, Which::User(_)) {
            f(&w);
        }
        while let Some(u) = at {
            at = u.by.user.clone();
            f(&Which::User(Some(u)));
        }
        f(&Which::User(None));
    };
    let all = |n: &Ns| [Which::Uts(n.uts.clone()), Which::Ipc(n.ipc.clone()), Which::Net(n.net.clone()), Which::Mnt(n.mnt.clone()), Which::Pid(n.pid.clone()), Which::User(n.user.clone()), Which::Cgroup(n.cgroup.clone())];
    for w in [Which::Uts(None), Which::Ipc(None), Which::Net(None), Which::Mnt(None), Which::Pid(None), Which::Cgroup(None)] {
        add(w);
    }
    let mut open = Vec::new();
    for p in crate::proc::live() {
        if p.state == crate::proc::State::Zombie {
            continue;
        }
        if p.pid_ns.is_some() {
            open.push(Which::Pid(p.pid_ns.clone()));
        }
        all(&p.cred.ns).into_iter().for_each(&mut add);
    }
    crate::proc::each_open_file(|f| {
        if let crate::file::Kind::Inode(ino, _) = &f.kind
            && let Some(n) = ino.as_any().downcast_ref::<NsInode>()
        {
            open.push(n.which.clone());
        }
    });
    for w in open {
        // 内の PID の namespace があれば、その外のものも
        if let Which::Pid(Some(v)) = &w {
            let mut up = v.parent.clone();
            while let Some(u) = up {
                up = u.parent.clone();
                add(Which::Pid(Some(u)));
            }
        }
        add(w);
    }
}

/// 使われている namespace: 番号 (inum) → (種類 CLONE_NEW*, 持ち主のユーザーの namespace の番号。はじめのユーザーの
/// namespace は 0)
fn active() -> alloc::collections::BTreeMap<u64, (u64, u64)> {
    let mut m = alloc::collections::BTreeMap::new();
    each_active(|w| {
        let own = match w {
            Which::User(None) => 0,
            Which::User(Some(u)) => id_of(&u.by.user),
            w => id_of(w.owner()),
        };
        m.insert(w.id(), (w.flag(), own));
    });
    m
}

/// ハンドル (NsInode の encode_fh) の namespace を開いたもの: (名前 "uts:[N]", nsfs の口)。Linux の nsfs_fh_to_dentry: 種類と番号は
/// 0 でもよい (両方とも)、後ろの余りは 0 だけ。使われていないものと、自分のいまのものでなくて、みな見てよい人でもなければ
/// ESTALE
pub fn from_handle(ty: i32, fh: &[u8]) -> Result<(alloc::string::String, crate::vfs::InodeRef), i64> {
    const ESTALE: i64 = 116;
    let fh = &fh[..fh.len() & !3];
    if ty != FILEID_NSFS || fh.len() < 16 || fh[16..].iter().any(|&b| b != 0) {
        return Err(-ESTALE);
    }
    let id = u64::from_le_bytes(fh[..8].try_into().unwrap());
    let w32 = |i: usize| u32::from_le_bytes(fh[i..i + 4].try_into().unwrap()) as u64;
    let (kind, inum) = (w32(8), w32(12));
    if (kind == 0) != (inum == 0) {
        return Err(-ESTALE);
    }
    let mut got = None;
    each_active(|w| {
        if got.is_none() && ns_id(w.id()) == id && (kind == 0 || w.flag() == kind && w.id() == inum) {
            got = Some(w.clone());
        }
    });
    let w = got.filter(|w| w.id() == current_of(w.flag()) || may_see_all()).ok_or(-ESTALE)?;
    Ok((alloc::format!("{}:[{}]", w.name(), w.id()), Rc::new(NsInode { which: w })))
}

/// nsfs の口か
pub fn is_nsfs(ino: &crate::vfs::InodeRef) -> bool {
    ino.as_any().is::<NsInode>()
}

/// いまのプロセスの、その種類の namespace の番号 (Linux の is_current_namespace: pid は入っているもの)
fn current_of(kind: u64) -> u64 {
    let p = crate::proc::current();
    let n = &p.cred.ns;
    match kind {
        CLONE_NEWUTS => Which::Uts(n.uts.clone()).id(),
        CLONE_NEWIPC => Which::Ipc(n.ipc.clone()).id(),
        CLONE_NEWNET => Which::Net(n.net.clone()).id(),
        CLONE_NEWNS => Which::Mnt(n.mnt.clone()).id(),
        CLONE_NEWPID => Which::Pid(p.pid_ns.clone()).id(),
        CLONE_NEWCGROUP => Which::Cgroup(n.cgroup.clone()).id(),
        _ => n.user_id(),
    }
}

/// みな見てよいか (Linux の may_see_all_namespaces: はじめの pid の namespace の中で、はじめのユーザーの namespace の
/// CAP_SYS_ADMIN)
fn may_see_all() -> bool {
    let p = crate::proc::current();
    p.pid_ns.is_none() && p.cred.ns.user.is_none() && p.cred.capable(crate::cred::CAP_SYS_ADMIN)
}

/// listns(req, ns_ids, nr_ns_ids, flags) (Linux の順: flags EINVAL、多すぎる EOVERFLOW、入れ物 EFAULT、ns_id_req (大きさ
/// EFAULT / E2BIG / EINVAL、知らないところ E2BIG、spare EINVAL、知らない種類 EOPNOTSUPP))。使われている namespace を番号の
/// 順に、ns_type でしぼって (1 つの種類なら、その種類の中で)、ns_id の次から (なければ ENOENT)、nr こまで。見えるのは
/// 自分のいまのものか、みな見てよい (may_see_all) とき。user_ns_id があれば、そのユーザーの namespace (LISTNS_CURRENT_USER
/// は自分の。なければ EINVAL) が持ち主のものだけ (みな見てよければみな)
pub fn listns(reqp: usize, idsp: usize, nr: usize, flags: u64) -> Result<i64, i64> {
    const EFAULT: i64 = 14;
    const E2BIG: i64 = 7;
    const ENOENT: i64 = 2;
    const EOVERFLOW: i64 = 75;
    const EOPNOTSUPP: i64 = 95;
    const CLONE_NEWTIME: u64 = 0x80;
    const NS_ALL: u64 = CLONE_NEWPID | CLONE_NEWUSER | CLONE_NEWNS | CLONE_NEWUTS | CLONE_NEWIPC | CLONE_NEWNET | CLONE_NEWCGROUP | CLONE_NEWTIME;
    const CURRENT_USER: u64 = u64::MAX;
    if flags != 0 {
        return Err(crate::why::inval());
    }
    if nr > 1_000_000 {
        return Err(-EOVERFLOW);
    }
    if idsp.checked_add(nr * 8).is_none_or(|e| e > 1 << 48) {
        return Err(-EFAULT);
    }
    let pt = crate::proc::current().pt();
    let mut sz = [0u8; 4];
    pt.copy_in(&mut sz, reqp).ok_or(-EFAULT)?;
    let size = u32::from_le_bytes(sz) as usize;
    if size > 4096 {
        return Err(-E2BIG);
    }
    if size < 32 {
        return Err(crate::why::inval());
    }
    let mut b = alloc::vec![0u8; size];
    crate::proc::current().pt().copy_in(&mut b, reqp).ok_or(-EFAULT)?;
    if b[32..].iter().any(|&x| x != 0) {
        return Err(-E2BIG);
    }
    let w64 = |i: usize| u64::from_le_bytes(b[i..i + 8].try_into().unwrap());
    let w32 = |i: usize| u32::from_le_bytes(b[i..i + 4].try_into().unwrap()) as u64;
    let (spare, last, ns_type, user) = (w32(4) | w32(20), w64(8), w32(16), w64(24));
    // まだ使わない 2 つのところ (spare2 も見るのは Linux 7.5 から)
    if spare != 0 {
        return Err(crate::why::inval());
    }
    if ns_type & !NS_ALL != 0 {
        return Err(-EOPNOTSUPP);
    }
    let act = active();
    // (ns_id, 種類, 持ち主, いまのものか)
    let mut all: Vec<(u64, u64, u64, bool)> = act.iter().map(|(&id, &(kind, owner))| (ns_id(id), kind, owner, current_of(kind) == id)).collect();
    all.sort_by_key(|e| e.0);
    let see_all = may_see_all();
    let requested = |k: u64| ns_type == 0 || ns_type & k != 0;
    let list: Vec<&(u64, u64, u64, bool)> = if user != 0 {
        let u = if user == CURRENT_USER {
            crate::proc::current().cred.ns.user_id()
        } else {
            act.iter().find(|&(&id, &(kind, _))| kind == CLONE_NEWUSER && ns_id(id) == user).map(|(&id, _)| id).ok_or_else(crate::why::inval)?
        };
        let owned: Vec<&(u64, u64, u64, bool)> = all.iter().filter(|e| e.2 == u).collect();
        let start = if last != 0 { owned.iter().position(|e| e.0 > last).ok_or(-ENOENT)? } else { 0 };
        owned[start..].iter().copied().filter(|e| requested(e.1) && (see_all || e.3)).collect()
    } else {
        let tree: Vec<&(u64, u64, u64, bool)> = if ns_type.count_ones() == 1 {
            // その種類の木 (aios にない time は Linux の「木がない」と同じく EINVAL)
            if ns_type & CLONE_NEWTIME != 0 {
                return Err(crate::why::inval());
            }
            all.iter().filter(|e| e.1 == ns_type).collect()
        } else {
            all.iter().collect()
        };
        let start = if last != 0 { tree.iter().position(|e| e.0 > last).ok_or(-ENOENT)? } else { 0 };
        tree[start..].iter().copied().filter(|e| requested(e.1) && (see_all || e.3)).collect()
    };
    let mut out = Vec::new();
    for e in list.iter().take(nr) {
        out.extend_from_slice(&e.0.to_le_bytes());
    }
    if !out.is_empty() {
        crate::proc::current().pt().copy_out(idsp, &out).ok_or(-EFAULT)?;
    }
    Ok((out.len() / 8) as i64)
}

/// namespace の口を開いて fd に (Linux の open_related_ns: O_RDONLY と O_CLOEXEC)
fn open(w: Which) -> Result<i64, i64> {
    let name = alloc::format!("{}:[{}]", w.name(), w.id());
    let f = crate::file::new(crate::file::Kind::Inode(Rc::new(NsInode { which: w }), crate::home::Spot::nowhere(name)), 0);
    crate::proc::current().files().add(f, true, 0).map(|fd| fd as i64)
}

/// 持ち主のユーザーの namespace (ユーザーの namespace なら、ひとつ外のもの)。いまの自分のユーザーの namespace か、その内の
/// もののときだけ (Linux の ns_get_owner: でなければ EPERM)
fn owner_ns(w: &Which) -> Result<Which, i64> {
    let out = match w {
        Which::User(None) => return Err(-EPERM),
        Which::User(Some(u)) => &u.by.user,
        _ => w.owner(),
    };
    if !inside_of(crate::proc::current().cred.ns.user_id(), out) {
        return Err(-EPERM);
    }
    Ok(Which::User(out.clone()))
}

/// nsfs の口の ioctl (Linux の ns_ioctl): NS_GET_NSTYPE (種類 CLONE_NEW*)、NS_GET_ID (ns_id)、NS_GET_MNTNS_ID (マウントの
/// namespace でなければ EINVAL)、NS_GET_OWNER_UID (ユーザーの namespace を作った人。ほかは EINVAL)。nsfs でなければ None。
/// NS_GET_USERNS (持ち主のユーザーの namespace) と NS_GET_PARENT (ひとつ外のもの: pid と user だけ、ほかは EINVAL) は、その口を
/// 開いた fd を返す (いまの自分の namespace の外なら EPERM)。NS_GET_PID_FROM_PIDNS など 4 つは、その pid の namespace の番号と
/// いまの自分のところの番号を読みかえる (なければ ESRCH)
pub fn nsfs_ioctl(ino: &crate::vfs::InodeRef, req: u64, arg: usize) -> Option<Result<i64, i64>> {
    const NS_GET_NSTYPE: u64 = 0xb703;
    const NS_GET_USERNS: u64 = 0xb701;
    const NS_GET_PARENT: u64 = 0xb702;
    const NS_GET_OWNER_UID: u64 = 0xb704;
    /// NS_GET_PID_FROM_PIDNS、TGID_FROM、PID_IN、TGID_IN
    const NS_PID_FIRST: u64 = 0x8004_b706;
    const NS_PID_LAST: u64 = 0x8004_b709;
    const ESRCH: i64 = 3;
    const NS_GET_MNTNS_ID: u64 = 0x8008_b705;
    const NS_GET_ID: u64 = 0x8008_b70d;
    const EFAULT: i64 = 14;
    let w = &ino.as_any().downcast_ref::<NsInode>()?.which;
    let put = |b: &[u8]| crate::proc::current().pt().copy_out(arg, b).map(|_| 0).ok_or(-EFAULT);
    Some(match req {
        NS_GET_NSTYPE => Ok(w.flag() as i64),
        NS_GET_ID => put(&ns_id(w.id()).to_le_bytes()),
        NS_GET_MNTNS_ID if w.flag() == CLONE_NEWNS => put(&ns_id(w.id()).to_le_bytes()),
        NS_GET_MNTNS_ID => Err(crate::why::inval()),
        NS_GET_OWNER_UID => match w {
            Which::User(u) => put(&show_uid(u.as_ref().map_or(0, |u| u.by.uid)).to_le_bytes()),
            _ => Err(crate::why::inval()),
        },
        NS_GET_USERNS => owner_ns(w).and_then(open),
        NS_GET_PARENT => match w {
            Which::User(_) => owner_ns(w).and_then(open),
            Which::Pid(None) => Err(-EPERM),
            Which::Pid(Some(p)) => {
                // いまの自分の PID の namespace か、その内のものだけ (pidns_get_parent)
                let me = &crate::proc::current().pid_ns;
                let mut up = p.parent.clone();
                loop {
                    if same_pid_ns(&up, me) {
                        break open(Which::Pid(p.parent.clone()));
                    }
                    let Some(u) = up else { break Err(-EPERM) };
                    up = u.parent.clone();
                }
            }
            _ => Err(crate::why::inval()),
        },
        NS_PID_FIRST..=NS_PID_LAST => match w {
            Which::Pid(v) => {
                let me = &crate::proc::current().pid_ns;
                let k = req - NS_PID_FIRST;
                let (from, to) = if k < 2 { (v, me) } else { (me, v) };
                let t = global_of(arg as u32, from).and_then(crate::proc::find_any);
                t.and_then(|t| global_in(if k % 2 == 0 { t.pid } else { t.tgid }, to)).map(|n| n as i64).ok_or(-ESRCH)
            }
            _ => Err(crate::why::inval()),
        },
        _ => return None,
    })
}
