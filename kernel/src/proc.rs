// プロセス・スレッドとスケジューラ
//
// カーネルの中では割り込みを止めたまま、大きなロック (smp.rs) を持って動く。切り替えが起きるのは
// EL0 からのタイマ割り込みと、sleep/yield/exit のときだけ。CPU ごとにスケジューラがあり、
// 同じ Proc の表から Runnable のものを取って走らせる (次にどの CPU で走るかは決まっていない)。
// スレッドは mm (アドレス空間) と files を共有する Proc。
use crate::arch::switch::{forkret, fp_load, fp_save, swtch, Context};
pub use crate::arch::switch::FpState;
use crate::cell::{Bkl, PerCpu};
use crate::exec::{self, Image};
use crate::file::{self, FileRef, Kind};
use crate::home::Spot;
use crate::kstack;
use crate::rt::{self, Rt};
use crate::sched;
use crate::smp::MAXCPU;
use crate::timer::{Clock, Hr};
use crate::trap::TrapFrame;
use crate::vm::PageTable;
use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicPtr, AtomicU32, AtomicUsize, Ordering};

/// プロセスとスレッドの数の上限 (スレッドも 1 つずつ使う)。Linux の pid_max の既定と同じ。メモリの少ない機械では、その前に
/// max_threads (RAM の 1/8 がスタックになる数) で止まる。表の Proc もカーネルのスタックも、使う分だけ取る (slot_mem と kstack.rs)
pub const NPROC: usize = 32768;
/// はじめのソフトの上限 (Linux と同じ 1024。fd の表は使う分だけ伸びる)
pub const NOFILE_SOFT: usize = 1024;

/// rlimit の種類の数と番号 (Linux の RLIM_NLIMITS と RLIMIT_*)
pub const RLIM_NLIMITS: usize = 16;
pub const RLIM_INFINITY: u64 = u64::MAX;
pub const RLIMIT_CPU: usize = 0;
pub const RLIMIT_RTTIME: usize = 15;
pub const RLIMIT_FSIZE: usize = 1;
pub const RLIMIT_DATA: usize = 2;
pub const RLIMIT_NPROC: usize = 6;
pub const RLIMIT_NOFILE: usize = 7;
pub const RLIMIT_AS: usize = 9;
pub const RLIMIT_SIGPENDING: usize = 11;
/// RLIMIT_NOFILE のハードの上限の上限 (Linux の fs.nr_open)
pub static NR_OPEN: AtomicUsize = AtomicUsize::new(1024 * 1024);

/// Linux の max_threads (set_max_threads): メモリのページ / (8 * THREAD_SIZE / PAGE_SIZE)、20 から FUTEX_TID_MASK まで。
/// THREAD_SIZE は arm64 の 16 KiB
pub fn max_threads() -> u64 {
    let pg = crate::memlayout::PGSIZE as u64;
    (crate::memlayout::ram_size() as u64 / pg / (8 * 16384 / pg)).clamp(20, 0x3fff_ffff)
}

/// はじめの rlimit: Linux の INIT_RLIMITS ([ソフト, ハード])。NPROC と SIGPENDING は fork_init と同じく max_threads / 2
pub fn default_rlimits() -> [[u64; 2]; RLIM_NLIMITS] {
    const INF: u64 = RLIM_INFINITY;
    let half = max_threads() / 2;
    [
        [INF, INF],              // CPU
        [INF, INF],              // FSIZE
        [INF, INF],              // DATA
        [8 << 20, INF],          // STACK (_STK_LIM)
        [0, INF],                // CORE
        [INF, INF],              // RSS
        [half, half],            // NPROC
        [1024, 4096],            // NOFILE (INR_OPEN_CUR、INR_OPEN_MAX)
        [8 << 20, 8 << 20],      // MEMLOCK (MLOCK_LIMIT)
        [INF, INF],              // AS
        [INF, INF],              // LOCKS
        [half, half],            // SIGPENDING
        [819200, 819200],        // MSGQUEUE (MQ_BYTES_MAX)
        [0, 0],                  // NICE
        [0, 0],                  // RTPRIO
        [INF, INF],              // RTTIME
    ]
}
use crate::memlayout::KSTACK_SIZE;
/// カーネルのスタックのページの数 (memory の入れものに数える: memcg::charge_stack)
const KSTACK_PAGES: u64 = (KSTACK_SIZE / crate::memlayout::PGSIZE) as u64;

pub const EINTR: i64 = 4;
const EMFILE: i64 = 24;
pub use crate::signal::{NSIG, SIGKILL};
use crate::signal::{AltStack, PosixTimer, SigInfo, SigTable};

/// exit(code) の wait status
fn exited(code: i32) -> i32 {
    (code & 0xff) << 8
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum State {
    Unused,
    Runnable,
    Running,
    Sleeping,
    Zombie,
}

/// 代表でないスレッドの execve を、代表スレッドが引きつぐもの。Linux では呼んだスレッドが代表の番号になって続ける (de_thread)
/// ので、スレッドごとのものは呼んだスレッドのものを写す
struct Takeover {
    img: Image,
    comm: String,
    /// 呼んだスレッド (PTRACE_EVENT_EXEC の値)
    tid: u32,
    cred: crate::cred::Cred,
    files: Option<Shared<Files>>,
    /// マスクと、スレッドに来てたまっていたもの (プロセスに来たものは signal.rs の retarget が代表に)
    sig_mask: u64,
    sig_pending: u64,
    // (大きいので、スタックにのせない: test/framesize.py)
    sig_info: Vec<SigInfo>,
    sig_more: Vec<(bool, i32, SigInfo)>,
    nice: i8,
    affinity: u64,
    policy: u8,
    rt_priority: u8,
    slice_ns: u64,
    reset_on_fork: bool,
    personality: u32,
    timer_slack_ns: u64,
    default_slack_ns: u64,
    mce_kill: u8,
    ptracer: u32,
    pt_opts: u32,
    pt_seized: bool,
    pt_syscall: bool,
}

/// 複数の Proc から使う持ち物。カーネルの中は大きなロックで 1 つの CPU だけなので、同時には触られない
pub struct Shared<T>(Rc<UnsafeCell<T>>);

impl<T> Shared<T> {
    pub fn new(v: T) -> Self {
        Self(Rc::new(UnsafeCell::new(v)))
    }
    #[allow(clippy::mut_from_ref)]
    pub fn get(&self) -> &mut T {
        unsafe { &mut *self.0.get() }
    }
    /// ほかに持っている人がいない (ほかのスレッドと分けていない)
    // [lockless]
    pub fn private(&self) -> bool {
        Rc::strong_count(&self.0) == 1
    }

    pub fn id(&self) -> usize {
        Rc::as_ptr(&self.0) as usize
    }

    pub fn as_ptr(&self) -> *const UnsafeCell<T> {
        Rc::as_ptr(&self.0)
    }

    /// as_ptr のものを、もう 1 つ持つ
    /// # Safety
    /// まだ、だれかが持っていること
    pub unsafe fn again(p: *const UnsafeCell<T>) -> Self {
        unsafe {
            Rc::increment_strong_count(p);
            Self(Rc::from_raw(p))
        }
    }
}

impl<T> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

/// アドレス空間
pub struct Mm {
    /// 番号 (使いまわさない)。開いた /proc/PID/mem などが、そのときのメモリかを見る
    pub id: u64,
    pub pt: PageTable,
    /// brk の下限 (ELF の末尾) と現在値
    pub heap_start: usize,
    pub brk: usize,
    /// exec したときの sp (maps の [stack]: Linux の mm->start_stack) と、vDSO の番地 (写していなければ 0)
    pub start_stack: usize,
    pub vdso: usize,
    /// 次に mmap で渡す場所
    pub mmap_next: usize,
    /// 動かしているプログラムのところ (Linux の mm->exe_file)。カーネルのスレッドは空
    pub exe: Rc<Spot>,
    /// 動かしているプログラム (ELF) の inode (書くために開くと ETXTBSY: executing)
    pub exe_id: (usize, u64),
    /// exec で積んだ auxv (型と値の並び。AT_NULL まで: /proc/PID/auxv。Linux の mm->saved_auxv)
    pub auxv: Vec<u64>,
    /// PR_SET_THP_DISABLE の印 (fork でも exec でも受けつぐ: Linux の MMF_DISABLE_THP)
    pub thp_disable: u8,
    /// PR_SET_MDWE の印 (MDWE_REFUSE、MDWE_NO_INHERIT): 書けて実行もできる写しを作らせない。fork と exec で受けつぐ
    pub mdwe: u8,
    /// mlockall の MCL_FUTURE (Linux の mm->def_flags の VM_LOCKED (1) と VM_LOCKONFAULT (2)): これから写すものにも
    /// mlock をかける。fork と exec では受けつがない
    pub def_lock: u8,
    /// membarrier の REGISTER_* の印 (Linux の mm->membarrier_state): fork は受けつぎ、exec で消える
    pub membarrier: AtomicU32,
    /// rseq の mm_cid のうち、いま使っているもの (rseq.rs。大きなロックの中で)
    pub cids: u64,
    /// /proc/PID/status の VmPeak (バイト): 読んだときまでのいちばん大きなもの (VmHWM はページ表の hiwater)
    pub peak_vm: usize,
    /// 引数と環境の文字列の場所 (arg_start, env_start, env_end)
    pub args: (usize, usize, usize),
    /// PR_GET_DUMPABLE / PR_SET_DUMPABLE (0 作らない、1 作る、2 root の権利で)。exec で 1 (setuid / setgid のもので
    /// id が変わったら 0: Linux の suid_dumpable の既定)。fork で引き継ぐ。PIDFD_GET_INFO の coredump の印と、ptrace の許し
    pub dumpable: u8,
    /// exec したときのユーザーの namespace の番号 (Linux の task_exec_state の user_ns): dumpable でないものを見るには、ここの
    /// CAP_SYS_PTRACE がいる (cred::ptrace_may_access)。読めないプログラムなら、はじめの namespace (would_dump)。fork で引き継ぐ
    pub user_ns: u64,
    /// /proc/PID/coredump_filter (Linux の mm->flags の MMF_DUMP_FILTER: 下の 9 ビット、既定 0x33)。fork でも exec でも
    /// うけつぐ (mmf_init_flags)
    pub coredump_filter: u32,
    /// exec で開いたもの (プログラムと ld.so: Linux の mm->exe_file と、ELF を写した vma の vm_file)。fork した写しも持つ
    /// ので、閉じる (CLOSE_NOWRITE) のは最後に持っていたものが終わるか exec したとき (exec::Image::held)
    pub files: Vec<FileRef>,
    /// each_pagetable が見おわった印
    pub walked: u64,
}

/// coredump_filter の既定 (MMF_DUMP_FILTER_DEFAULT: 無名の private と shared、ELF の頭、hugetlb の private)
pub const COREDUMP_FILTER_DEFAULT: u32 = 0x33;

fn mm_id() -> u64 {
    static NEXT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(1);
    NEXT.fetch_add(1, core::sync::atomic::Ordering::Relaxed)
}

/// PR_SET_MDWE の印: 書けて実行もできる写しを断る、fork と exec の子にはわたさない
pub const MDWE_REFUSE: u8 = 1;
pub const MDWE_NO_INHERIT: u8 = 2;

impl Mm {
    /// fork の子と exec のあとの mdwe (Linux の mmf_init_legacy_flags)
    fn mdwe_child(&self) -> u8 {
        if self.mdwe & MDWE_NO_INHERIT != 0 { 0 } else { self.mdwe }
    }

    /// prot で新しく写すのを断るか (Linux の map_deny_write_exec)
    pub fn mdwe_denies(&self, prot: u8) -> bool {
        use crate::vm::{PROT_EXEC, PROT_WRITE};
        self.mdwe & MDWE_REFUSE != 0 && prot & (PROT_WRITE | PROT_EXEC) == PROT_WRITE | PROT_EXEC
    }

    /// 作る (exe_id の箱を数える: maybe_executing)
    fn shared(m: Mm) -> Shared<Mm> {
        if let Some(b) = exe_box(m.exe_id) {
            b.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        }
        let mm = Shared::new(m);
        crate::mappers::enlist(&mm);
        mm
    }
}

impl Drop for Mm {
    fn drop(&mut self) {
        self.pt.files.leave();
        if let Some(b) = exe_box(self.exe_id) {
            b.fetch_sub(1, core::sync::atomic::Ordering::Relaxed);
        }
    }
}

#[derive(Clone)]
pub struct Fd {
    pub file: FileRef,
    pub cloexec: bool,
}

/// cwd か根 (Linux の fs_struct の pwd と root) と、CHAIRS に数えたところ: rmdir が、だれかのいるディレクトリかを、みなを見て回らずに知る
/// (seated)
struct Chair(Spot, Option<u16>);

/// inode の hash ごとに、いくつあるか
static CHAIRS: [core::sync::atomic::AtomicU32; 4096] = [const { core::sync::atomic::AtomicU32::new(0) }; 4096];

impl Chair {
    fn new(s: Spot) -> Chair {
        let i = (s.mnt() != 0).then(|| Chair::slot(s.key()));
        if let Some(i) = i {
            CHAIRS[i as usize].fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        }
        Chair(s, i)
    }

    fn root() -> Chair {
        Chair(Spot::root(), None)
    }

    fn slot(key: u64) -> u16 {
        (crate::vfs::ino_hash(key) >> 52) as u16
    }
}

impl core::ops::Deref for Chair {
    type Target = Spot;
    fn deref(&self) -> &Spot {
        &self.0
    }
}

impl Clone for Chair {
    fn clone(&self) -> Chair {
        Chair::new(self.0.clone())
    }
}

impl Drop for Chair {
    fn drop(&mut self) {
        if let Some(i) = self.1 {
            CHAIRS[i as usize].fetch_sub(1, core::sync::atomic::Ordering::Relaxed);
        }
    }
}

/// fd テーブルとカレントディレクトリ (先頭 / なし)。写すのは copy だけ
pub struct Files {
    pub fds: Vec<Option<Fd>>,
    /// これより下の fd はみな埋まっている: 空きはここからさがす (Linux の fdtable の next_fd。1 万本のつながりを持つものが、
    /// 開くたびにはじめから見て回らないように)。空けた人が下げる (freed)
    low: Seen,
    cwd: Chair,
    /// いまのディレクトリの inode (Linux の fs->pwd の dentry のかわり: chdir と fchdir で持つ。None はまだ引いていない)。
    /// 消されたか (リンクが 0) を getcwd が見る (パスは同じ名前で作りなおされたものを指すかもしれない)
    pub cwd_ino: Option<crate::vfs::InodeRef>,
    /// cwd があるのをたしかめたときの vfs::dirs_gone (大きなロックなしの getcwd は、それからディレクトリが消えていなければ見ない)
    pub cwd_seen: Seen,
    /// chroot のルート (Spot::root() なら、していない。fork と exec で受けつぐ)
    root: Chair,
    /// chroot しているとき、root の inode (名前ではたどれなくなることがある)
    pub root_ino: Option<crate::vfs::InodeRef>,
    /// RLIMIT_NOFILE のソフトの上限 (fork と exec で受けつぐ)
    pub nofile: usize,
    /// 作るファイルの mode から外すもの (umask。fork で受けつぐ。Linux の fs_struct と同じくスレッドで共有)
    pub umask: u32,
    /// 大きなロックなしの read / write (file::Pipe::fast_rw)、stat、open が、ほかのスレッドと分けている表 (fds と cwd、
    /// root) を見るための門
    pub gate: Gate,
    /// 閉じたふつうのファイルの棚 (file::Shelf。大きなロックなしの open / close が使う。fork と exec では受けつがない)
    pub shelf: crate::file::Shelf,
    /// この表 (POSIX のロックの持ち主) が fcntl のレコードロックを置いたことがある: 閉じるたびに外すものがあるかもしれない
    /// ので、大きなロックなしの close (file::fast_close) はしない
    pub posix_locked: bool,
    /// さいごに見て回った人の印 (first_seen)
    walked: u64,
}

impl Drop for Files {
    fn drop(&mut self) {
        // プロセス (スレッドの組) の終わり: その POSIX のレコードロックをみな外す
        if self.posix_locked {
            crate::file::locks().release_owner(self as *const Files as usize);
        }
        crate::vfs::notify::closed(self as *const Files as usize, 0);
    }
}

/// 表を大きなロックなしで見ている数 (users) と、変えている数 (mutators)。見る側は users を増やしてから
/// mutators を見て、0 でなければやめる。変える側 (大きなロックの中) は mutators を増やしてから users が 0 に
/// なるのを待つ。どちらかがかならず相手に気づくので、見ているあいだに fd が閉じられて OpenFile が消えたり、
/// 表が伸びて場所が変わったりしない (vm.rs の fast_fault と同じ形)。変える人は 1 人ずつ (writer: 持っている CPU + 1。
/// 大きなロックの中の set と add は入れ子で取る)。大きなロックの外で変えるのは、スレッドで分けた表の close
/// (file::fast_close_shared) だけ。
/// ext4 のロック (smp::fs_lock_shared) とは、門が先。見る側は門の中で ext4 のロックを待つことがある (fstat、表にない
/// 名前の stat)。ext4 のロックを持って門を待つと、門の中の人はそれをひとりで持とうとしている人を、その人は ext4 の
/// ロックを、変える人は門の中の人を待って、4 つで輪になり、みな止まった (open が fd を置くとき。2026-12-25、test/gaterace.c)
#[derive(Default)]
pub struct Gate {
    users: core::sync::atomic::AtomicUsize,
    mutators: core::sync::atomic::AtomicUsize,
    writer: core::sync::atomic::AtomicUsize,
}

impl Clone for Gate {
    // 写した表は別の表なので、数は 0 から
    fn clone(&self) -> Self {
        Gate::default()
    }
}

/// Files の cwd_seen と low (大きなロックなしで読む)
#[derive(Default)]
pub struct Seen(core::sync::atomic::AtomicU64);

impl Seen {
    // [lockless]
    pub fn get(&self) -> u64 {
        self.0.load(core::sync::atomic::Ordering::Acquire)
    }

    // [lockless]
    pub fn set(&self, v: u64) {
        self.0.store(v, core::sync::atomic::Ordering::Release);
    }
}

impl Clone for Seen {
    fn clone(&self) -> Self {
        Seen(core::sync::atomic::AtomicU64::new(self.get()))
    }
}

/// 変えているあいだ (落とすと mutators を戻し、取ったなら writer を放す)
pub struct GateWrite(*const Gate, bool);

impl Drop for GateWrite {
    // [lockless]
    fn drop(&mut self) {
        let g = unsafe { &*self.0 };
        g.mutators.fetch_sub(1, core::sync::atomic::Ordering::SeqCst);
        if self.1 {
            g.writer.store(0, core::sync::atomic::Ordering::Release);
        }
    }
}

/// 大きなロックなしで見ているあいだ (落とすと users を戻す)
pub struct GateRead<'a>(&'a Gate);

impl Drop for GateRead<'_> {
    fn drop(&mut self) {
        self.0.users.fetch_sub(1, core::sync::atomic::Ordering::SeqCst);
    }
}

impl Gate {
    /// 変える (大きなロックの中で)。ほかに変えている人 (大きなロックの外の close) がいれば終わるのを待ち、見ている人が
    /// いなくなるまで待つ
    fn write(&self) -> GateWrite {
        use core::sync::atomic::Ordering::{Acquire, Relaxed};
        let me = crate::smp::id() + 1;
        let took = self.writer.load(Relaxed) != me;
        if took {
            let mut w = crate::lastwords::Wait::new();
            while self.writer.compare_exchange(0, me, Acquire, Relaxed).is_err() {
                w.spin();
            }
        }
        self.enter_write(took)
    }

    /// 大きなロックの外で変える (file::fast_close_shared)。ほかに変えている人がいれば、終わるのを少し待つ (vm::spin_until:
    /// ほかのスレッドの close はすぐ終わる)。待ちきれなければ None (ふつうの道へ)。見ている人がいなくなるまで待つ (すぐ
    /// 終わる。見ている人は眠らない)
    // [lockless]
    pub fn try_write(&self) -> Option<GateWrite> {
        use core::sync::atomic::Ordering::{Acquire, Relaxed};
        let me = crate::smp::id() + 1;
        if !crate::vm::spin_until(|| self.writer.compare_exchange(0, me, Acquire, Relaxed).is_ok()) {
            return None;
        }
        Some(self.enter_write(true))
    }

    // [lockless]
    fn enter_write(&self, took: bool) -> GateWrite {
        use core::sync::atomic::{Ordering::SeqCst, fence};
        debug_assert!(!crate::smp::fs_shared_here() && !crate::smp::fs_owned_here(), "the gate of an fd table is wanted under the ext4 lock");
        self.mutators.fetch_add(1, SeqCst);
        fence(SeqCst);
        let mut w = crate::lastwords::Wait::new();
        while self.users.load(SeqCst) != 0 {
            w.spin();
        }
        GateWrite(self, took)
    }

    /// 大きなロックなしで見る。だれかが変えている途中なら、終わるのを少し待つ (vm::spin_until。変えるのは表を 1 つ書くだけで、
    /// すぐ終わる)。それでもだめなら None (ふつうの道へ)。前は待たずにふつうの道へ行っていて、いくつものスレッドが開いて
    /// 閉じるとき、1 つが大きなロックに並ぶと、同じ表のほかのスレッドの close がそれを待ち、みなが並んでいた
    // [lockless]
    pub fn read(&self) -> Option<GateRead<'_>> {
        debug_assert!(!crate::smp::fs_shared_here() && !crate::smp::fs_owned_here(), "the gate of an fd table is wanted under the ext4 lock");
        let mut g = self.try_read();
        if g.is_none() {
            crate::vm::spin_until(|| {
                g = self.try_read();
                g.is_some()
            });
        }
        g
    }

    // [lockless]
    fn try_read(&self) -> Option<GateRead<'_>> {
        use core::sync::atomic::{Ordering::SeqCst, fence};
        self.users.fetch_add(1, SeqCst);
        fence(SeqCst);
        if self.mutators.load(SeqCst) != 0 {
            self.users.fetch_sub(1, SeqCst);
            return None;
        }
        Some(GateRead(self))
    }
}

/// cwd か根 s を、いまのプロセスのマウントの namespace で: fd の表 (cwd と根もそこ) を分けているスレッドの 1 つが namespace を写すと、
/// 表には写す前のものがのこるので、写したほうのものに
fn own(s: &Spot) -> alloc::borrow::Cow<'_, Spot> {
    use alloc::borrow::Cow;
    let (me, now) = (current(), s.now());
    match &me.cred.ns.mnt {
        Some(ns) if s.mnt() != 0 && !me.files.as_ref().is_some_and(|f| f.private()) && !now.clear(ns.id, crate::vfs::mounts_ver()) => {
            let mut c = Spot::clone(&now);
            crate::vfs::follow(ns, &mut c);
            if c.mnt() == s.mnt() { now } else { Cow::Owned(c) }
        }
        _ => now,
    }
}

/// 名前 path の、inode ino (わかれば) のところ
fn chair(path: String, ino: &Option<crate::vfs::InodeRef>) -> Chair {
    Chair::new(match ino {
        Some(i) => Spot::of(path, i),
        None => Spot::new(path),
    })
}

impl Files {
    /// fd i を v にする (表を伸ばすことも)。もとのものを返す。表を変えるのはこれと add だけ (gate のため)
    pub fn set(&mut self, i: usize, v: Option<Fd>) -> Option<Fd> {
        let old = {
            let _w = self.gate.write();
            if self.fds.len() <= i {
                if v.is_none() {
                    return None;
                }
                self.fds.resize(i + 1, None);
            }
            if v.is_none() {
                self.freed(i);
            }
            core::mem::replace(&mut self.fds[i], v)
        };
        // fd を閉じた (上書きも): そのファイルの、このプロセスの POSIX のレコードロックはみな外れる (locks.rs)
        if let Some(fd) = &old {
            if self.posix_locked {
                crate::file::locks().release_posix(self as *const Files as usize, &fd.file.borrow());
            }
            // F_NOTIFY も外れる (Linux の filp_flush の dnotify_flush)
            crate::vfs::notify::closed(self as *const Files as usize, alloc::rc::Rc::as_ptr(&fd.file) as usize);
        }
        // 閉じたあとの片づけ (AF_UNIX なら、送られている途中の輪が残ったかもしれない: file.rs から unix.rs の gc。
        // システムコールの終わりに)
        if let Some(fd) = &old {
            crate::file::closed(&fd.file.borrow().kind);
        }
        old
    }

    pub fn get(&self, fd: u64) -> Option<&FileRef> {
        self.fds.get(fd as usize)?.as_ref().map(|f| &f.file)
    }

    /// いまのディレクトリを変える (chdir、fchdir。大きなロックの中で)。ほかのスレッドが大きなロックなしの stat や open
    /// (statc::usable) で読んでいるあいだは待つ (前のものは門の外で落とす)。ino はそのディレクトリ (None ならパスから
    /// あとで引く: マウントを動かしたときなど)
    pub fn set_cwd_at(&mut self, cwd: String, ino: Option<crate::vfs::InodeRef>) {
        let cwd = chair(cwd, &ino);
        let old = {
            let _w = self.gate.write();
            self.cwd_seen.set(0);
            core::mem::replace(&mut self.cwd, cwd)
        };
        let old_ino = core::mem::replace(&mut self.cwd_ino, ino);
        drop(old);
        drop(old_ino);
    }

    /// cwd がこの文字で、消したディレクトリなら、その inode (vfs::removed)
    pub fn dead_cwd(&self, cwd: &str) -> Option<crate::vfs::InodeRef> {
        self.cwd_ino.as_ref().filter(|i| i.meta().nlink == 0 && self.cwd() == cwd).cloned()
    }

    pub fn set_cwd(&mut self, cwd: String) {
        self.set_cwd_at(cwd, None);
    }

    /// chroot のルートを変える (set_cwd と同じく門を通して)
    pub fn set_root(&mut self, root: String, ino: Option<crate::vfs::InodeRef>) {
        let root = if root.is_empty() { Chair::root() } else { chair(root, &ino) };
        let old_ino = core::mem::replace(&mut self.root_ino, ino.filter(|_| !root.is_root()));
        let old = {
            let _w = self.gate.write();
            core::mem::replace(&mut self.root, root)
        };
        drop(old);
        drop(old_ino);
    }

    /// いまのディレクトリ (いまのプロセスの文字。先頭 / なし)
    pub fn cwd(&self) -> String {
        // 名前が変わっていれば、覚えも直す: つぎからは、大きなロックなしの道でも引ける
        if self.cwd.stale()
            && let Some(f) = current().files.as_ref().map(|f| f.get()).filter(|f| core::ptr::eq(*f, self))
        {
            let _w = f.gate.write();
            f.cwd.0.settle();
        }
        own(&self.cwd).here().into_owned()
    }

    /// cwd と根と、from からの n こまでの fd の名前を、いまのものに (settle_names)。(変わるか, みな直せたか)
    fn settle(&mut self, from: usize, n: usize, apply: bool) -> (bool, bool) {
        let mut r = (false, true);
        let _w = self.gate.write();
        let _s = self.shelf.hold();
        for s in [&mut self.cwd, &mut self.root].into_iter().filter(|s| from == 0 && s.stale()) {
            r.0 = true;
            if apply {
                s.0.settle();
            }
        }
        self.fds.iter().skip(from).take(n).flatten().for_each(|fd| crate::file::settle(&fd.file, apply, &mut r));
        r
    }

    /// いまのディレクトリの覚え (大きなロックなしの道から)
    // [lockless]
    pub fn cwd_spot(&self) -> &Spot {
        &self.cwd
    }

    /// chroot のルート (先頭 / なし、"" は本当のルート)
    pub fn root(&self) -> String {
        if self.root.is_root() { String::new() } else { own(&self.root).here().into_owned() }
    }

    pub fn root_spot(&self) -> alloc::borrow::Cow<'_, Spot> {
        own(&self.root)
    }

    /// chroot していないか
    // [lockless]
    pub fn at_root(&self) -> bool {
        self.root.is_root()
    }

    /// マウントの namespace を写して入った人の cwd と根を、写したほうへ
    pub fn follow(&mut self, ns: &crate::vfs::MountNs) {
        let _w = self.gate.write();
        crate::vfs::follow(ns, &mut self.cwd.0);
        crate::vfs::follow(ns, &mut self.root.0);
    }

    /// ほかのプロセスの表から写す (procfs、pidfd_getfd)。持ち主は大きなロックなしで fd を置いたり棚へしまったり
    /// (file::fast_open、fast_close) するので、棚のロックの中で
    pub fn get_other(&self, fd: u64) -> Option<(FileRef, bool)> {
        let _s = self.shelf.hold();
        self.fds.get(fd as usize)?.as_ref().map(|f| (f.file.clone(), f.cloexec))
    }

    /// fd i を空けた (か、これから空ける。空ける人と、空きをさがす人は、門か、分けていない表で、いっしょにはならない)
    // [lockless]
    pub fn freed(&self, i: usize) {
        self.low.set(self.low.get().min(i as u64));
    }

    /// min 以上 max より下で、空いている一番小さい fd。ほかのスレッドの大きなロックなしの open がとっておいた fd
    /// (file::reserve) はとばす
    pub fn free_fd(&self, min: usize, max: usize) -> Option<usize> {
        let mut low = self.low.get() as usize;
        if min <= low {
            while self.fds.get(low).is_some_and(|f| f.is_some()) {
                low += 1;
            }
            self.low.set(low as u64);
        }
        (low.max(min)..max).find(|&i| self.fds.get(i).is_none_or(|f| f.is_none()) && !self.shelf.reserved(i))
    }

    /// minfd 以上で空いている一番小さい fd に置く (なければ EMFILE)。空きは門の中で選び、ほかのスレッドの大きなロックなしの open が
    /// とっておいた fd (file::reserve) はとばす。作ったばかりのもの (ほかに持つ人がいない) なら、開いたものの数 (file::room) と、
    /// 持つ文字の量 (home::may_hold) も見る
    pub fn add(&mut self, file: FileRef, cloexec: bool, minfd: usize) -> Result<usize, i64> {
        if alloc::rc::Rc::strong_count(&file) == 1 {
            crate::file::room(0)?;
            file.borrow().node().map_or(Ok(()), |(_, s)| crate::home::may_hold(s.text(), 0))?;
        }
        let _w = self.gate.write();
        let i = self.free_fd(minfd, self.nofile).ok_or(-EMFILE)?;
        self.reach(i)?;
        self.set(i, Some(Fd { file, cloexec }));
        Ok(i)
    }

    /// 開く前に: あと 1 つ開けるか (Linux は、パスを引く前に fd をとっておく: だめなら O_CREAT でも作らない)
    pub fn spare(&self) -> Result<(), i64> {
        self.free_fd(0, self.nofile).ok_or(-EMFILE)?;
        crate::file::room(1)
    }

    /// いまのプロセスの表の写しを 1 つ (fork、unshare、close_range、分けていたものの exec)。cwd と根の文字を、もう 1 組持ってよいか、fd の
    /// 表が取れるか。alone (ほかのスレッドと分けていない) なら、だれも変えないので、とちゅうで大きなロックをゆずる
    pub fn copy(&self, alone: bool) -> Result<Files, i64> {
        crate::home::may_hold(self.cwd.text(), 1)?;
        crate::home::may_hold(self.root.text(), 1)?;
        // (子がはじめに開くもののために、少しゆとりを: ぴったりだと、その 1 つめで必ず表を取りなおす)
        let mut fds = Vec::new();
        crate::heap::room_in(&mut fds, (self.fds.len() | 7) + 1)?;
        for (i, f) in self.fds.iter().enumerate() {
            fds.push(f.clone());
            if alone {
                fd_batch(i);
            }
        }
        let mut new = self.bare();
        new.fds = fds;
        Ok(new)
    }

    /// fd のない写し
    fn bare(&self) -> Files {
        let Files { fds: _, low, cwd, cwd_ino, cwd_seen, root, root_ino, nofile, umask, gate, shelf, posix_locked: _, walked: _ } = self;
        Files {
            fds: Vec::new(),
            low: low.clone(),
            cwd: cwd.clone(),
            cwd_ino: cwd_ino.clone(),
            cwd_seen: cwd_seen.clone(),
            root: root.clone(),
            root_ino: root_ino.clone(),
            nofile: *nofile,
            umask: *umask,
            gate: gate.clone(),
            shelf: shelf.clone(),
            // ロックの持ち主はもとの表 (写しは 1 つも持たない)
            posix_locked: false,
            walked: 0,
        }
    }

    /// fd i までの表を取る (取れなければ ENOMEM: Linux の expand_files)
    fn reach(&mut self, i: usize) -> Result<(), i64> {
        let n = (i + 1).saturating_sub(self.fds.len());
        crate::heap::room_in(&mut self.fds, n)
    }

    /// fd i に置く (あったものは閉じる: dup2 と同じ。Linux の replace_fd: RLIMIT_NOFILE をこえれば EBADF)
    /// ほかのスレッドの大きなロックなしの open がとっておいた fd (まだ置いていない) なら EBUSY (Linux の do_dup2 と同じ)
    pub fn put_at(&mut self, i: usize, file: FileRef, cloexec: bool) -> Result<usize, i64> {
        if i >= self.nofile {
            return Err(-9);
        }
        let old = {
            let _w = self.gate.write();
            if self.shelf.reserved(i) {
                return Err(-16);
            }
            self.reach(i)?;
            self.set(i, Some(Fd { file, cloexec }))
        };
        // もとのものは門の外で落とす (最後の口なら、消したファイルの片づけでディスクを待って眠ることがある: そのあいだ、門を
        // 待つほかのスレッドは CPU を回しつづける)
        drop(old);
        Ok(i)
    }
}

/// スワップの先読みの覚え (スレッドごと。swap.rs の window): 先読みしたもののうち、使った数、前の数、前に読んだスロット
#[derive(Clone, Copy)]
pub struct Swapin {
    pub hits: u32,
    pub win: u32,
    pub prev: [u64; 4],
}

/// Proc::cred_work の印
pub const CRED_SECCOMP: u8 = 1;
pub const CRED_SANDBOX: u8 = 2;
/// ptrace されている (システムコールの入口と出口、シグナルで止まる: 大きなロックなしの道 (syscall::fast) を通らない)
pub const CRED_PTRACE: u8 = 4;
/// システムコールを SIGSYS で横取りする (sud.rs)
pub const CRED_SUD: u8 = 8;

/// 読み書きの数 (Linux の struct task_io_accounting: /proc/PID/io の 7 つ)。rchar と wchar は read と write の
/// システムコールが運んだバイト、syscr と syscw はその回数 (しくじったものも: Linux の vfs_read が中身の read を呼んだあと
/// に数える)、read_bytes はディスクから読んだバイト、write_bytes はページキャッシュのきれいなページを書いて dirty にした
/// バイト (ext4。tmpfs は書き出さないので数えない)、cancelled_write_bytes は書き出す前に切りつめで捨てた dirty のバイト
pub struct IoAc([core::sync::atomic::AtomicU64; 7]);

pub const IO_RCHAR: usize = 0;
pub const IO_WCHAR: usize = 1;
pub const IO_SYSCR: usize = 2;
pub const IO_SYSCW: usize = 3;
pub const IO_READ_BYTES: usize = 4;
pub const IO_WRITE_BYTES: usize = 5;
pub const IO_CANCELLED: usize = 6;

impl IoAc {
    pub const fn new() -> IoAc {
        IoAc([const { core::sync::atomic::AtomicU64::new(0) }; 7])
    }

    // [lockless]
    pub fn add(&self, k: usize, n: u64) {
        self.0[k].fetch_add(n, core::sync::atomic::Ordering::Relaxed);
    }

    pub fn get(&self) -> [u64; 7] {
        core::array::from_fn(|k| self.0[k].load(core::sync::atomic::Ordering::Relaxed))
    }
}

/// いまのスレッドの読み書きの数に足す (起動のときやアイドルなら何もしない)
// [lockless]
pub fn io_add(k: usize, n: u64) {
    if let Some(i) = cur() {
        procs()[i].ioac.add(k, n);
    }
}

/// read のシステムコール 1 回 (Linux の vfs_read の add_rchar と inc_syscr): 読めたバイトを rchar に、回数を syscr に
// [lockless]
pub fn io_read(r: Result<usize, i64>) {
    if let Ok(n) = r
        && n > 0
    {
        io_add(IO_RCHAR, n as u64);
    }
    io_add(IO_SYSCR, 1);
}

/// write のシステムコール 1 回 (add_wchar と inc_syscw)
// [lockless]
pub fn io_write(r: Result<usize, i64>) {
    if let Ok(n) = r
        && n > 0
    {
        io_add(IO_WCHAR, n as u64);
    }
    io_add(IO_SYSCW, 1);
}

/// getrusage の数 (struct rusage の ru_minflt、ru_majflt、ru_nvcsw、ru_nivcsw、ru_inblock、ru_oublock と、ru_msgsnd、
/// ru_msgrcv、ru_nsignals: aios がえらんだちがい getrusage-fields)
#[derive(Clone, Copy)]
pub struct Ru {
    pub minflt: u64,
    pub majflt: u64,
    pub nvcsw: u64,
    pub nivcsw: u64,
    pub inblock: u64,
    pub oublock: u64,
    pub msgsnd: u64,
    pub msgrcv: u64,
    pub nsignals: u64,
}

impl Ru {
    pub const ZERO: Ru = Ru { minflt: 0, majflt: 0, nvcsw: 0, nivcsw: 0, inblock: 0, oublock: 0, msgsnd: 0, msgrcv: 0, nsignals: 0 };

    fn add(&mut self, o: &Ru) {
        self.minflt += o.minflt;
        self.majflt += o.majflt;
        self.nvcsw += o.nvcsw;
        self.nivcsw += o.nivcsw;
        self.inblock += o.inblock;
        self.oublock += o.oublock;
        self.msgsnd += o.msgsnd;
        self.msgrcv += o.msgrcv;
        self.nsignals += o.nsignals;
    }
}

/// スレッドひとつの数 (Linux の accumulate_thread_rusage: 読み書きは 512 バイトの数。task_io_get_inblock と oublock)
fn thread_ru(t: &Proc) -> Ru {
    let io = t.ioac.get();
    Ru {
        minflt: t.min_flt,
        majflt: t.maj_flt,
        nvcsw: t.nvcsw,
        nivcsw: t.nivcsw,
        inblock: io[IO_READ_BYTES] >> 9,
        oublock: io[IO_WRITE_BYTES] >> 9,
        msgsnd: t.msgsnd,
        msgrcv: t.msgrcv,
        nsignals: t.nsignals,
    }
}

/// getrusage の答えのもと: ユーザーとカーネルの時間 (ns)、数、いちばん多く持ったページの数
#[derive(Clone, Copy)]
pub struct Usage {
    pub user: u64,
    pub sys: u64,
    pub ru: Ru,
    pub maxrss: u64,
}

impl Usage {
    pub const ZERO: Usage = Usage { user: 0, sys: 0, ru: Ru::ZERO, maxrss: 0 };
}

/// getrusage の who (RUSAGE_BOTH は wait4 と waitid が子に: 子の分と、子が回収したものの分)
#[derive(Clone, Copy, PartialEq)]
pub enum Who {
    Self_,
    Thread,
    Children,
    Both,
}

/// getrusage (Linux の kernel/sys.c の getrusage)。Self_ は生きているスレッドと終わったスレッドの分、Thread はそのスレッド
/// だけ、Children は回収した子の分。ru_maxrss は、exec や終わったスレッドで覚えたものと、いまのアドレス空間の
/// いちばん多かったとき (Children は回収した子のいちばん大きなもの)
pub fn usage(p: &Proc, who: Who) -> Usage {
    let l = find_leader_any(p.tgid).map(|l| &*l);
    let mut u = Usage::ZERO;
    if matches!(who, Who::Children | Who::Both) {
        if let Some(l) = l {
            let cs = l.child_sys_ns.min(l.child_cpu_ns);
            (u.user, u.sys, u.ru, u.maxrss) = (l.child_cpu_ns - cs, cs, l.ru_child, l.cmaxrss);
        }
        if who == Who::Children {
            return u;
        }
    }
    let (us, sy) = user_sys_ns(p, who == Who::Thread);
    u.user += us;
    u.sys += sy;
    if who == Who::Thread {
        u.ru.add(&thread_ru(p));
    } else {
        if let Some(l) = l {
            u.ru.add(&l.ru_dead);
        }
        // 終わったスレッド (ゾンビ) の分は、もう代表の ru_dead に
        for q in group(p.tgid).filter(|q| !(q.thread && q.state == State::Zombie)) {
            u.ru.add(&thread_ru(q));
        }
    }
    if let Some(l) = l {
        u.maxrss = u.maxrss.max(l.maxrss);
    }
    if let Some(m) = &p.mm {
        u.maxrss = u.maxrss.max(m.get().pt.hiwater() as u64);
    }
    u
}

/// アドレス空間のいちばん多かったときを、代表スレッドの maxrss に (exec で捨てる前と、スレッドが終わるとき: Linux の
/// setmax_mm_hiwater_rss(&sig->maxrss, mm))
fn keep_maxrss(p: &Proc, mm: &Shared<Mm>) {
    let h = mm.get().pt.hiwater() as u64;
    if let Some(l) = find_leader_any(p.tgid) {
        l.maxrss = l.maxrss.max(h);
    }
}

/// スレッドかスレッドグループ (生きているスレッドと終わったスレッドの分) の読み書きの数
pub fn io_counts(p: &Proc, thread: bool) -> [u64; 7] {
    if thread {
        return p.ioac.get();
    }
    let mut v = find_leader_any(p.tgid).map_or([0; 7], |l| l.ioac_dead);
    for q in group(p.tgid) {
        let t = q.ioac.get();
        for k in 0..7 {
            v[k] += t[k];
        }
    }
    v
}

pub struct Proc {
    /// 表の番号と、取ったメモリの頭からのずれ (slot_mem が入れて、変わらない)
    idx: u16,
    off: u8,
    pub state: State,
    /// 走っている (最後に走った) CPU
    pub cpu: usize,
    /// スレッド ID。プロセスの代表スレッドでは tgid と同じ
    pub pid: u32,
    pub tgid: u32,
    pub ppid: u32,
    pub mm: Option<Shared<Mm>>,
    pub files: Option<Shared<Files>>,
    /// wait4 が返す status (終了コード << 8、またはシグナル番号)
    pub xstatus: i32,
    /// 終わるように言われた。sleep から戻ったら確かめる
    pub killed: bool,
    /// それが、いつか (tick)
    pub killed_at: u64,
    /// スレッドグループ全体の終了 status (代表スレッドに置く)
    group_exit: Option<i32>,
    /// 終わりはじめた (Linux の PF_EXITING)。代表スレッドなら、ほかのスレッドがみな終わるのを待っている (park: Linux の、
    /// 片づけられるまえのゾンビの代表。/proc では Z)
    pub exiting: bool,
    /// シグナルのハンドラ (スレッドグループで共有)
    pub sigacts: Option<Shared<SigTable>>,
    /// たまっているシグナルと、ブロックしているシグナル (ビット sig-1)
    pub sig_pending: u64,
    /// プロセスに送られてこのスレッドが預かっているもの (kill、sigqueue: Linux の shared_pending)。sig_pending (スレッドに
    /// 来たもの: tgkill、フォールト) とは別にたまり (同じシグナルが両方に 1 つずつ)、スレッドに来たものを先に受けとる。
    /// /proc/PID/status の ShdPnd
    pub sig_shared: u64,
    /// 代表スレッドに置く: ブロックしているスレッドが預かっているかもしれないもの (多めのことはあっても、足りないことはない。
    /// signal::claim が、ほかのスレッドを見なくてよいかを決める)
    pub sig_held: u64,
    /// sig_shared の siginfo (はじめてプロセスに来たときにヒープに。表 (NPROC) に 2.6 KiB ずつ持つと、カーネルが
    /// 64 MiB をこえて UEFI の起動で置き場をとれなかった)
    pub sig_shared_info: Option<alloc::boxed::Box<[SigInfo; NSIG]>>,
    /// 同じ RT シグナルの 2 つめから (プロセスに来たものか、番号、siginfo): ためた順。はじめのものは sig_info と
    /// sig_shared_info に
    pub sig_more: Vec<(bool, i32, SigInfo)>,
    pub sig_mask: u64,
    pub sig_info: [SigInfo; NSIG],
    /// sigsuspend で一時的に変える前のマスク
    pub saved_mask: Option<u64>,
    /// rt_sigtimedwait で待っているシグナル (ブロックされていても起こす)
    pub sigwait: u64,
    pub altstack: AltStack,
    /// プロセスグループとセッション
    pub pgid: u32,
    pub sid: u32,
    /// システムコールに入ったときの x0 (やり直し用)
    pub orig_x0: u64,
    /// setitimer の (期限 (起動からの ns), 間隔 (ns), 鳴った時刻) と POSIX タイマー (代表スレッドに置く)。くり返しは
    /// SIGALRM を受けとったときに、鳴った時刻からの間の目盛りで鳴らしなおす (それまで期限は 0: Linux と同じ)
    pub itimer: (u64, u64, u64),
    pub itimer_due: Hr,
    /// setitimer の ITIMER_VIRTUAL (ユーザーの時間) と ITIMER_PROF (ユーザーとシステムの時間) の、(鳴るときのプロセスの CPU
    /// 時間 (ns、0 なら止まっている), 間隔)。代表スレッドに置く
    pub cpu_itimers: [(u64, u64); 2],
    /// rlimit (Linux の signal_struct の rlim: スレッドグループで 1 つ。代表スレッドに置く: rlimit / set_rlimit)。
    /// None ならはじめの値 (default_rlimits)。表 (NPROC) に 256 バイトずつ持たないように、変えたときにヒープに
    pub rlim: Option<alloc::boxed::Box<[[u64; 2]; RLIM_NLIMITS]>>,
    /// RLIMIT_FSIZE のソフトの写し (スレッドごと。set_rlimit と clone がそろえる): 大きなロックなしの書く道 (file.rs の
    /// fast_pwrite、fast_write_file) が、上限のあるときはふつうの道へまわすために
    pub fsize_max: u64,
    /// RLIMIT_AS か RLIMIT_DATA のソフトに上限があるか (スレッドごとの写し: 大きなロックなしの mmap (syscall::fast) が、
    /// あればふつうの道 (may_map) へまわす)
    pub mem_limited: bool,
    /// wait が返した子の rusage (rusage_both。wait4 と waitid が書く)
    pub wait_ru: Usage,
    /// 同じく、受けとった子の uid (waitid の si_uid)
    pub wait_uid: u32,
    /// RLIMIT_CPU: 次に SIGXCPU を送る CPU 時間 (ns、0 はソフトの上限。代表スレッド: posix_timers::hr)
    pub xcpu_at: u64,
    /// OOM のときの選ばれやすさ (-1000..1000) とその下限 (CAP_SYS_RESOURCE なしで下げられるところ。Linux の
    /// signal->oom_score_adj と oom_score_adj_min: 代表スレッドに置く。fork で受けつぐ。oom.rs と /proc/PID/oom_score_adj)
    pub oom_score_adj: i16,
    pub oom_score_adj_min: i16,
    /// personality (Linux の task->personality: スレッドごと。fork で受けつぐ。aios が見るのは ADDR_NO_RANDOMIZE だけ (aslr.rs): personality と
    /// /proc/PID/personality)
    pub personality: u32,
    /// タイマーのゆとり (ns: prctl の PR_SET_TIMERSLACK と /proc/PID/timerslack_ns) と、0 にしたときにもどす値 (fork した
    /// ときの親の値)。aios のタイマーはゆとりを使わない (覚えて返すだけ)
    pub timer_slack_ns: u64,
    pub default_slack_ns: u64,
    /// いま入っているシステムコールの番号 (ユーザーからほかの入り方で入ったなら -1: trap.rs。/proc/PID/syscall)
    pub sysno: i64,
    /// 親が終わったときに受けるシグナル (prctl の PR_SET_PDEATHSIG: スレッドごと。fork した子は 0、id が変われば 0)
    pub pdeath_signal: u8,
    /// みなし子をひきとる (PR_SET_CHILD_SUBREAPER: 代表スレッドに。fork では受けつがない: Linux の is_child_subreaper)
    pub child_subreaper: bool,
    /// PR_MCE_KILL (0 既定、1 遅く、2 はやく: Linux の PF_MCE_PROCESS と PF_MCE_EARLY)。aios は覚えて見せるだけ
    pub mce_kill: u8,
    /// いる cgroup (cgroup v2 の木の、ディレクトリの ino: 1 は根。Linux の task の dfl の css_set の cgroup。スレッドごと
    /// (aios の cgroup は domain だけなので、プロセスのスレッドはみな同じ)。fork とスレッドで受けつぐ (clone3 の
    /// CLONE_INTO_CGROUP ならそこ)。cgroup.rs が cgroup.procs に書かれたときに変える。番号だけで、木は cgroup.rs が持つ
    pub cgroup: u64,
    /// cgroup v1 の名前つきの木で、根でないところにいるもの (cgroup1.rs の cgroup の番号。木ごとに 1 つまで、なければその
    /// 木の根。Linux の css_set の v1 の cgroup)。fork とスレッドで受けつぐ (CLONE_INTO_CGROUP でも: v2 だけのもの)。
    /// cgroup1.rs が tasks と cgroup.procs に書かれたときに変える
    pub cg1: Vec<u64>,
    /// cgroup の memory controller の入れもの (memcg.rs の番号。0 は根: 数えない)。cgroup.rs が cgroup と入れものが
    /// 変わるたびになおす (domain の cgroup から上で memory を持つはじめのもの)。fork とスレッドで受けつぐ
    pub memcg: u16,
    /// memory.high (上限を見ない ext4 のページなら memory.max も) をこえて charge したページの数: ユーザーへ戻るときに
    /// 回収して待たせる (memcg::handle_high → cgroup.rs の mem_high。Linux の memcg_nr_pages_over_high)
    pub memcg_high: u32,
    /// memcg_high を払っているところ (memcg::handle_high。回収の中の give_way から、かさねて入らない)
    pub memcg_paying: bool,
    /// このタスクのカーネルのスタックを数えた memory の入れもの (作ったタスクのもの。0 は数えていない)。終わるときに外す
    pub kstack_memcg: u16,
    /// cgroup の io controller の入れもの (blkcg.rs の番号。0 は根: 数えない)。cgroup.rs が cgroup と入れものが変わる
    /// たびになおす (domain の cgroup から上で io を持つはじめのもの)。fork とスレッドで受けつぐ
    pub iocg: u16,
    /// io.max の上限をこえて読み書きした: ユーザーへ戻るときに、この時刻 (起動からの ns) まで待つ (blkcg::wait)
    pub io_until: u64,
    /// スワップの先読みの数を決めるもの (swap.rs の window)
    pub swapin: Swapin,
    /// さいごに汚した ext4 のブロック (blkcg::dirtied: つづきか) と、いま書いているのは汚したときに数えたものか (blkcg::paid)
    pub io_dirtied: u64,
    pub io_paid: bool,
    /// cgroup.freeze で凍らせるように言われた (cgroup.rs が set_freezing で立てる: Linux の JOBCTL_TRAP_FREEZE) と、
    /// 凍って眠っている (freeze_while_frozen の中: Linux の cgroup_task_frozen)。シグナルの道で、とけるか SIGKILL まで眠る
    pub freezing: bool,
    pub frozen: bool,
    /// nice (-20..19) とスケジューラの決まり (Linux の task の static_prio と policy: スレッドごと。fork とスレッドで
    /// 受けつぐ)。policy は 0 SCHED_OTHER、1 FIFO、2 RR、3 BATCH、5 IDLE、6 DEADLINE。FIFO と RR は、いつもほかより先に
    /// 走る (rt.rs。DEADLINE は覚えるだけで、CFS のように回す)。rt_priority は FIFO / RR の優先度。reset_on_fork は SCHED_RESET_ON_FORK、
    /// slice_ns は sched_setattr の sched_runtime (0 は既定: /proc/PID/sched の se.slice)
    pub nice: i8,
    /// 走ってよい CPU (sched_setaffinity。ビットごと。fork とスレッドと exec で受けつぐ: Linux の cpus_mask)
    pub affinity: u64,
    /// つぎに走るまで、使わない CPU (crowded: こみあったコアから出るところ)
    shun: u64,
    pub policy: u8,
    pub rt_priority: u8,
    pub reset_on_fork: bool,
    pub slice_ns: u64,
    pub rt: Rt,
    /// 待っている PI の futex (futex.rs の lock_pi)
    pub pi_wait: Option<crate::futex::Key>,
    /// CPU をゆずった数: 眠った (自分から) と、走れるままゆずった (Linux の nvcsw と nivcsw: /proc/PID/sched)
    pub nvcsw: u64,
    pub nivcsw: u64,
    /// ページフォルト (EL0 からのもの: すべて、片づいた小さいもの、大きいもの。Linux の PERF_COUNT_SW_PAGE_FAULTS と
    /// min_flt、maj_flt) と、ほかの CPU へ移った数 (nr_migrations)。perf.rs が読む
    pub pgfault: u64,
    pub min_flt: u64,
    pub maj_flt: u64,
    pub nr_migrations: u64,
    /// 切りかえたとき、みなの覚えを作っている途中だった (heap.rs の common の重なり)
    heap_common: u32,
    /// ソケットで送ったメッセージと受けたメッセージ (send、sendto、sendmsg、sendmmsg の 1 つずつと、ソケットへの write。
    /// 受けるほうは 1 バイト以上受けたもの) と、ハンドラに渡したシグナルの数 (BSD の ru_msgsnd、ru_msgrcv、ru_nsignals。
    /// aios がえらんだちがい (getrusage-fields): Linux はいつも 0)
    pub msgsnd: u64,
    pub msgrcv: u64,
    pub nsignals: u64,
    /// 走れるようになってから走るまで待った時間 (ns) と、走れるようになった時刻 (Linux の sched_info.run_delay と
    /// last_queued: /proc/PID/schedstat)
    pub run_delay: u64,
    queued_at: u64,
    /// CPU で走らせた回数 (Linux の sched_info.pcount)
    pub pcount: u64,
    /// 読み書きの数 (Linux の task_io_accounting: /proc/PID/io)。大きなロックなしの道でも足すので atomic
    pub ioac: IoAc,
    /// 代表スレッドだけ: 終わったスレッドの ioac (Linux の signal->ioac)
    pub ioac_dead: [u64; 7],
    pub timers: BTreeMap<i32, PosixTimer>,
    /// 代表スレッドだけ: 次の POSIX タイマーの ID (Linux の next_posix_timer_id: 使いまわさずに増やす。exec でも消えない)
    pub timer_next_id: i32,
    /// 親が SIGCHLD を無視しているので、終わったらすぐ片付ける
    autoreap: bool,
    /// 終わったときに親へ送るシグナル (clone の flags の下の 8 ビット。0 はなし、ふつうは SIGCHLD)。SIGCHLD でなければ、
    /// wait には __WCLONE か __WALL がいる。exec するか、親が終われば SIGCHLD に
    pub exit_signal: u8,
    /// 終わったらひとりでに片づき、親に何も知らせない (clone3 の CLONE_AUTOREAP: Linux の signal->autoreap。exec しても)
    self_reap: bool,
    /// execve するたびに進む番号と、作られたときの親の番号 (Linux の self_exec_id と parent_exec_id)。親が execve した
    /// あとは、SIGCHLD でない終わりのシグナルは送らない (setuid のプログラムになった親に、好きなシグナルを送れないように)
    exec_id: u32,
    parent_exec: u32,
    /// ユーザーとグループ
    pub cred: crate::cred::Cred,
    /// cred の seccomp と landlock の層 (sandbox) があるかの印 (CRED_SECCOMP、CRED_SANDBOX)。この 2 つはほかのスレッドが
    /// 書くことがある (TSYNC) ので、大きなロックなしの道 (syscall::fast、file::fast_open、fastdir) は cred を読まずにこれを
    /// 見る (Linux の TIF_SECCOMP と同じく atomic に立てる)。cred のそれを書いたら sync_cred_work で
    pub cred_work: core::sync::atomic::AtomicU8,
    /// CRED_SECCOMP のとき: フィルタが引数によらずいつも許すシステムコールの番号 (seccomp_allows。cred_work と同じく、cred を
    /// 読まずに。Linux の action_cache の allow_native)
    seccomp_allow: [core::sync::atomic::AtomicU64; 8],
    /// プログラムの名前 (/proc/PID/stat や ps に出る。最大 15 バイト)
    pub comm: [u8; 16],
    /// 投機的なストアの追いこし (SSB) の印 (prctl の PR_SET_SPECULATION_CTRL: cpuvuln::SSB_*)。fork で受けつぐ
    pub spec_ssb: u8,
    /// trace の名前の絞りに合うかの覚え: (絞りの版 << 1 | 合う)。版が trace::FILTER_GEN と同じあいだ使う (trace::wanted)
    pub trace_mark: u64,
    /// 代表でないスレッド。親は wait せず、終わったらスケジューラが片付ける
    thread: bool,
    /// カーネルの中だけで動くスレッド (kthread: 書き出しの flush)。ユーザー空間へ戻らず、シグナルを受けない
    pub kthread: bool,
    /// 書き出しのスレッドが追いつかないほど書いた: (ファイルシステム, まだ待っていないブロックの数)。システムコールの終わりと、長い
    /// 書きのあいまに待つ (vfs::balance_dirty)
    pub dirtied: Option<(usize, u32)>,
    /// dirtied の数がこれをこえるまで、待つか (vfs::Inode::brake) を見ない (Linux の nr_dirtied_pause)
    pub dirtied_look: u32,
    /// 取れなくても耐える区間 (heap::fallible) の深さ: この中でヒープが取れなければ null (ENOMEM)。予備は使わない
    pub fallible: u32,
    /// 終了時に 0 を書いて futex で起こす場所 (CLONE_CHILD_CLEARTID)
    pub clear_tid: usize,
    /// set_robust_list の頭 (struct robust_list_head のユーザーの番地。0 はなし)。終わるときと exec で
    /// futex::exit_robust_list がたどる。fork の子は 0 から (Linux の futex_init_task)
    pub robust_list: usize,
    /// rseq(2) で置いたところ (rseq.rs)
    pub rseq: crate::rseq::Rseq,
    /// PR_SET_SYSCALL_USER_DISPATCH の決まり (sud.rs。変えたら sync_cred_work)
    pub sud: crate::sud::Sud,
    /// システムコールの監査の入れもの (audit.rs の Ctx: audit を一度でも on にしたあとに作ったスレッドだけ)
    pub audit: Option<alloc::boxed::Box<dyn core::any::Any>>,
    /// はじめて走るとき (forkret)、大きなロックを放してから自分の tid を書く場所 (CLONE_CHILD_SETTID。Linux の
    /// schedule_tail と同じ。fork の子では書くと COW になるので、前は親の clone が大きなロックを持ったまま写していた)
    set_child_tid: usize,
    /// CLONE_VFORK で作られた子: exec か終わりまで待っている親の pid (なければ 0)
    pub vfork_parent: u32,
    /// CLONE_VM | CLONE_VFORK で作られて、まだ exec していないプロセス (代表スレッドに置く): アドレス空間を借りているだけ
    /// (Linux 7.5 の signal->vfork_child。oom.rs)
    pub vfork_child: bool,
    /// 代表でないスレッドが execve した (代表スレッドに置く): 代表スレッドが check_killed でそのプログラムになって続ける
    /// (Linux と同じく PID はそのまま、親から見て終わらない)
    exec_takeover: Option<alloc::boxed::Box<Takeover>>,
    /// fork の前半: 大きなロックの外 (syscall::fast) で PTE を写しておいた表。その例外の中で clone が使うか、
    /// 使わなければ trap.rs が捨てる (drop_prefork)
    pub prefork: Option<crate::vm::Prefork>,
    /// execve を引きついだばかり: 割り込まれた前のシステムコールをやり直さない (signal::deliver が見る)
    pub no_restart: bool,
    /// ジョブ制御 (代表スレッドだけが使う): 止められているか、
    /// wait (WUNTRACED / WCONTINUED) にまだ知らせていない停止のシグナル / 再開
    pub stopped: bool,
    pub stop_report: i32,
    pub cont_report: bool,
    /// ptrace (signal.rs の ptrace_stop と ptrace.rs。Linux の task->ptrace、parent、jobctl): tracer のスレッドグループ
    /// (0 は ptrace されていない)、SEIZE したか、SETOPTIONS の印、PTRACE_SYSCALL で続けている、INTERRUPT を受けた
    pub ptracer: u32,
    pub pt_seized: bool,
    pub pt_opts: u32,
    pub pt_syscall: bool,
    pub pt_interrupt: bool,
    /// PTRACE_LISTEN: グループの止まりのまま SIGCONT を待っている。来たら pt_retrap を立てて起こす (また知らせる)
    pub pt_listen: bool,
    pub pt_retrap: bool,
    /// PTRACE_SYSEMU: システムコールの入口で止まり、呼ばない (Linux の SYSCALL_WORK_SYSCALL_EMU)
    pub pt_sysemu: bool,
    /// PTRACE_SINGLESTEP: 1 命令ずつ (Linux の TIF_SINGLESTEP。hwdebug.rs が MDSCR_EL1.SS を立てる。x86 は RFLAGS の TF で、
    /// pt_forced は、それを tracer が立てた印 (TIF_FORCED_TF): arch の regs.rs の step_on、step_off)
    pub pt_step: bool,
    pub pt_forced: bool,
    /// ハードウェアのブレークポイントとウォッチポイント (ptrace の NT_ARM_HW_BREAK / WATCH。fork でわたさず exec で消す)
    pub hwdbg: Option<alloc::boxed::Box<crate::hwdebug::State>>,
    /// ptrace で止まっている: wait に知らせる status (0 は止まっていない)、もう知らせたか、そのときの siginfo (番号と中身。None は
    /// SEIZE していないもののグループの止まり: Linux の last_siginfo が NULL)、
    /// ユーザーのレジスタ (止まっているあいだだけ: tracee のカーネルのスタックの上)、tracer が続けさせたとき入れるシグナル
    pub pt_status: i32,
    pub pt_reported: bool,
    pub pt_info: Option<(i32, crate::signal::SigInfo)>,
    pub pt_tf: *mut crate::trap::TrapFrame,
    pub pt_resume: Option<i32>,
    /// GETEVENTMSG の値 (PTRACE_EVENT_* の値。システムコールの入口は 1、出口は 2、シグナルの止まりは 0)、システムコールから戻る
    /// 前に止まる知らせ (fork と exec: (PTRACE_EVENT_*, 値))
    pub pt_msg: u64,
    pub pt_event: Option<(i32, u64)>,
    /// fork してから exec した (Linux の PF_FORKNOEXEC が消えた): 親はもう setpgid で動かせない (EACCES)
    pub execed: bool,
    /// ユーザーモードで動いた時間 (tick)。代表スレッドは終わったスレッドの分も持つ
    pub utime: u64,
    /// CPU で走った時間 (ns: ユーザーもカーネルも。Linux の sum_exec_runtime)。スケジューラが走らせるたびに足す。
    /// CLOCK_THREAD_CPUTIME_ID と CPU の時計 (timer.rs の clock_ns)
    pub cpu_ns: u64,
    /// いま走りはじめた時刻 (uptime の ns。走っていなければ 0)
    pub ran_at: u64,
    /// 代表スレッドだけ: 終わったスレッドの cpu_ns (CLOCK_PROCESS_CPUTIME_ID に足す)
    pub cpu_dead_ns: u64,
    /// cpu_ns のうちカーネルで走った時間 (ns: Linux の stime。utime は cpu_ns - sys_ns)。EL0 からの例外の入口から、EL0 に
    /// もどるか切りかわるまで (trap.rs の kernel_enter / kernel_leave)
    pub sys_ns: u64,
    /// いまカーネルで走りはじめた時刻 (uptime の ns。ユーザーで走っているか、走っていなければ 0)
    pub kern_at: u64,
    /// 代表スレッドだけ: 終わったスレッドの sys_ns
    pub sys_dead_ns: u64,
    /// 代表スレッドだけ: 回収した子 (とその子孫) の走った時間とカーネルの時間 (ns: RUSAGE_CHILDREN、tms_cutime / cstime)
    pub child_cpu_ns: u64,
    pub child_sys_ns: u64,
    /// 代表スレッドだけ: 終わったスレッドの getrusage の数 (Linux の signal の min_flt、nvcsw、inblock など) と、回収した
    /// 子 (とその子孫) の数 (cmin_flt など: RUSAGE_CHILDREN)
    pub ru_dead: Ru,
    pub ru_child: Ru,
    /// 代表スレッドだけ: exec で捨てたアドレス空間と、終わったスレッドのアドレス空間の、いちばん多く持ったページの数
    /// (Linux の signal の maxrss) と、回収した子のそれのいちばん大きなもの (cmaxrss)
    pub maxrss: u64,
    pub cmaxrss: u64,
    /// 走る順番 (sched.rs) と、使った時間を数えたところまでの時刻 (account)
    se: sched::Ent,
    charged_at: u64,
    /// セッションの組 (autogroup)
    pub auto: Option<Rc<sched::Auto>>,
    /// 走らせた回数 (/proc/threads。調べもの用)
    pub nrun: u64,
    /// 眠りはじめた tick (/proc/ai/threads の slept_s。どれだけ眠りつづけているか)
    pub slept_at: u64,
    /// 0 でなければ、いまは「ディスクを待つあいだ眠ってよい」読むだけの道の中 (file::read の ext4 のファイル、
    /// pread)。extfs の with_block がキャッシュにないブロックを読むとき、回らずに眠る (io_sleepable)
    pub io_sleep: u32,
    /// 0 でなければ、いまは「書き出し (ext4 の flush) がディスクを眠って待ってよい」ところ (fsync、sync: システムコールの
    /// いちばん外。何も借りていない)。flush_sleepable
    pub flush_sleep: u32,
    /// シグナルでは起こさない眠りの中 (sleep_nointr: ディスクの要求の終わりを待つ。Linux の TASK_UNINTERRUPTIBLE、ps の D)
    pub nointr: bool,
    /// 待ちの目もり (psi.rs): いま数えてあるようす、眠ればディスクを待っている (as_io)、回収の中 (memstall の重なり)、数える組
    pub psi_on: u8,
    pub psi_io: bool,
    pub psi_mem: u16,
    pub psi: Option<Rc<crate::psi::Group>>,
    /// PID の namespace の 1 番が、中のものがみないなくなるのを待っている (zap_pid_ns)。もうメモリもファイルも手放した
    pub zapping: bool,
    /// SIGKILL でだけ起きる眠りの中 (sleep_killable: seccomp の WAIT_KILLABLE_RECV。Linux の TASK_KILLABLE)
    pub killable: bool,
    /// ディスクを読まない区間 (preadv2 の RWF_NOWAIT): キャッシュになければ EAGAIN (extfs の with_block)
    pub noio: u32,
    /// 眠らない区間 (awake): ディスクは回って待つ
    awake: u32,
    /// 新しく読んだものをキャッシュに残さない区間 (RWF_DONTCACHE)
    pub dontcache: u32,
    /// read のとちゅう: 開いた口の先読みの知らせと、のこりのページの数 (64 KiB ずつ読むので、キャッシュの下からは見えない)
    read_hint: crate::vfs::FaultRa,
    /// io_restart の中か: 中なら、ディスクから読みたいところ (IoWant。まだなければ数が 0)
    io_want: Option<IoWant>,
    /// 大きなロックなしの道 (syscall::fast) が、キャッシュになくてやめたブロック [b, b + n) (fast_want)
    fast_want: Option<IoWant>,
    /// 起こされた時刻 (ns、走りだしたら 0)。起こされてから走るまで (/proc/bkl の「起こされてから走るまで」)
    woken_ns: u64,
    /// sched_yield で順番をゆずった (CPU からおりるときに、後ろに回す)
    pub yielded: bool,
    /// 回収した子 (とその子孫) の utime
    pub cutime: u64,
    /// 作った tick (/proc/PID/stat の starttime)
    pub start: u64,
    /// PID の namespace (ns.rs。None ははじめのもの) と、その中の番号
    pub pid_ns: Option<alloc::rc::Rc<crate::ns::Pid>>,
    /// /proc を読んでいるあいだの、番号を見せる PID の namespace (ns.rs の view)
    pub pid_view: Option<Option<alloc::rc::Rc<crate::ns::Pid>>>,
    pub vpid: u32,
    /// 外側の段の番号 (外から 2 つめの段から順に: いちばん外は pid、いちばん内は vpid。入れ子でなければ空)
    pub vpids: Vec<u32>,
    pub chan: usize,
    /// 最後に呼んだシステムコールの番号と最初の 2 つの引数 (/proc/threads で見る)
    pub last_sys: (u64, u64, u64),
    /// いまのシステムコールがしくじったわけ (why.rs。/proc/ai/why)
    pub why: crate::why::Note,
    /// 最後の例外 (pc、アドレス、ESR の EC)。シグナルで落ちたときに出す
    pub last_fault: (u64, u64, u64),
    /// 最後に落ちたときの ESR (調べもの用: WnR、CM など)
    pub last_esr: u64,
    pub last_lr: u64,
    /// そのときの x0, x1, x19 (落ちたときに、文字列なら出す)
    pub last_regs: [u64; 3],
    /// 最後に落ちたときの sp (調べもの用)
    pub last_sp: u64,
    /// 眠っている期限 (起動からの ns。0 は無し: nap) と、それを待つところ
    pub wake_ns: u64,
    wake_hr: Hr,
    /// その期限を決めた、壁の時計か TAI の時刻 (sleep_due。時計を合わせたら wake_ns を直す: clock_was_set)
    wake_due: Option<crate::timer::Due>,
    /// ソケットの受けとりで眠るときの締め切り (tick、0 なら無し。recvmmsg の timeout: socket::mmsg がおく)
    pub recv_deadline: u64,
    /// このシステムコールが待っている期限 (起動からの ns、0 は無し。timeout_at が置く): シグナルで割りこまれたら、
    /// syscall.rs が Restart にのせる
    pub call_at: u64,
    /// ハンドラを呼ばずにやりなおすときの期限 (signal.rs の deliver_now が置き、次の dispatch が resume_at へ)
    pub restart_at: u64,
    /// このシステムコールが、はじめの期限のままでやりなおすもの (0 は無し。timeout_at が 1 度だけ使う)
    pub resume_at: u64,
    /// 眠りの待ち行列のつなぎ
    wq: Link,
    /// pid のハッシュごとの並びのつなぎ (PIDS)
    ph: Link,
    /// スレッドグループの並び (group) と、代表なら、プロセスグループの並び (pgrp)
    tg: Link,
    pg: Link,
    /// いる cgroup の並び (in_cgroup) と、cgroup の pids の数に入っているか (recount)
    cg: Link,
    pid_in: bool,
    /// この代表のスレッドグループが、だれかを ptrace したことがある (tracee をさがすのは、そのときだけ)
    pub tracer: bool,
    /// 子 (fork したプロセス。スレッドは入らない) の並びの先頭と末尾のスロット。代表スレッドが持つ (Linux の
    /// children)。wait4 と、終わるときに子を init にわたすのは、これだけを見る (前は生きているものをみな見ていた)
    kids: (u16, u16),
    /// 親 (代表スレッド) の子の並びのつなぎ (Linux の sibling と real_parent)
    sib: Sib,
    /// poll で眠っているとき、起こしてほしいものの印 (None は何でも)
    pub poll_keys: Option<Rc<Polling>>,
    context: Context,
    pub tls: crate::arch::Tls,
    pub fp: FpState,
}

impl Proc {
    /// このスロットのメモリを、いま fork しているもののに (か、だれのものでもなく: ヒープの札)
    fn hand(&mut self, used: bool) {
        unsafe { crate::heap::hand((self as *mut Proc as *mut u8).sub(self.off as usize), used) }
    }

    const UNUSED: Self = Self {
        idx: 0,
        off: 0,
        state: State::Unused,
        cpu: 0,
        pid: 0,
        tgid: 0,
        ppid: 0,
        mm: None,
        files: None,
        xstatus: 0,
        killed: false,
        killed_at: 0,
        group_exit: None,
        exiting: false,
        sigacts: None,
        sig_pending: 0,
        sig_shared: 0,
        sig_held: 0,
        sig_mask: 0,
        sig_info: [SigInfo::ZERO; NSIG],
        sig_shared_info: None,
        sig_more: Vec::new(),
        saved_mask: None,
        sigwait: 0,
        altstack: AltStack::NONE,
        pgid: 0,
        sid: 0,
        orig_x0: 0,
        itimer: (0, 0, 0),
        itimer_due: Hr::new(),
        rlim: None,
        fsize_max: RLIM_INFINITY,
        mem_limited: false,
        wait_ru: Usage::ZERO,
        wait_uid: 0,
        cpu_itimers: [(0, 0); 2],
        xcpu_at: 0,
        oom_score_adj: 0,
        oom_score_adj_min: 0,
        personality: 0,
        cgroup: crate::ns::CGROUP_ROOT,
        cg1: Vec::new(),
        memcg: 0,
        memcg_high: 0,
        memcg_paying: false,
        kstack_memcg: 0,
        iocg: 0,
        io_until: 0,
        swapin: Swapin { hits: 0, win: 0, prev: [0; 4] },
        io_dirtied: 0,
        io_paid: false,
        freezing: false,
        frozen: false,
        nice: 0,
        affinity: u64::MAX,
        shun: 0,
        policy: 0,
        rt_priority: 0,
        reset_on_fork: false,
        slice_ns: 0,
        rt: Rt::NEW,
        pi_wait: None,
        timer_slack_ns: 50_000,
        default_slack_ns: 50_000,
        sysno: -1,
        pdeath_signal: 0,
        child_subreaper: false,
        mce_kill: 0,
        nvcsw: 0,
        nivcsw: 0,
        pgfault: 0,
        min_flt: 0,
        maj_flt: 0,
        nr_migrations: 0,
        heap_common: 0,
        msgsnd: 0,
        msgrcv: 0,
        nsignals: 0,
        run_delay: 0,
        queued_at: 0,
        pcount: 0,
        ioac: IoAc::new(),
        ioac_dead: [0; 7],
        ru_dead: Ru::ZERO,
        ru_child: Ru::ZERO,
        maxrss: 0,
        cmaxrss: 0,
        timers: BTreeMap::new(),
        timer_next_id: 0,
        autoreap: false,
        exec_id: 0,
        parent_exec: 0,
        exit_signal: crate::signal::SIGCHLD as u8,
        self_reap: false,
        cred: crate::cred::Cred::ROOT,
        cred_work: core::sync::atomic::AtomicU8::new(0),
        seccomp_allow: [const { core::sync::atomic::AtomicU64::new(0) }; 8],
        comm: [0; 16],
        spec_ssb: 0,
        trace_mark: 0,
        thread: false,
        kthread: false,
        dirtied: None,
        dirtied_look: 0,
        fallible: 0,
        clear_tid: 0,
        robust_list: 0,
        rseq: crate::rseq::Rseq::NONE,
        sud: crate::sud::Sud::NONE,
        audit: None,
        set_child_tid: 0,
        vfork_parent: 0,
        vfork_child: false,
        exec_takeover: None,
        prefork: None,
        no_restart: false,
        stopped: false,
        stop_report: 0,
        cont_report: false,
        ptracer: 0,
        pt_seized: false,
        pt_opts: 0,
        pt_syscall: false,
        pt_interrupt: false,
        pt_status: 0,
        pt_reported: false,
        pt_info: None,
        pt_tf: core::ptr::null_mut(),
        pt_resume: None,
        pt_msg: 0,
        pt_event: None,
        pt_listen: false,
        pt_retrap: false,
        pt_sysemu: false,
        pt_step: false,
        pt_forced: false,
        hwdbg: None,
        execed: false,
        utime: 0,
        cpu_ns: 0,
        ran_at: 0,
        cpu_dead_ns: 0,
        sys_ns: 0,
        kern_at: 0,
        sys_dead_ns: 0,
        child_cpu_ns: 0,
        child_sys_ns: 0,
        start: 0,
        pid_ns: None,
        pid_view: None,
        vpid: 0,
        vpids: Vec::new(),
        se: sched::Ent::new(sched::ROOT, 1024),
        charged_at: 0,
        auto: None,
        nrun: 0,
        slept_at: 0,
        io_sleep: 0,
        nointr: false,
        psi_on: 0,
        psi_io: false,
        psi_mem: 0,
        psi: None,
        zapping: false,
        killable: false,
        flush_sleep: 0,
        noio: 0,
        awake: 0,
        io_want: None,
        fast_want: None,
        dontcache: 0,
        read_hint: crate::vfs::FaultRa::NONE,
        woken_ns: 0,
        yielded: false,
        cutime: 0,
        chan: 0,
        last_sys: (0, 0, 0),
        why: crate::why::NONE,
        last_fault: (0, 0, 0),
        last_esr: 0,
        last_lr: 0,
        last_regs: [0; 3],
        last_sp: 0,
        wake_ns: 0,
        wake_hr: Hr::new(),
        wake_due: None,
        recv_deadline: 0,
        call_at: 0,
        restart_at: 0,
        resume_at: 0,
        wq: Link::NONE,
        ph: Link::NONE,
        tg: Link::NONE,
        pg: Link::NONE,
        cg: Link::NONE,
        pid_in: false,
        tracer: false,
        kids: (NONE, NONE),
        sib: Sib::NONE,
        poll_keys: None,
        context: Context::ZERO,
        tls: crate::arch::Tls::ZERO,
        fp: FpState::ZERO,
    };

    // [lockless]
    pub fn mm(&self) -> &mut Mm {
        self.mm.as_ref().expect("proc without mm").get()
    }

    // [lockless]
    pub fn pt(&self) -> &mut PageTable {
        &mut self.mm().pt
    }

    /// スレッドグループが終わりかけ (SIGKILL で殺された、exit_group した: Linux の task_will_free_mem の
    /// SIGNAL_GROUP_EXIT)
    pub fn group_exiting(&self) -> bool {
        self.killed || find(self.tgid).is_some_and(|l| l.killed || l.group_exit.is_some())
    }

    /// スレッドグループの代表 (スレッドでない) か
    // [lockless]
    pub fn is_leader(&self) -> bool {
        !self.thread && self.pid == self.tgid
    }

    pub fn files(&self) -> &mut Files {
        self.files.as_ref().expect("proc without files").get()
    }

    /// futex の channel を作るための、アドレス空間ごとの値
    // [lockless]
    pub fn mm_id(&self) -> usize {
        self.mm.as_ref().map_or(0, |m| m.id())
    }

    /// 表の番号 (0..NPROC)
    pub fn slot(&self) -> usize {
        self.idx as usize
    }

    /// 使った時間 ÷ 重み (ns)
    pub fn vruntime(&self) -> u64 {
        self.se.vruntime()
    }

    /// カーネルのスタックの番地は、表の番号で決まる (kstack.rs)
    fn kstack_top(&self) -> usize {
        crate::memlayout::KSTACK_VA + self.slot() * crate::memlayout::KSTACK_STRIDE + KSTACK_SIZE
    }

    pub fn tf_ref(&self) -> &TrapFrame {
        unsafe { &*((self.kstack_top() - size_of::<TrapFrame>()) as *const TrapFrame) }
    }

    /// 1 命令ずつをやめる (CONT、DETACH、tracer の終わり: Linux の user_disable_single_step)
    pub fn stop_step(&mut self) {
        crate::arch::regs::step_off(self);
        self.pt_step = false;
    }

    /// comm (15 バイトまで)
    pub fn set_comm(&mut self, name: &[u8]) {
        let n = name.iter().position(|&c| c == 0).unwrap_or(name.len()).min(15);
        self.comm = [0; 16];
        self.comm[..n].copy_from_slice(&name[..n]);
        crate::debug::trace_name(self.pid, &self.comm);
        // 代表の名前が変わったかもしれない: trace の絞りの覚えを古くする
        crate::debug::trace_names_changed();
    }

    pub fn comm(&self) -> &str {
        let n = self.comm.iter().position(|&c| c == 0).unwrap_or(16);
        core::str::from_utf8(&self.comm[..n]).unwrap_or("?")
    }

    /// EL0 から入ってきたときの TrapFrame はいつもカーネルスタックの天辺にある
    pub fn tf(&mut self) -> &mut TrapFrame {
        unsafe { &mut *((self.kstack_top() - size_of::<TrapFrame>()) as *mut TrapFrame) }
    }

    /// exec のあとの personality: arm64 の SET_PERSONALITY は READ_IMPLIES_EXEC を外す。権利の上がる exec (clear。Linux の
    /// bprm->per_clear) なら PER_CLEAR_ON_SETID も
    pub fn exec_personality(&self, clear: bool) -> u32 {
        const READ_IMPLIES_EXEC: u32 = 0x040_0000;
        const PER_CLEAR_ON_SETID: u32 = READ_IMPLIES_EXEC | 0x004_0000 | 0x020_0000 | 0x010_0000;
        self.personality & !if clear { PER_CLEAR_ON_SETID } else { READ_IMPLIES_EXEC }
    }

    fn load_image(&mut self, img: Image) {
        self.execed = true;
        self.personality = self.exec_personality(img.per_clear);
        // exec で受けつぐ印 (PR_SET_THP_DISABLE と coredump_filter) は、呼ぶ側が前のアドレス空間から写す (exec はここへ来る
        // 前に前のものを外している)
        self.mm = Some(Mm::shared(Mm { walked: 0, id: mm_id(), pt: img.pagetable, heap_start: img.brk, brk: img.brk, start_stack: img.sp, vdso: img.vdso, mmap_next: img.mmap, exe: img.exe, exe_id: img.exe_id, args: img.args, dumpable: 1, user_ns: if img.nondump { crate::ns::INIT_USER } else { self.cred.ns.user_id() }, auxv: img.auxv, thp_disable: 0, mdwe: 0, def_lock: 0, membarrier: AtomicU32::new(0), cids: 0, peak_vm: 0, coredump_filter: COREDUMP_FILTER_DEFAULT, files: img.held }));
        self.tf().start_user(img.entry as u64, img.sp as u64);
        // PR_SPEC_DISABLE_NOEXEC は exec で外れる。PSTATE.SSBS は印から
        crate::cpuvuln::exec(&mut self.spec_ssb);
        let ssb = self.spec_ssb;
        crate::cpuvuln::task_spsr(self.tf(), ssb);
    }

    /// 同じスレッドグループの他の Proc (リーダーも)
    /// cred の seccomp と sandbox を書いたあと (大きなロックの中で): cred_work をそれに合わせる
    pub fn sync_cred_work(&self) {
        // 表は印より先に (印を見た人は、新しい表を見る)
        if let Some(s) = &self.cred.seccomp {
            for (a, v) in self.seccomp_allow.iter().zip(crate::security::seccomp_allow(s)) {
                a.store(v, core::sync::atomic::Ordering::Relaxed);
            }
        }
        let w = if self.cred.seccomp.is_some() { CRED_SECCOMP } else { 0 } | if self.cred.sandbox.is_some() { CRED_SANDBOX } else { 0 } | if self.ptracer != 0 { CRED_PTRACE } else { 0 } | if self.sud.on { CRED_SUD } else { 0 };
        self.cred_work.store(w, core::sync::atomic::Ordering::Release);
    }

    /// cred_work の印 (大きなロックなしの道から)
    #[inline]
    // [lockless]
    pub fn has_cred_work(&self, bit: u8) -> bool {
        self.cred_work.load(core::sync::atomic::Ordering::Acquire) & bit != 0
    }

    /// システムコール nr (呼んだままの番号) は、seccomp のフィルタを動かさなくても通るか: フィルタがないか、引数によらず
    /// いつも許すもの (大きなロックなしの道からも)
    #[inline]
    // [lockless]
    pub fn seccomp_allows(&self, nr: u64) -> bool {
        !self.has_cred_work(CRED_SECCOMP) || self.seccomp_allow.get(nr as usize / 64).is_some_and(|w| w.load(core::sync::atomic::Ordering::Relaxed) >> (nr % 64) & 1 != 0)
    }

    /// アドレス空間を、さわるあいだ持つ (カーネルのスレッドと終わったものは None。Linux の get_task_mm)。ほかのプロセスの
    /// メモリを読み書きするときに: フォルトで眠るあいだにそのプロセスが終わったり exec したりしても、ページ表が残る
    pub fn mm_get(&self) -> Option<Shared<Mm>> {
        self.mm.clone().filter(|_| !self.kthread)
    }

    /// このプロセスのメモリを読む (Linux の access_process_vm: /proc/PID/mem と同じ道)。読めたバイト数
    pub fn read_mem(&self, addr: usize, buf: &mut [u8]) -> usize {
        let Some(mm) = self.mm_get() else { return 0 };
        let pt = &mut mm.get().pt;
        let _h = pt.hold();
        pt.read_remote(addr, buf)
    }

    pub fn siblings(&self) -> impl Iterator<Item = &'static mut Proc> {
        let pid = self.pid;
        group(self.tgid).filter(move |p| p.pid != pid)
    }
}

/// プロセスとスレッドの表 (procs())。番号ごとの Proc は、はじめて使うときにヒープから取り (slot_mem)、返さない: スロットが空いて
/// いても (Unused)、番号から引いたものを見てよい。前は Proc の配列を bss に置いていて、上限を大きくできなかった
static PROCS: [AtomicPtr<Proc>; NPROC] = [const { AtomicPtr::new(core::ptr::null_mut()) }; NPROC];

/// 表の入口 (中身はない。procs()[i] が PROCS の i 番の Proc)
pub struct Procs;

impl Procs {
    /// i 番の Proc。番号は、大きなロックを持って (か、自分の CPU がスケジューラで) 受けとったものなので、Relaxed でよい
    #[inline]
    // [lockless]
    fn at(i: usize) -> *mut Proc {
        let p = PROCS[i].load(core::sync::atomic::Ordering::Relaxed);
        assert!(!p.is_null(), "proc: slot {} was never used", i);
        p
    }
}

impl core::ops::Index<usize> for Procs {
    type Output = Proc;
    #[inline]
    // [lockless]
    fn index(&self, i: usize) -> &Proc {
        unsafe { &*Procs::at(i) }
    }
}

impl core::ops::IndexMut<usize> for Procs {
    #[inline]
    fn index_mut(&mut self, i: usize) -> &mut Proc {
        unsafe { &mut *Procs::at(i) }
    }
}

/// i 番の Proc のメモリを (まだなければ) 用意する。取れなければ false
fn slot_mem(i: usize) -> bool {
    if !PROCS[i].load(core::sync::atomic::Ordering::Relaxed).is_null() {
        return true;
    }
    // ヒープは 16 バイトにしかそろわない (x86_64 の FpState は 64) ので、その分を足して取る
    const A: usize = align_of::<Proc>();
    let Ok(l) = core::alloc::Layout::from_size_align(size_of::<Proc>() + A, 16) else { return false };
    let raw = {
        let _f = crate::heap::fallible();
        unsafe { alloc::alloc::alloc(l) }
    };
    if raw.is_null() {
        return false;
    }
    let p = (raw as usize).next_multiple_of(A) as *mut Proc;
    unsafe {
        p.write(Proc::UNUSED);
        (*p).idx = i as u16;
        (*p).off = (p as usize - raw as usize) as u8;
    }
    PROCS[i].store(p, core::sync::atomic::Ordering::Release);
    true
}

/// CPU ごと: いま走らせている Proc の添字と、スケジューラの文脈
static CURRENT: PerCpu<Option<usize>> = PerCpu::new([None; crate::smp::MAXCPU]);
static SCHEDULER: PerCpu<Context> = PerCpu::new([Context::ZERO; crate::smp::MAXCPU]);

// [lockless]
pub fn cur() -> Option<usize> {
    *CURRENT.get()
}

/// いまのスレッドの表の番号 (0..NPROC。起動のときやアイドルなら None。prof.rs がスレッドごとに数えるのに)
// [lockless]
pub fn cur_index() -> Option<usize> {
    cur()
}

/// いまのスレッドの番号 (起動のときやアイドルなら 0。割り込みの中からも呼べる: trace.rs)
pub fn current_pid_or_zero() -> u32 {
    cur().map_or(0, |i| procs()[i].pid)
}

/// いまのプロセスの番号 (tgid。起動のときやアイドルなら 0: fail.rs)
pub fn current_tgid_or_zero() -> u32 {
    cur().map_or(0, |i| procs()[i].tgid)
}

/// いまのプロセス (代表スレッド) の名前が prefix で始まるか (起動のときやアイドルなら false: fail.rs)
pub fn current_comm_starts_with(prefix: &[u8]) -> bool {
    cur().is_some_and(|i| {
        let p = &procs()[i];
        let leader = if p.thread { find_leader(p.tgid) } else { None };
        leader.map_or(&p.comm[..], |l| &l.comm[..]).starts_with(prefix)
    })
}

/// いまのスレッドは、取れなくても耐える区間 (heap::fallible) の中か (起動のときやアイドルなら、耐えない)
pub fn in_fallible() -> bool {
    cur().is_some_and(|i| procs()[i].fallible > 0)
}

// [lockless]
pub fn fallible_enter() {
    if let Some(i) = cur() {
        procs()[i].fallible += 1;
    }
}

pub fn fallible_leave() {
    if let Some(i) = cur() {
        let p = &mut procs()[i];
        p.fallible = p.fallible.saturating_sub(1);
    }
}

/// 生きているプロセスとスレッドの fd の表をみな (分けているものは何度も。file の棚を捨てるときに)
pub fn each_files(mut f: impl FnMut(&mut Files)) {
    for p in live() {
        if p.state != State::Unused
            && let Some(files) = &p.files
        {
            f(files.get());
        }
    }
}

/// 生きているプロセス (代表スレッド) をみな (Vec を使わない: oom.rs は取れないときに呼ばれる)
/// 見て回る人 walk (mm_id の番号) が、分けて持たれているもの (fd の表、アドレス空間) を見るのは、はじめてか。前は、見たものを Vec に
/// ためて、はじめから探していた (4000 プロセスで umount が 5 ms)
fn first_seen(walked: &mut u64, walk: u64) -> bool {
    core::mem::replace(walked, walk) != walk
}

/// 生きているプロセスの開いたもの (O_PATH も)、cwd、根のところを、みな f に。/dev/null などの装置と bind したソケットはパスを持たない
/// (名前つきのパイプ (FIFO) は持つ: node)
pub fn each_spot(f: &mut dyn FnMut(&Spot)) {
    let walk = mm_id();
    for p in live() {
        if p.state == State::Zombie {
            continue;
        }
        if let Some(files) = &p.files
            && first_seen(&mut files.get().walked, walk)
        {
            let t = files.get();
            // 大きなロックなしの close (file::fast_close_shared) が表を変えている途中でないように
            let _w = t.gate.write();
            // 分けていない表の持ち主は、門を通らずに棚のロックの中で置く・外す (file::fast_open、fast_close)
            let _s = t.shelf.hold();
            f(&t.cwd);
            f(&t.root);
            for fd in t.fds.iter().flatten() {
                if let Ok(of) = fd.file.try_borrow()
                    && let Some((_, spot)) = of.node()
                {
                    f(spot);
                }
            }
        }
    }
}

/// ディレクトリ id を、だれかが cwd か根にしているか (hash が同じほかのものなら、していなくても true)
pub fn seated(id: (usize, u64)) -> bool {
    CHAIRS[Chair::slot(crate::vfs::ino_key(id)) as usize].load(core::sync::atomic::Ordering::Relaxed) != 0
}

/// どのプロセスの cwd と根も、seat の言うところへ (変わらなければ None: Linux の chroot_fs_refs)。seat には、見る人のマウントの namespace と、
/// いまのところを。変わるものがあるときだけ、ほかの CPU を止めて書きかえる: 大きなロックなしの道は、分けていない表の cwd を、門を通らずに読む
pub fn reseat(seat: &dyn Fn(u64, &Spot) -> Option<Spot>) {
    // もう使わない inode は、止めているあいだに捨てない (捨てると眠るかもしれない)
    let mut old = Vec::new();
    let mut go = |apply: bool| {
        let (walk, mut hit) = (mm_id(), false);
        for p in live() {
            let Some(files) = p.files.as_ref().filter(|_| p.state != State::Zombie) else { continue };
            let f = files.get();
            if !first_seen(&mut f.walked, walk) {
                continue;
            }
            let _w = f.gate.write();
            for (s, ino) in [(&mut f.cwd, &mut f.cwd_ino), (&mut f.root, &mut f.root_ino)] {
                let Some(n) = seat(p.cred.ns.mnt_id(), &s.now()) else { continue };
                hit = true;
                if apply {
                    // ほかのマウントへ行ったら、そこにあるものも変わった (inode は引きなおす)
                    if n.mnt() != s.mnt() {
                        old.extend(ino.take());
                    }
                    *s = Chair::new(n);
                    f.cwd_seen.set(0);
                } else {
                    return true;
                }
            }
        }
        hit
    };
    if go(false) {
        crate::membarrier::stopped(|| go(true));
    }
}

/// みなの覚えている名前 (cwd、根、開いたもの、写したもの、動かしているプログラム、送っている途中のもの) を、いまのものに (vfs::settle_names)。
/// すこしずつ、ゆずりながら。使っている途中 (借りている) で直せないものがあれば false
pub fn settle_names() -> bool {
    /// 1 度に見る数
    const SOME: usize = 256;
    let (walk, mut all) = (mm_id(), true);
    // 変わるものがあるときだけ、ほかの CPU を止めて
    let mut each = |f: &mut dyn FnMut(bool) -> (bool, bool)| {
        if f(false).0 {
            all &= crate::membarrier::stopped(|| f(true)).1;
        }
        give_way();
    };
    for i in live_slots() {
        // ゆずるあいだに終わったり、ほかのプロセスになったりするので、そのたびに見る。あとからできたものの名前は、新しい
        let mut from = 0;
        while let Some(f) = live_at(i).and_then(|p| p.files.as_ref()).map(|f| f.get())
            && (from == 0 && first_seen(&mut f.walked, walk) || from != 0 && from < f.fds.len())
        {
            each(&mut |apply| f.settle(from, SOME, apply));
            from += SOME;
        }
        let mut from = 0;
        while let Some(m) = live_at(i).and_then(|p| p.mm.as_ref()).map(|m| m.get())
            && (from != 0 || first_seen(&mut m.walked, walk))
        {
            let mut next = None;
            each(&mut |apply| {
                let mut r = (false, true);
                if from == 0 {
                    if m.exe.stale() {
                        r.0 = true;
                        if apply {
                            m.exe = Rc::new(m.exe.now().into_owned());
                        }
                    }
                    m.files.iter().for_each(|f| crate::file::settle(f, apply, &mut r));
                }
                next = m.pt.settle(from, SOME, apply, &mut r);
                r
            });
            let Some(n) = next else { break };
            from = n;
        }
    }
    let mut kept = Vec::new();
    crate::file::each_kept(&mut |f| kept.push(f.clone()));
    for some in kept.chunks(SOME) {
        each(&mut |apply| {
            let mut r = (false, true);
            some.iter().for_each(|f| crate::file::settle(f, apply, &mut r));
            r
        });
    }
    all
}

/// 生きているプロセスの fd の表にある開いたファイルをみな f に (表ごとに 1 度。listns が nsfs の口を数える)。借りられない
/// もの (いま使っている途中) はとばす。f は門と棚のロックの中で動く (get_other と同じ): fd の表にはさわらない
pub fn each_open_file(mut f: impl FnMut(&crate::file::OpenFile)) {
    any_open_file(|of| {
        f(of);
        false
    });
}

/// 開いているもののどれかが f か (見つけたら、そこでやめる)
pub fn any_open_file(mut f: impl FnMut(&crate::file::OpenFile) -> bool) -> bool {
    let walk = mm_id();
    for p in live() {
        if p.state == State::Zombie {
            continue;
        }
        if let Some(files) = &p.files
            && first_seen(&mut files.get().walked, walk)
        {
            let t = files.get();
            // each_spot と同じ
            let _w = t.gate.write();
            let _s = t.shelf.hold();
            if t.fds.iter().flatten().any(|fd| fd.file.try_borrow().is_ok_and(|of| f(&of))) {
                return true;
            }
        }
    }
    false
}

/// 生きているプロセスの写し (mmap) をみな f に (アドレス空間ごとに 1 度)
pub fn each_vma(mut f: impl FnMut(&crate::vm::Vma)) {
    each_pagetable_of(
        |p| p.state != State::Zombie,
        |pt| {
            // ロックなしの mmap / munmap が領域の木を変えている途中でないように hold で止める
            let _h = pt.hold();
            pt.vmas_iter().for_each(|(_, v)| f(v));
        },
    );
}

pub fn each_leader(mut f: impl FnMut(&mut Proc)) {
    for p in live() {
        if p.state != State::Unused && p.state != State::Zombie && !p.thread {
            f(p);
        }
    }
}

fn set_cur(v: Option<usize>) {
    *CURRENT.get() = v;
}

fn sched_ctx() -> *mut Context {
    SCHEDULER.ptr()
}
static NEXT_PID: Bkl<u32> = Bkl::new(1);

/// 表は大きなロックが守る。ロックなしで触ってよいのは、いまのスレッドの Proc (current()) のうち、そのスレッドの
/// ほかにはロックを持っても変えないところ (fd の表を持つ Rc、アドレス空間、資格情報を読むなど: syscall::fast)。
/// Proc ごとに守り手がちがうので Bkl にはしない (Bkl にすると、速い道の current() がみな unlocked に出る)
// [lockless]
pub fn procs() -> &'static mut Procs {
    // SAFETY: Procs は大きさが 0 (読み書きするものはない)
    unsafe { core::ptr::NonNull::dangling().as_mut() }
}

// 使っているかもしれないスロットの印 (1 ビットが 1 つ)。見て回るところ (起こす、選ぶ、探す) が NPROC ぜんぶを
// 見ないように。alloc_proc でつけ、free_slot で消す (つけたまま Unused のものは、見るときに state でとばす)
struct Live {
    bits: [u64; kstack::WORDS],
    /// 印の数と、そのうちのプロセス (代表のスレッド。ゾンビも) の数
    n: usize,
    leaders: usize,
    /// 印のある語は、みなこれより前 (NPROC を大きくしても、見て回る語は使っている分だけ)
    top: usize,
}
static LIVE: Bkl<Live> = Bkl::new(Live { bits: [0; kstack::WORDS], n: 0, leaders: 0, top: 0 });

fn slot_of(p: &Proc) -> usize {
    p.slot()
}

/// fork の前半 (syscall::fast の prefork) を、その例外の中で clone が使わなかった (clone が早くにしくじった、わざと
/// しくじらせた): 捨てる (trap.rs。次の fork が古い写しを使わないように)
#[inline]
pub fn drop_prefork() {
    if let Some(i) = cur() {
        let p = &mut procs()[i];
        if p.prefork.is_some() {
            p.prefork = None;
        }
    }
}

/// カーネルのスタックを memory の入れものから外す (Linux の exit_task_stack_account: 終わるとき。片づけるときにも残って
/// いれば)
fn uncharge_kstack(p: &mut Proc) {
    crate::memcg::uncharge_stack(core::mem::take(&mut p.kstack_memcg), KSTACK_PAGES);
}

/// いま使っているカーネルのスタックのバイト (根の memory.stat の kernel_stack: カーネルのスレッドもふくみ、終わったもの
/// (ゾンビ) はふくまない。Linux の exit_task_stack_account と同じ)
pub fn kstack_used() -> usize {
    live().filter(|p| !matches!(p.state, State::Unused | State::Zombie)).count() * KSTACK_SIZE
}

/// スロットを空ける
fn free_slot(p: &mut Proc) {
    uncharge_kstack(p);
    set_stopped(p, false);
    // seccomp の listener に、フィルタを使う人が減ったことを (使う人がいなくなれば POLLHUP)
    crate::security::seccomp_filter_release(&p.cred);
    // pidfd があれば、終わったときの status といた cgroup を (PIDFD_GET_INFO の PIDFD_INFO_EXIT と CGROUPID)
    crate::pidfd::reaped(p.pid, p.xstatus, p.cgroup);
    crate::ns::reaped(p);
    // 片づけたプロセスの走った時間は、いた cgroup のもの (cpu.stat。スレッドの分は代表の dead に入っている)
    if !p.thread && !p.kthread {
        cgroup_charge(p);
    }
    let i = slot_of(p);
    kid_unlink(i);
    // 子はふつう終わるときに init にわたしている (そのあとに、残っていたスレッドが fork したものも)
    reparent_kids(i);
    wq_leave(i);
    sched::forget(i);
    rt::forget(i);
    unlink(i, |p| &mut p.ph);
    unlink(i, |p| &mut p.tg);
    unlink(i, |p| &mut p.pg);
    unlink(i, |p| &mut p.cg);
    p.state = State::Unused;
    crate::psi::settle(p, crate::timer::uptime_ns());
    p.psi = None;
    recount(p);
    let l = LIVE.get();
    l.bits[i / 64] &= !(1u64 << (i % 64));
    l.n -= 1;
    l.leaders -= !p.thread as usize;
    while l.top > 0 && l.bits[l.top - 1] == 0 {
        l.top -= 1;
    }
    let off = p.off;
    *p = Proc::UNUSED;
    (p.idx, p.off) = (i as u16, off);
    p.hand(false);
    kstack::trim(&l.bits, l.n);
}

struct Bits {
    base: usize,
    bits: u64,
}

impl Iterator for Bits {
    type Item = usize;
    fn next(&mut self) -> Option<usize> {
        if self.bits == 0 {
            return None;
        }
        let b = self.bits.trailing_zeros() as usize;
        self.bits &= self.bits - 1;
        Some(self.base + b)
    }
}

/// 印のついたスロットの番号を順に
fn live_slots() -> impl Iterator<Item = usize> {
    (0..LIVE.get().top).flat_map(|w| Bits { base: w * 64, bits: LIVE.get().bits[w] })
}

/// スロット i のプロセス (空なら None): 見て回るとちゅうでゆずるもの
fn live_at(i: usize) -> Option<&'static mut Proc> {
    (LIVE.get().bits[i / 64] >> (i % 64) & 1 != 0).then(|| &mut procs()[i]).filter(|p| !matches!(p.state, State::Unused | State::Zombie))
}

// ---- 眠りの待ち行列 ----
// Linux の wait queue のように、眠っているものだけを並べておく。前は起こすたびに、生きている Proc をみな見ていた
// (スレッドの多い Firefox で wakeup が 1 回 50 µs、タイマの割り込みのたびにも)。眠るときに自分を入れ (wq_enter)、
// 起きて走りだしたとき (sched から戻ったところ) に自分で出る (wq_leave)。起こす側は出さない (起こし方がいくつも
// ある: wakeup、シグナル、期限、kill)。なので並びには、起こされてまだ走っていないものもいる (state を見てとばす)

const NONE: u16 = u16::MAX;

/// 並びのつなぎ (Proc の添字。NONE で終わり)。head は入っている並び (HEADS の番号。NONE なら入っていない)
#[derive(Clone, Copy)]
struct Link {
    head: u16,
    next: u16,
    prev: u16,
}

impl Link {
    const NONE: Link = Link { head: NONE, next: NONE, prev: NONE };
}

/// chan のハッシュごとの、そこで眠っているものの並び (Proc::wq でつなぐ)。そのあとの PIDS から NPIDS こは pid の
/// ハッシュごとの並び (Proc::ph でつなぐ。by_pid が見る: 前は、番号からさがすたびに、生きている Proc をみな見ていた)
const NWQ: usize = 1024;
const PIDS: usize = NWQ;
const NPIDS: usize = 1024;
/// そのあとは、tgid のハッシュごとの、スレッドの並び (Proc::tg。Linux の signal_struct の thread_head) と、pgid のハッシュごとの、代表の並び
/// (Proc::pg。Linux の struct pid の tasks[PIDTYPE_PGID])。前は、シグナルを送る、子が終わる、getrusage のたびに、生きている Proc を
/// みな見ていた
const GROUPS: usize = PIDS + NPIDS;
const PGRPS: usize = GROUPS + NPIDS;
/// さいごは、cgroup の番号のハッシュごとの、そこにいるスレッドの並び (Proc::cg。Linux の css_set の tasks)
const CGROUPS: usize = PGRPS + NPIDS;
const NHEADS: usize = CGROUPS + NPIDS;
/// (はじめ, おわり)
static HEADS: Bkl<[(u16, u16); NHEADS]> = Bkl::new([(NONE, NONE); NHEADS]);

fn wq_of(chan: usize) -> usize {
    ((chan as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 54) as usize
}

/// i を head の並びのはじめに
fn link(i: usize, head: usize, l: fn(&mut Proc) -> &mut Link) {
    let h = &mut HEADS.get()[head];
    *l(&mut procs()[i]) = Link { head: head as u16, next: h.0, prev: NONE };
    match h.0 {
        NONE => h.1 = i as u16,
        n => l(&mut procs()[n as usize]).prev = i as u16,
    }
    h.0 = i as u16;
}

/// i を head の並びのおわりに
fn link_last(i: usize, head: usize, l: fn(&mut Proc) -> &mut Link) {
    let h = &mut HEADS.get()[head];
    *l(&mut procs()[i]) = Link { head: head as u16, next: NONE, prev: h.1 };
    match h.1 {
        NONE => h.0 = i as u16,
        n => l(&mut procs()[n as usize]).next = i as u16,
    }
    h.1 = i as u16;
}

fn unlink(i: usize, l: fn(&mut Proc) -> &mut Link) {
    let me = core::mem::replace(l(&mut procs()[i]), Link::NONE);
    if me.head == NONE {
        return;
    }
    let h = &mut HEADS.get()[me.head as usize];
    match me.prev {
        NONE => h.0 = me.next,
        n => l(&mut procs()[n as usize]).next = me.next,
    }
    match me.next {
        NONE => h.1 = me.prev,
        n => l(&mut procs()[n as usize]).prev = me.prev,
    }
}

/// head の並びのもの (Unused でないもの) を順に。見ているあいだに、並びから外さないこと
fn chain(head: usize, l: fn(&mut Proc) -> &mut Link) -> impl Iterator<Item = &'static mut Proc> {
    let mut i = HEADS.get()[head].0;
    core::iter::from_fn(move || {
        let at = i;
        (at != NONE).then(|| {
            i = l(&mut procs()[at as usize]).next;
            &mut procs()[at as usize]
        })
    })
    .filter(|p| p.state != State::Unused)
}

/// スレッドグループ tgid のみな (代表も、ゾンビも。古い順)
pub fn group(tgid: u32) -> impl Iterator<Item = &'static mut Proc> {
    chain(GROUPS + tgid as usize % NPIDS, |p| &mut p.tg).filter(move |p| p.tgid == tgid)
}

/// プロセスグループ pgid の代表のスレッドみな (ゾンビも。グループに入った順)
fn pgrp(pgid: u32) -> impl Iterator<Item = &'static mut Proc> {
    chain(PGRPS + pgid as usize % NPIDS, |p| &mut p.pg).filter(move |p| p.pgid == pgid)
}

/// プロセスグループ pgid のスレッドみな (ゾンビはのぞく)
pub fn pgrp_threads(pgid: u32) -> impl Iterator<Item = &'static mut Proc> {
    pgrp(pgid).flat_map(|l| group(l.tgid)).filter(|p| p.state != State::Zombie)
}

/// cgroup id そのものにいるもの (子孫のものはふくまない。カーネルのスレッドも、ゾンビも。入った順)
pub fn in_cgroup(id: u64) -> impl Iterator<Item = &'static mut Proc> {
    chain(CGROUPS + id as usize % NPIDS, |p| &mut p.cg).filter(move |p| p.cgroup == id)
}

/// cgroup そのものにいるタスクの数 (pids_counted。いなければ、ここにもない)
static CG_PIDS: Bkl<alloc::collections::BTreeMap<u64, i64>> = Bkl::new(alloc::collections::BTreeMap::new());

/// cgroup id そのものにいるタスクの数 (子孫のものはふくまない)
pub fn cgroup_pids(id: u64) -> i64 {
    CG_PIDS.get().get(&id).copied().unwrap_or(0)
}

/// p が pids に数えるものになった・ならなくなった (state、thread、autoreap が変わったあと)
fn recount(p: &mut Proc) {
    let on = pids_counted(p);
    if core::mem::replace(&mut p.pid_in, on) != on {
        pid_add(p.cgroup, if on { 1 } else { -1 });
    }
}

fn pid_add(cg: u64, n: i64) {
    let m = CG_PIDS.get();
    let v = m.entry(cg).or_insert(0);
    *v += n;
    if *v == 0 {
        m.remove(&cg);
    }
}

impl Proc {
    /// いま走っている自分の fd の表を、写して自分だけのものにする (Linux の unshare_fd と unshare_files)。大きなロックの持ち主がどの表を使うか
    /// (set_user_files) もいっしょに: 言わないと、このあとこの表を分けあうスレッドの、大きなロックなしの close (file::fast_close_shared) が、
    /// 自分が読んでいる fd を外せる
    pub fn own_files(&mut self) -> Result<(), i64> {
        let f = Shared::new(self.files().copy(false)?);
        crate::smp::set_user_files(f.id());
        self.files = Some(f);
        Ok(())
    }

    /// cgroup id に入る
    pub fn join_cgroup(&mut self, id: u64) {
        let i = slot_of(self);
        unlink(i, |p| &mut p.cg);
        if self.pid_in {
            pid_add(self.cgroup, -1);
            pid_add(id, 1);
        }
        self.cgroup = id;
        crate::psi::join(self, id);
        link_last(i, CGROUPS + id as usize % NPIDS, |p| &mut p.cg);
    }

    /// スレッドグループ tgid の人になる (代表なら tgid は自分の番号)
    fn join_group(&mut self, tgid: u32) {
        let i = slot_of(self);
        unlink(i, |p| &mut p.tg);
        self.tgid = tgid;
        link_last(i, GROUPS + tgid as usize % NPIDS, |p| &mut p.tg);
    }

    /// プロセスグループ pgid に入る
    pub fn join_pgrp(&mut self, pgid: u32) {
        let i = slot_of(self);
        unlink(i, |p| &mut p.pg);
        self.pgid = pgid;
        if !self.thread {
            link_last(i, PGRPS + pgid as usize % NPIDS, |p| &mut p.pg);
        }
    }
}

/// 番号 pid のスレッド (ゾンビも。番号は使いまわさないので 1 つだけ)
fn by_pid(pid: u32) -> Option<&'static mut Proc> {
    let mut i = HEADS.get()[PIDS + pid as usize % NPIDS].0;
    while i != NONE {
        let p = &mut procs()[i as usize];
        if p.pid == pid && p.state != State::Unused {
            return Some(p);
        }
        i = p.ph.next;
    }
    None
}

// ---- 子の並び ----
// 親 (代表スレッド) ごとの、fork した子の並び (Linux の children と sibling)。古い子から (wait4 は Linux と同じく古い
// 子から見る)。clone でつなぎ、free_slot で外し、親が終わるときは init の並びの末尾へ同じ順でうつす

/// 子の並びのつなぎ: parent は親のスロット、prev / next は兄弟のスロット (NONE で終わり)
#[derive(Clone, Copy)]
struct Sib {
    parent: u16,
    prev: u16,
    next: u16,
}

impl Sib {
    const NONE: Sib = Sib { parent: NONE, prev: NONE, next: NONE };
}

/// child を parent (代表スレッドのスロット) の子の並びの末尾に
fn kid_link(parent: usize, child: usize) {
    let ps = procs();
    let tail = ps[parent].kids.1;
    ps[child].sib = Sib { parent: parent as u16, prev: tail, next: NONE };
    if tail != NONE {
        ps[tail as usize].sib.next = child as u16;
    } else {
        ps[parent].kids.0 = child as u16;
    }
    ps[parent].kids.1 = child as u16;
}

/// child を親の子の並びから外す (入っていなければ何もしない)
fn kid_unlink(child: usize) {
    let ps = procs();
    let s = ps[child].sib;
    if s.parent == NONE {
        return;
    }
    let parent = s.parent as usize;
    if s.prev != NONE {
        ps[s.prev as usize].sib.next = s.next;
    } else {
        ps[parent].kids.0 = s.next;
    }
    if s.next != NONE {
        ps[s.next as usize].sib.prev = s.prev;
    } else {
        ps[parent].kids.1 = s.prev;
    }
    ps[child].sib = Sib::NONE;
}

/// p の子をひきとる人 (Linux の find_new_reaper): 同じ PID の namespace の中で、いちばん近い CHILD_SUBREAPER の先祖 (生きている
/// もの)、なければその namespace の 1 番 (はじめからあるところなら init)
fn new_reaper(p: &Proc) -> u32 {
    let mut a = p.ppid;
    for _ in 0..NPROC {
        if a <= 1 {
            break;
        }
        // 外の namespace へは出ない (外から setns で入った人の子だけが、外に親を持つ)
        let Some(l) = find_leader(a).filter(|l| crate::ns::same_pid_ns(&l.pid_ns, &p.pid_ns)) else { break };
        if l.child_subreaper && l.group_exit.is_none() && !l.killed {
            return l.tgid;
        }
        a = l.ppid;
    }
    // 1 番そのものの子は、終わるときに片づけた (zap_pid_ns)
    p.pid_ns.as_ref().map(|v| v.init()).filter(|&i| i != p.tgid).unwrap_or(1)
}

/// me (スロット) の子をみな、いちばん近い CHILD_SUBREAPER の先祖 (生きているもの)、なければ init にわたす (Linux の
/// forget_original_parent と find_new_reaper): その子の並びの末尾へ同じ順で。子のスレッドの ppid も (getppid。Linux は
/// 子のスレッドみなの real_parent を変える)。PDEATHSIG をつけている子のスレッドには、そのプロセスにシグナルを (Linux と
/// 同じく SI_USER、送り手は終わるプロセス)。子は親の代表スレッドのものなので、親のプロセスが終わったときだけ送る:
/// aios がえらんだちがい (pdeathsig-thread)。Linux は子を作った親のスレッドが終わると送る (PR_SET_PDEATHSIG(2const))。終わっている (ゾンビの) 子は、ひきとる人に SIGCHLD を送って、wait で眠って
/// いれば起こす (ゾンビがいなければ起こさない)
fn reparent_kids(me: usize) {
    let ps = procs();
    let first = ps[me].kids.0;
    if first == NONE {
        return;
    }
    ps[me].kids = (NONE, NONE);
    let tgid = ps[me].tgid;
    let reaper = new_reaper(&ps[me]);
    let (me_uid, me_tgid) = (ps[me].cred.uid, tgid);
    let mut deaths = Vec::new();
    let mut i = first;
    while i != NONE {
        let kid = &ps[i as usize];
        for c in group(kid.tgid) {
            c.ppid = reaper;
            if c.pdeath_signal != 0 && c.state != State::Zombie {
                deaths.push((c.tgid, c.pdeath_signal as i32));
            }
        }
        i = kid.sib.next;
    }
    for (t, sig) in deaths {
        let info = SigInfo { pid: me_tgid, uid: me_uid, ..SigInfo::from(crate::signal::SI_USER) };
        let _ = crate::signal::send_group(t, sig, info);
    }
    let init = find(reaper).map(|p| slot_of(p));
    let mut zombie = false;
    let mut i = first;
    while i != NONE {
        let c = i as usize;
        let next = ps[c].sib.next;
        ps[c].sib = Sib::NONE;
        ps[c].exit_signal = crate::signal::SIGCHLD as u8;
        if let Some(init) = init {
            kid_link(init, c);
            if procs()[c].state == State::Zombie && !procs()[c].autoreap && !threads_alive(procs()[c].tgid) {
                zombie = true;
                // ひきとる人が SIGCHLD を無視していれば、すぐ片づける (Linux の reparent_leader)。ptrace されているものは、
                // tracer が見てから
                if !crate::signal::parent_reaps_automatically(&procs()[init]) && !procs()[c].self_reap {
                    sigchld(&procs()[c], &procs()[init], crate::signal::SIGCHLD);
                } else if procs()[c].ptracer == 0 {
                    free_slot(&mut procs()[c]);
                }
            }
        }
        i = next;
    }
    if let Some(init) = init.filter(|_| zombie) {
        wakeup(&mut procs()[init] as *mut Proc as usize);
    }
}

/// 終わった子 c のことを親 (代表スレッド) に知らせるシグナル (clone で決めたもの、ふつうは SIGCHLD。0 はなし)
fn exit_signal(c: &Proc, parent: &Proc) -> i32 {
    if c.parent_exec != parent.exec_id { crate::signal::SIGCHLD } else { c.exit_signal as i32 }
}

/// 終わった子 c のことを親 (代表スレッド) に sig で知らせる
fn sigchld(c: &Proc, parent: &Proc, sig: i32) {
    if !(1..=64).contains(&sig) {
        return;
    }
    let (code, st) = if c.xstatus & 0x7f != 0 { (crate::signal::CLD_KILLED, c.xstatus & 0x7f) } else { (crate::signal::CLD_EXITED, (c.xstatus >> 8) & 0xff) };
    let info = SigInfo { code, pid: c.pid, uid: c.cred.uid, status: st, ..SigInfo::ZERO };
    crate::signal::send_chld(parent, sig, info);
}

/// いまのスレッドを chan の並びに入れて、期限 (wake_ns) があればそれも待つ (Sleeping にしてから、sched の前に)。時間だけを待つもの
/// (0) と poll (POLLING が覚えている) は入れない: たくさんいるので、同じ並びになったほかの channel を起こすのが重くなる
fn wq_enter() {
    let Some(i) = cur() else { return };
    let p = &mut procs()[i];
    if p.chan != 0 && p.chan != poll_chan() {
        link(i, wq_of(p.chan), |p| &mut p.wq);
    }
    if p.wake_ns != 0 {
        p.wake_hr.set(Clock::Mono, p.wake_ns, nap_over, i);
    }
}

/// いまのスレッドが並びから出る (起きて sched から戻ったところで)
fn wq_exit() {
    if let Some(i) = cur() {
        wq_leave(i);
    }
}

/// i を並びから出る (wq_exit と、片づけるスロット)
fn wq_leave(i: usize) {
    unlink(i, |p| &mut p.wq);
    procs()[i].wake_hr.cancel();
}

/// 眠っている i の期限が来た (timer::Hr から)
fn nap_over(i: usize) {
    let p = &mut procs()[i];
    if p.state == State::Sleeping {
        rouse(p);
        if rt::prio(p) != 0 {
            rt::place(p, &mut 0);
        } else {
            make_way(1, i, p.affinity);
        }
    }
}

/// 走れるようにする。Runnable にするのは、みなここから
fn make_runnable(p: &mut Proc) {
    if p.state != State::Runnable {
        p.queued_at = crate::timer::uptime_ns();
    }
    // いま走っているもの (yield_now) は、CPU からおりるときに並ぶ
    let running = core::mem::replace(&mut p.state, State::Runnable) == State::Running;
    if !running {
        crate::psi::settle(p, p.queued_at);
        rt::ready(slot_of(p));
    }
}

/// CPU c の (走っていた時間, カーネルにいた時間) (ns。/proc/stat: RUN_NS と SYS_NS に、いま走っているスレッドの
/// 走りはじめからの分も)
pub fn cpu_times(c: usize) -> (u64, u64) {
    use core::sync::atomic::Ordering::Relaxed;
    let c = c.min(MAXCPU - 1);
    let (mut run, mut sys) = (RUN_NS[c].load(Relaxed), SYS_NS[c].load(Relaxed));
    if let Some(i) = ON_CPU[c].load(Relaxed).checked_sub(1) {
        let p = &procs()[i];
        let now = crate::timer::uptime_ns();
        if p.ran_at != 0 {
            run += now.saturating_sub(p.ran_at);
        }
        if p.kern_at != 0 {
            sys += now.saturating_sub(p.kern_at);
        }
    }
    (run, sys)
}

/// CPU ごとの、いま走らせている Proc の添字 + 1 (0 は何も)。起こしたものにゆずらせる相手を、Proc をみな見ずに選ぶ
static ON_CPU: [core::sync::atomic::AtomicUsize; crate::smp::MAXCPU] = [const { core::sync::atomic::AtomicUsize::new(0) }; crate::smp::MAXCPU];

/// cgroup ごとの、片づけたプロセスの走った時間 (ns: ユーザー、カーネル、nice が正のときのユーザー。Linux の cgroup の
/// rstat の bstat のうち、もういないタスクの分)。cgroup の cpu.stat は、いまいるプロセスの時間とこれの和 (数えるのは
/// ここ、見せるのは cgroup.rs)。消した cgroup のものは cgroup.rs が cgroup_forget で外す
static CG_DEAD: Bkl<alloc::collections::BTreeMap<u64, [u64; 3]>> = Bkl::new(alloc::collections::BTreeMap::new());

fn cgroup_charge(p: &Proc) {
    let (u, s) = user_sys_ns(p, false);
    let e = CG_DEAD.get().entry(p.cgroup).or_insert([0; 3]);
    e[0] += u;
    e[1] += s;
    if p.nice > 0 {
        e[2] += u;
    }
}

/// cgroup id にいた、片づけたプロセスの (ユーザー, カーネル, nice) ns
pub fn cgroup_dead(id: u64) -> [u64; 3] {
    CG_DEAD.get().get(&id).copied().unwrap_or([0; 3])
}

/// 消した cgroup の覚えを外す (その時間は親へ: Linux の cgroup_rstat が親に足したまま)
pub fn cgroup_forget(id: u64, parent: u64) {
    if let Some(d) = CG_DEAD.get().remove(&id) {
        let e = CG_DEAD.get().entry(parent).or_insert([0; 3]);
        for k in 0..3 {
            e[k] += d[k];
        }
    }
}

/// 使っている Proc (Unused でないもの)
/// ファイルの表 files (Shared::id) を使っているプロセスとスレッドの数 (POSIX のロックの持ち主を使う人: locks.rs)
pub fn files_users(files: usize) -> usize {
    live().filter(|p| p.files.as_ref().is_some_and(|f| f.id() == files)).count()
}

pub fn live() -> impl Iterator<Item = &'static mut Proc> {
    live_slots().map(|i| &mut procs()[i]).filter(|p| p.state != State::Unused)
}

/// いまのプロセスのユーザーのメモリへ写す・から写す (Linux の copy_to_user と copy_from_user)。写せなければ EFAULT
/// p のスレッドグループの rlimit r ([ソフト, ハード]: 代表スレッドの表。代表がゾンビでも)
pub fn rlimit(p: &Proc, r: usize) -> [u64; 2] {
    let l = if p.thread { find_leader_any(p.tgid) } else { None };
    let t = l.map_or(&p.rlim, |l| &l.rlim);
    t.as_ref().map_or_else(|| default_rlimits()[r], |t| t[r])
}

impl Proc {
    /// 番号 id のアドレス空間 (Mm::id) で動いているか
    pub fn has_mm(&self, id: u64) -> bool {
        self.mm.as_ref().is_some_and(|m| m.get().id == id)
    }
}

/// p のスレッドグループの (oom_score_adj, oom_score_adj_min)
pub fn oom_adj(p: &Proc) -> (i16, i16) {
    let l = if p.thread { find_leader_any(p.tgid) } else { None };
    let l: &Proc = l.map_or(p, |l| &*l);
    (l.oom_score_adj, l.oom_score_adj_min)
}

/// p のスレッドグループの oom_score_adj (と min) を変える。同じアドレス空間のほかのプロセスのも (Linux の __set_oom_adj: 殺すときは
/// いっしょなので)。借りているだけの vfork の子は、自分のものを持つ
pub fn set_oom_adj(p: &mut Proc, adj: i16, min: Option<i16>) {
    let set = |l: &mut Proc| {
        l.oom_score_adj = adj;
        if let Some(m) = min {
            l.oom_score_adj_min = m;
        }
    };
    let tgid = p.tgid;
    let l = if p.thread { find_leader_any(p.tgid) } else { None };
    let l = match l {
        Some(l) => l,
        None => p,
    };
    set(l);
    if l.vfork_child || l.kthread {
        return;
    }
    if let Some(id) = l.mm.as_ref().map(|m| m.get().id) {
        each_leader(|q| {
            if q.tgid != tgid && q.tgid != 1 && !q.kthread && !q.vfork_child && q.has_mm(id) {
                set(q);
            }
        });
    }
}

/// p のスレッドグループの rlimit r を変える。NOFILE のソフトは fd の表の上限 (Files::nofile。NR_OPEN まで) にも
pub fn set_rlimit(p: &mut Proc, r: usize, v: [u64; 2]) {
    if r == RLIMIT_NOFILE
        && let Some(f) = p.files.as_ref()
    {
        f.get().nofile = (v[0] as usize).min(NR_OPEN.load(Ordering::Relaxed));
    }
    let l = match p.thread {
        true => find_leader_any(p.tgid),
        false => None,
    };
    let l = match l {
        Some(l) => l,
        None => p,
    };
    l.rlim.get_or_insert_with(|| alloc::boxed::Box::new(default_rlimits()))[r] = v;
    // CPU: 上限を変えたら、SIGXCPU はその新しいソフトの上限から (aios がえらんだちがい (rlimit-cpu-raise))
    if r == RLIMIT_CPU {
        l.xcpu_at = 0;
    }
    // 大きなロックなしの道のための写しを、スレッドグループのみなに
    if matches!(r, RLIMIT_FSIZE | RLIMIT_AS | RLIMIT_DATA) {
        let (tgid, t) = (l.tgid, l.rlim.as_deref().copied().unwrap_or_else(default_rlimits));
        let mem = t[RLIMIT_AS][0] != RLIM_INFINITY || t[RLIMIT_DATA][0] != RLIM_INFINITY;
        for th in group(tgid) {
            (th.fsize_max, th.mem_limited) = (t[RLIMIT_FSIZE][0], mem);
        }
    }
}

pub fn put_user(va: usize, b: &[u8]) -> Result<(), i64> {
    current().pt().copy_out(va, b).ok_or(-14)
}

pub fn get_user(va: usize, b: &mut [u8]) -> Result<(), i64> {
    current().pt().copy_in(b, va).ok_or(-14)
}

// [lockless]
pub fn current() -> &'static mut Proc {
    let i = cur().expect("no current proc");
    &mut procs()[i]
}

/// いまのスレッド (起動のときやアイドルなら None)
// [lockless]
pub fn try_current() -> Option<&'static mut Proc> {
    cur().map(|i| &mut procs()[i])
}

/// いまのプロセスの資格情報。まだプロセスがなければ root
/// いまのプロセスの資格情報を写さずに (起動中でまだプロセスがなければ root)
// [lockless]
pub fn current_cred_ref() -> &'static crate::cred::Cred {
    // だれも書かない (Cred は Rc を持つので Sync でなく、ただの static にはできない。ROOT の Rc はみな None)
    static ROOT: crate::cell::Early<crate::cred::Cred> = crate::cell::Early::new(crate::cred::Cred::ROOT);
    match cur() {
        Some(i) => &procs()[i].cred,
        None => ROOT.get(),
    }
}

pub fn current_cred() -> crate::cred::Cred {
    match cur() {
        Some(i) => procs()[i].cred.clone(),
        None => crate::cred::Cred::ROOT,
    }
}

/// exec が使う cwd。user_init のときはまだ current がないのでルート
pub fn current_cwd() -> String {
    match cur().and_then(|i| procs()[i].files.as_ref()) {
        Some(f) => f.get().cwd(),
        None => String::new(),
    }
}

/// いまのプロセスのマウントの namespace の番号 (起動中ははじめのもの)
pub fn mnt_id() -> u64 {
    current_cred_ref().ns.mnt_id()
}

/// いまのプロセスのマウントの namespace (はじめのものなら None。起動中も)
pub fn current_mnt() -> Option<Rc<crate::vfs::MountNs>> {
    cur().and_then(|i| procs()[i].cred.ns.mnt.clone())
}

/// p の動かしているプログラム: パス (先頭 / なし) と inode (消されていても)。/proc/PID/exe と PIDFD_GET_EXE (Linux の
/// get_task_exe_file)。カーネルのスレッドと、終わってアドレス空間のないものは None
pub fn exe_file(p: &Proc) -> Option<(String, crate::vfs::InodeRef)> {
    let m = p.mm.as_ref().filter(|_| !p.kthread)?.get();
    // はじめの 1 つがプログラム、つぎが ld.so (exec::Image::held)
    m.files.first()?.borrow().node().map(|(i, s)| (s.here().into_owned(), i.clone()))
}

/// p のいまのディレクトリ: パスと inode (消されていても)。/proc/PID/cwd と PIDFD_GET_CWD
pub fn cwd_dir(p: &Proc) -> Option<(String, crate::vfs::InodeRef)> {
    let f = p.files.as_ref()?.get();
    seat_of(p, &f.cwd, &f.cwd_ino)
}

/// p の根 (chroot、pivot_root): パスと inode。/proc/PID/root と PIDFD_GET_ROOT。failfs の根 (inode のないもの) は None
pub fn root_dir(p: &Proc) -> Option<(String, crate::vfs::InodeRef)> {
    let f = p.files.as_ref()?.get();
    if f.root.text() == crate::vfs::FAILFS {
        return None;
    }
    seat_of(p, &f.root, &f.root_ino)
}

/// p の cwd か根 s の、いまのプロセスの文字でのパスと inode
fn seat_of(p: &Proc, s: &Spot, ino: &Option<crate::vfs::InodeRef>) -> Option<(String, crate::vfs::InodeRef)> {
    let name = seat_name(p, s);
    let ino = ino.clone().or_else(|| crate::vfs::inode_noperm(&name).ok())?;
    Some((name, ino))
}

fn seat_name(p: &Proc, s: &Spot) -> String {
    if s.is_root() { crate::vfs::from_ns(&p.cred.ns.mnt, "") } else { s.here().into_owned() }
}

/// p の cwd と根の、いまのプロセスの文字でのパス (/proc/PID/cwd と root の名前)
pub fn seats(p: &Proc) -> Option<(String, String)> {
    let f = p.files.as_ref()?.get();
    Some((seat_name(p, &f.cwd), seat_name(p, &f.root)))
}

/// chroot のルート。current がないとき、終わりかけて fd の表を捨てたあと (exit で前のプログラムを閉じる知らせが、
/// 入っているディレクトリを引く: Mm::files) は本当のルート
pub fn current_root() -> String {
    match cur().and_then(|i| procs()[i].files.as_ref()) {
        Some(f) => f.get().root(),
        None => String::new(),
    }
}

/// chroot しているか (根が本当のルートでない。current_root のように写さずに)
pub fn chrooted() -> bool {
    cur().and_then(|i| procs()[i].files.as_ref()).is_some_and(|f| !f.get().at_root())
}

/// 根が、名前で見えないところ (印つき: home.rs) か failfs か
pub fn far_root() -> bool {
    cur().and_then(|i| procs()[i].files.as_ref()).is_some_and(|f| f.get().root().starts_with('\0'))
}

/// 根が failfs (fchroot の FD_FAILFS_ROOT: vfs::FAILFS) か
pub fn failfs_root() -> bool {
    cur().and_then(|i| procs()[i].files.as_ref()).is_some_and(|f| f.get().root.text() == crate::vfs::FAILFS)
}

/// プロセスとスレッドの数 (Linux の nr_threads)
pub fn nprocs() -> usize {
    LIVE.get().n
}

/// プロセスの数 (ゾンビも。Linux の nr_processes)
pub fn nr_processes() -> usize {
    LIVE.get().leaders
}

/// ファイル id をプログラムとして動かしているプロセスがあるか (書くために開く、切りつめるのは ETXTBSY: Linux の
/// deny_write_access。ファイルのページは 1 枚なので、書けば動いているコードが変わる)
pub fn executing(id: (usize, u64)) -> bool {
    maybe_executing(id) && live().any(|p| p.state != State::Unused && p.state != State::Zombie && p.mm.as_ref().is_some_and(|m| m.get().exe_id == id))
}

/// 動かしているプログラムの inode の数を、id のハッシュで 256 の箱に分けたもの (アドレス空間 Mm を作るときに足し、
/// 落とすときに引く。exe_id のないカーネルのスレッドは数えない)
static EXE_BOXES: [core::sync::atomic::AtomicU32; 256] = [const { core::sync::atomic::AtomicU32::new(0) }; 256];

fn exe_box(id: (usize, u64)) -> Option<&'static core::sync::atomic::AtomicU32> {
    (id != (0, 0)).then(|| &EXE_BOXES[((id.1 ^ (id.0 as u64).rotate_left(32)).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 56) as usize])
}

/// 大きなロックなしの書く open (fastdir::fast_open): id をプログラムとして動かしているかもしれないか (箱が 0 でなければ。
/// そのときはふつうの道が executing で確かめる。Linux の i_writecount のように、プロセスをなめずに数を見るだけ)。
/// exec が、いま見たあとで箱を足すなら、開いたあとに動かしたのと同じ (書く口が開いていても exec はできる)
pub fn maybe_executing(id: (usize, u64)) -> bool {
    exe_box(id).is_some_and(|b| b.load(core::sync::atomic::Ordering::Relaxed) != 0)
}

/// アドレス空間ごとに 1 回 f (スレッドで共有しているものも 1 回。fork のとちゅうで、まだ子が見えないものも)
pub fn each_pagetable(mut f: impl FnMut(&mut PageTable)) {
    let mut from = 0;
    while let Some((n, mm)) = crate::mappers::next(from, None) {
        from = n + 1;
        f(&mut mm.get().pt);
    }
}

/// each_pagetable の、keep に合うプロセスのものだけ (memory の入れものの中のもの: vm::reclaim_memcg)
pub fn each_pagetable_of(keep: impl Fn(&Proc) -> bool, mut f: impl FnMut(&mut PageTable)) {
    let walk = mm_id();
    for p in live() {
        let Some(mm) = p.mm.as_ref().filter(|_| p.state != State::Unused && keep(p)) else { continue };
        if first_seen(&mut mm.get().walked, walk) {
            f(&mut mm.get().pt);
        }
    }
}

/// 空きスロットを取り、forkret から EL0 へ戻れるようにする。しくじれば Linux の copy_process と同じ番号で: 数が上限
/// (max_threads。NPROC まで) なら EAGAIN、スタックか Proc のメモリが取れなければ ENOMEM
fn alloc_proc() -> Result<&'static mut Proc, i64> {
    const EAGAIN: i64 = 11;
    const ENOMEM: i64 = 12;
    let l = LIVE.get();
    let max = NPROC.min(max_threads() as usize);
    // 空きは印のないもの (free_slot が Proc::UNUSED に戻してある) なので、書きなおさない (Proc は数 KiB)
    let Some(i) = kstack::pick(&l.bits, l.n).filter(|_| l.n < max) else {
        // 1 度だけ (上限のまま fork をくりかえすものがあると、シリアルがこれで埋まる)
        static SAID: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
        if !SAID.swap(true, core::sync::atomic::Ordering::Relaxed) {
            println!("proc: no free slot ({} tasks, at most {})", l.n, max);
        }
        return Err(-EAGAIN);
    };
    if !slot_mem(i) || !kstack::map(i) {
        return Err(-ENOMEM);
    }
    let p = &mut procs()[i];
    p.hand(true);
    crate::debug::prof_thread_start(i);
    l.bits[i / 64] |= 1u64 << (i % 64);
    l.n += 1;
    l.leaders += 1;
    l.top = l.top.max(i / 64 + 1);
    p.pid = *NEXT_PID.get();
    *NEXT_PID.get() += 1;
    link(i, PIDS + p.pid as usize % NPIDS, |p| &mut p.ph);
    p.join_group(p.pid);
    p.join_cgroup(p.cgroup);
    p.start = crate::timer::ticks();
    let sp = p.kstack_top() - size_of::<TrapFrame>();
    p.context.start(forkret as *const () as usize, sp);
    Ok(p)
}

pub fn user_init() {
    // Linux と同じく、カーネルのコマンドラインの init= で最初のプログラムを選べる (init=/bin/sh など)
    let init = crate::dtb::arg("init").unwrap_or("/init");
    let argv = [init.as_bytes().to_vec()];
    let envp = [b"HOME=/".to_vec(), b"PATH=/usr/bin:/bin".to_vec(), b"TERM=vt100".to_vec()];
    let img = match exec::exec(init, &argv, &envp) {
        Ok(img) => img,
        Err(e) => panic!("user_init: cannot exec {} ({})", init, e),
    };
    if init != "/init" {
        println!("init: {}", init);
    }
    let p = alloc_proc().expect("user_init: no proc slot");
    p.load_image(img);
    let mut files = Files { fds: Vec::new(), low: Seen::default(), cwd: Chair::root(), root_ino: None, cwd_ino: None, cwd_seen: Seen::default(), root: Chair::root(), nofile: NOFILE_SOFT, umask: 0o022, gate: Gate::default(), shelf: Default::default(), posix_locked: false, walked: 0 };
    let console = file::new(Kind::Tty(crate::tty::console()), 2);
    for _ in 0..3 {
        let _ = files.add(console.clone(), false, 0);
    }
    p.files = Some(Shared::new(files));
    p.sigacts = Some(crate::signal::new_table());
    p.set_comm(init.rsplit('/').next().unwrap_or("init").as_bytes());
    p.join_pgrp(p.pid);
    p.sid = p.pid;
    make_runnable(p);
    recount(p);
}

/// カーネルの中だけで動くスレッドを作る (Linux の kthread_run)。main は swtch の ret からそのまま (forkret を通らない)、
/// スケジューラから受けとった大きなロックを持って走り、眠るあいだは放す (眠るシステムコールと同じ)。ユーザー空間へは
/// 戻らない。アドレス空間は空、fd はない。シグナルは受けない (signal::send_thread。Linux の kthread と同じく、送れても
/// 何も起きない)。親はいない (ppid 0: init の wait には出てこない。Linux では kthreadd の子)
pub fn kthread(name: &[u8], main: extern "C" fn() -> !) -> Option<u32> {
    let mm = empty_mm()?;
    let p = alloc_proc().ok()?;
    p.kthread = true;
    p.mm = Some(mm);
    p.files = Some(empty_files());
    p.sigacts = Some(crate::signal::new_table());
    p.set_comm(name);
    p.context.set_entry(main as usize);
    let pid = p.pid;
    make_runnable(p);
    Some(pid)
}

#[unsafe(no_mangle)]
extern "C" fn forkret_unlock() {
    crate::smp::unlock();
    crate::vm::free_deferred();
    set_child_tid();
    if let Some(p) = try_current() {
        let tf: *mut TrapFrame = p.tf();
        crate::rseq::leave(p, unsafe { &mut *tf });
    }
    // はじめてユーザーへ: 走りはじめ (スケジューラ) からのカーネルの時間を閉じる
    kernel_leave();
}

/// CLONE_CHILD_SETTID: はじめてユーザーへ戻る前に、自分の tid を書く (大きなロックなしで)。fork の子のそのページは
/// 親と分けている (COW) ので、ロックなしのフォールト (vm::PageTable::fast_fault) で写してから。それでも書けないもの
/// (ファイルの写し、スワップへ出したページ、だれかが表を変えている途中) だけ大きなロックを取る。書けなくても
/// しくじらない (Linux の schedule_tail の put_user と同じ)
fn set_child_tid() {
    let Some(i) = cur() else { return };
    let p = &mut procs()[i];
    let at = core::mem::take(&mut p.set_child_tid);
    if at == 0 || p.mm.is_none() {
        return;
    }
    let tid = p.pid.to_le_bytes();
    let pt = p.pt();
    if pt.copy_out_nofault(at, &tid) || (pt.fast_fault(at, true, false) && pt.copy_out_nofault(at, &tid)) {
        return;
    }
    crate::smp::lock();
    let _ = current().pt().copy_out(at, &tid);
    crate::smp::unlock();
}

/// 1 秒ごと (cpu0 の tick)。5 秒ごとに load average を進める
pub fn every_second() {
    static SECS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
    if SECS.fetch_add(1, core::sync::atomic::Ordering::Relaxed) % 5 == 4 {
        calc_load();
    }
}

/// CPU ごとの、スレッドが走っていた時間と、そのうちカーネルにいた時間 (ns。/proc/stat の user と system: スレッドの
/// cpu_ns と sys_ns を足すところで、その CPU にも。いま走っているものの分は cpu_times が足す)。前は tick で、タイマの
/// 割りこみが来たときにスレッドがいたかを数えたが、カーネルは割りこみを止めて走るので、カーネルにいた時間が休んで
/// いたことになっていた
pub static RUN_NS: [core::sync::atomic::AtomicU64; MAXCPU] = [const { core::sync::atomic::AtomicU64::new(0) }; MAXCPU];
pub static SYS_NS: [core::sync::atomic::AtomicU64; MAXCPU] = [const { core::sync::atomic::AtomicU64::new(0) }; MAXCPU];

/// load average (1, 5, 15 分。Linux と同じ 11 ビットの固定小数点、5 秒ごとに指数で平均)
pub static LOAD: [core::sync::atomic::AtomicU64; 3] = [const { core::sync::atomic::AtomicU64::new(0) }; 3];

/// いちばん新しく渡した PID
/// /proc/sys/kernel/ns_last_pid: いまのプロセスの PID の namespace でさいごに渡した番号
pub fn ns_last_pid() -> u32 {
    match current().pid_ns.as_ref() {
        Some(ns) => ns.last(),
        None => last_pid(),
    }
}

/// ns_last_pid を書く: 次の fork はその次の番号に (Linux の pid_ns_ctl_handler)。ちがい: aios は番号を使いまわさない
/// (pidfd は番号だけを持つ: pidfd.rs) ので、いまより前の値は受けて何もしない
pub fn set_ns_last_pid(v: u32) {
    match current().pid_ns.as_ref() {
        Some(ns) => ns.set_last(v),
        None => {
            let n = NEXT_PID.get();
            *n = (*n).max(v.saturating_add(1));
        }
    }
}

/// /proc/PID/task/TID/children: 代表スレッド leader の子 (fork したもの。古いものから、終わって回収されていないものも:
/// Linux の get_children_pid)
pub fn children_of(leader: &Proc) -> Vec<u32> {
    let ps = procs();
    let mut v = Vec::new();
    let mut i = leader.kids.0;
    while i != NONE {
        v.push(ps[i as usize].pid);
        i = ps[i as usize].sib.next;
    }
    v
}

pub fn last_pid() -> u32 {
    *NEXT_PID.get() - 1
}

/// 走っているか、走れるスレッドの数
pub fn nr_running() -> usize {
    live().filter(|p| matches!(p.state, State::Running | State::Runnable)).count()
}

/// シグナルでは起こさない眠り (ディスクの要求の終わりを待つ: sleep_nointr。ps の D) のスレッドの数 (/proc/stat の
/// procs_blocked)
pub fn nr_blocked() -> usize {
    live().filter(|p| p.state == State::Sleeping && p.nointr && !p.zapping).count()
}

fn calc_load() {
    use core::sync::atomic::Ordering::Relaxed;
    const FIXED_1: u64 = 1 << 11;
    const EXP: [u64; 3] = [1884, 2014, 2037];
    let active = nr_running() as u64 * FIXED_1;
    for (l, e) in LOAD.iter().zip(EXP) {
        let old = l.load(Relaxed);
        let mut new = old * e + active * (FIXED_1 - e);
        if active >= old {
            new += FIXED_1 - 1;
        }
        l.store(new / FIXED_1, Relaxed);
    }
}

/// 実行できるプロセスを選んで走らせ続ける (CPU ごと。大きなロックを持って呼ぶ)
pub fn scheduler() -> ! {
    use core::sync::atomic::Ordering::Relaxed;
    loop {
        let mut ran = false;
        // 長くカーネルにいたもの (give_way) のあとや、カーネルの中で眠っては交代するもの (パイプの大きな読み書き) のあいだに
        // タイマが鳴っていたら: ロックを放し、来ている割り込みを受けてから選ぶ
        if STAY[crate::smp::id()].air.swap(false, Relaxed) || crate::timer::late() {
            open_air(false);
        }
        let t0 = crate::timer::uptime_ns();
        CLAIMED[crate::smp::id()].store(false, Relaxed);
        if let Some(i) = rt::pick(crate::smp::id()) {
            let p = &mut procs()[i];
            p.state = State::Running;
            p.nrun += 1;
            crate::debug::trace_switch(p.pid, &p.comm);
            if p.woken_ns != 0 {
                crate::smp::dev_wait(3, p.woken_ns);
                p.woken_ns = 0;
            }
            // 前の印は、選びなおしたので要らない
            take_resched();
            // ほかの CPU から移った (Linux の set_task_cpu の nr_migrations。はじめて走るときは数えない)
            if p.nrun > 1 && p.cpu != crate::smp::id() {
                p.nr_migrations += 1;
                cpu_sw(4);
            }
            (p.cpu, p.shun) = (crate::smp::id(), 0);
            crate::rseq::switch_in(p);
            crate::heap::run_as(Some(p), p.heap_common);
            unsafe {
                set_cur(Some(i));
                ON_CPU[crate::smp::id()].store(i + 1, Relaxed);
                p.pt().activate_lazy();
                // このプロセスの表を、大きなロックの持ち主の表に (smp.rs の BKL_PT。スレッドで分けた表のロックなしの
                // mmap / munmap は、そのあいだ入らない)
                crate::smp::set_user_pt(p.pt() as *const crate::vm::PageTable as usize);
                crate::smp::set_user_files(p.files.as_ref().map_or(0, |f| f.id()));
                fp_load(&p.fp);
                // ユーザーに戻るときの PSTATE.SSBS は、切りかえのたびにスレッドの印から (Linux の __switch_to)
                if !p.kthread {
                    let ssb = p.spec_ssb;
                    crate::cpuvuln::task_spsr(p.tf(), ssb);
                }
                p.tls.load();
                // 1 命令ずつとハードウェアのブレークポイント (Linux の hw_breakpoint_thread_switch)
                if !p.kthread {
                    crate::hwdebug::switch_in(p);
                }
                // CPU の PMU のカウンタ (Linux の perf_event_task_sched_in)
                let hw = !p.kthread && PERF_HW.load(Relaxed) != 0;
                if hw && let Some(h) = perf() {
                    h.sched_in(p);
                }
                crate::smp::dev_wait(2, t0);
                // 切りかえはいつもカーネルの中なので、走りはじめはカーネルの時間から
                let t = crate::timer::uptime_ns().max(1);
                (p.ran_at, p.kern_at, p.charged_at) = (t, t, t);
                let queue = rt::prio(p) == 0 && sched::waiting(crate::smp::id());
                WAIT_SEEN[crate::smp::id()].store(if queue { t } else { 0 }, Relaxed);
                crate::timer::turn(if queue { SCHED_TIMESLICE.load(Relaxed) } else { 0 });
                // 走れるようになってから待った時間と、走らせた回数 (Linux の sched_info_arrive: /proc/PID/schedstat)
                if p.queued_at != 0 {
                    p.run_delay += t.saturating_sub(p.queued_at);
                    p.queued_at = 0;
                }
                p.pcount += 1;
                crate::psi::settle(p, t);
                let sys0 = p.sys_ns;
                swtch(sched_ctx(), &p.context);
                p.heap_common = crate::heap::run_as(None, 0);
                crate::rseq::switch_out(p);
                // 止まった: PMU のカウンタを読む (Linux の perf_event_task_sched_out)
                if hw && let Some(h) = perf() {
                    h.sched_out(p);
                }
                crate::smp::set_user_pt(0);
                crate::smp::set_user_files(0);
                // 走った時間とカーネルの時間を足す (終わったスレッドは、終わるときに代表へわたして 0 にしている)
                let q = &mut procs()[i];
                let now = crate::timer::uptime_ns();
                let c = crate::smp::id().min(MAXCPU - 1);
                let run = if q.ran_at != 0 { now.saturating_sub(q.ran_at) } else { 0 };
                if q.ran_at != 0 {
                    q.cpu_ns += run;
                    RUN_NS[c].fetch_add(run, Relaxed);
                    q.ran_at = 0;
                }
                if q.kern_at != 0 {
                    q.sys_ns += now.saturating_sub(q.kern_at);
                    SYS_NS[c].fetch_add(now.saturating_sub(q.kern_at), Relaxed);
                    q.kern_at = 0;
                }
                // 順番と cpu.max に。まだ走れるものは、また並ぶ
                let rest = now.saturating_sub(q.charged_at);
                let gave = core::mem::take(&mut q.yielded);
                rt::off(i, rest, q.state == State::Runnable, gave);
                spend(q, rest);
                crate::psi::settle(q, now);
                if q.state == State::Zombie
                    && let Some(up) = if q.thread { find_leader_any(q.tgid) } else { find_thread(q.ppid) }
                {
                    sched::done(i, slot_of(up));
                }
                // v1 の cpuacct (Linux の update_curr の cpuacct_charge): この CPU で走ったぶんとカーネルのぶん
                if let Some(h) = (*CPU_HOOKS.get()).filter(|_| run != 0 && CPU_ACCT.load(Relaxed)) {
                    (h.charge)(q, c, run, q.sys_ns.saturating_sub(sys0));
                }
                set_cur(None);
                ON_CPU[crate::smp::id()].store(0, Relaxed);
                // 終わったスレッドのページ表はほかの CPU が片付けるかもしれないので、外しておく。生きているものは
                // 載せたまま (次に同じアドレス空間のスレッドを選べば、載せなおさない。ページ表は、それを使う
                // スレッドがみな終わるまで捨てられず、捨てるのは大きなロックの中: このループのあいだはない)
                if matches!(procs()[i].state, State::Zombie | State::Unused) {
                    crate::vm::deactivate();
                }
                // 終わったスレッドは (tracer のほかは) 誰も wait しないので、ここで片付ける (このスタックから出たあと、ページ表を
                // 外したあと)
                let p = &mut procs()[i];
                if p.state == State::Zombie && (p.thread && p.ptracer == 0 || p.autoreap) {
                    free_slot(p);
                }
            }
            ran = true;
        }
        if !ran {
            // 書き残しがあれば書いてから (1 秒ごと、cpu0 で)、ロックを放して割り込みを待つ
            if crate::smp::id() == 0 {
                crate::vfs::idle_sync();
            }
            // 眠ると印をつけてから確かめる (そのあとに起こす CPU は、印を見て割り込みを送る)
            crate::smp::set_idle(true);
            if rt::waiting(crate::smp::id()) {
                crate::smp::set_idle(false);
                continue;
            }
            open_air(true);
        }
    }
}

/// スケジューラが大きなロックを放し、来ている割り込みを受けて、また取る (割り込みを開けるのは、ここだけ)。idle なら、
/// 割り込みが来るまで眠ってから
fn open_air(idle: bool) {
    // 放しているあいだに、ほかの CPU が (大きなロックを取って) いま載せているページ表を捨てるかもしれない
    crate::vm::deactivate();
    crate::smp::unlock();
    crate::vm::free_deferred();
    if idle {
        crate::timer::idle(true);
        // 割り込みを止めたまま wfi で眠る (止めていても、来ている割り込みがあれば起きる)。
        // 先に割り込みを開けると、そのすきに来た IPI をここで受けてしまい、そのあとの wfi で
        // 仕事があるのに眠りこむ (ほかの CPU が起こしたのに起きない)
        crate::arch::wait_irq();
    }
    // 起こした割り込みをここで受ける
    crate::trap::intr_on();
    crate::arch::isync();
    crate::trap::intr_off();
    if idle {
        crate::timer::idle(false);
        crate::smp::set_idle(false);
    }
    crate::smp::lock();
}

/// CPU ごとのソフトウェアの数 (perf の CPU ごとのイベント: 0 ページフォルト、1 小さいフォルト、2 大きいフォルト、
/// 3 切りかえ、4 ほかの CPU からの移り)。自分の CPU のものだけを足す
pub static CPU_SW: [[core::sync::atomic::AtomicU64; 5]; crate::smp::MAXCPU] = [const { [const { core::sync::atomic::AtomicU64::new(0) }; 5] }; crate::smp::MAXCPU];

#[inline]
pub fn cpu_sw(kind: usize) {
    CPU_SW[crate::smp::id()][kind].fetch_add(1, core::sync::atomic::Ordering::Relaxed);
}

/// スケジューラへ戻る。state は呼ぶ側が変えておく
fn sched() {
    debug_assert!(crate::smp::holding(), "sched without the big kernel lock");
    crate::smp::SWITCHES.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
    #[cfg(aios_yield)]
    crate::borrows::check("slept");
    let p = current();
    if p.state == State::Runnable {
        p.nivcsw += 1;
    } else {
        p.nvcsw += 1;
    }
    cpu_sw(3);
    let seg = crate::smp::seg_pause();
    let off = crate::debug::prof_off_cpu();
    // ext4 のロックは眠るあいだ手放す (大きなロックと同じく、ほかがそのあいだに ext4 に入れるように)
    let fs = crate::smp::fs_unlock_for_sleep();
    unsafe {
        fp_save(&mut p.fp);
        p.tls = crate::arch::Tls::read();
        swtch(&mut p.context, sched_ctx());
    }
    crate::smp::fs_relock_after_sleep(fs);
    crate::debug::prof_on_cpu(off);
    crate::smp::seg_resume(seg);
}

pub fn yield_now() {
    let p = current();
    if p.shun != 0 && !crate::smp::wake_idle_in(1, sched_cpus(p.slot()), p.cpu) {
        p.shun = 0;
    }
    make_runnable(p);
    // この CPU でほかの人を待つか、もうここでは走れない (sched_setaffinity) なら、走ってよい CPU が眠っていれば起こす (Linux は
    // tick の nohz_balancer_kick)。前は、こみあった CPU の列にならんだまま、となりの CPU が眠りつづけた。割りこまれた FIFO / RR は、
    // もっと低いものを走らせている CPU へ (Linux の push_rt_task)
    let me = crate::smp::id();
    if rt::prio(p) != 0 || p.affinity >> me & 1 == 0 || rt::waiting(me) {
        rt::place(p, &mut (1 << me));
    }
    sched();
}

/// t の走ってよい CPU が変わった (sched_setaffinity)。ほかの CPU で走っていて、そこがだめになったなら、EL0 へ戻るときに
/// ゆずらせる (yield_now が走ってよい CPU を起こす。Linux の __set_cpus_allowed_ptr の migration_cpu_stop)
pub fn affinity_changed(t: &Proc) {
    sched::moved(slot_of(t));
    if t.state == State::Running && t.affinity >> t.cpu & 1 == 0 && t.cpu != crate::smp::id() {
        resched(t.cpu);
    } else if t.state == State::Runnable {
        // 待っている: 新しく走ってよくなった CPU が眠っているかもしれない
        rt::place(t, &mut 0);
    }
}

/// 眠りかた (Linux の TASK_*): 何で起きるか
#[derive(Clone, Copy, PartialEq)]
enum Nap {
    /// どのシグナルでも (TASK_INTERRUPTIBLE)
    Signal,
    /// SIGKILL (killed) だけで (TASK_KILLABLE)
    Kill,
    /// シグナルでは起きない (TASK_UNINTERRUPTIBLE)
    Never,
}

/// chan で起こされるか、起動からの at ns (0 なら無し) まで眠る。tick の境めでなく、その時刻に起きる (Linux の hrtimer)。
/// 時間切れなら false
fn nap(chan: usize, at: u64, how: Nap) -> bool {
    let p = current();
    p.chan = chan;
    p.wake_ns = at;
    p.nointr = how == Nap::Never;
    p.killable = how == Nap::Kill;
    p.state = State::Sleeping;
    p.slept_at = crate::timer::ticks();
    crate::debug::trace_sleep(chan);
    wq_enter();
    sched();
    wq_exit();
    let p = current();
    p.chan = 0;
    (p.nointr, p.killable) = (false, false);
    // (時計を合わせられて、期限が動いていることがある: clock_was_set)
    let at = core::mem::take(&mut p.wake_ns);
    at == 0 || crate::timer::uptime_ns() < at
}

/// 期限 (tick、0 なら無し) の、起動からの ns
fn tick_ns(deadline: u64) -> u64 {
    deadline.saturating_mul(crate::timer::TICK_NS)
}

/// f の中で眠れば、ディスクを待っている (Linux の io_schedule の in_iowait: psi.rs の io)
/// ディスクの読み書きか、その順番を待つところはこれか sleep_io で
pub fn as_io<T>(f: impl FnOnce() -> T) -> T {
    let old = try_current().map(|p| core::mem::replace(&mut p.psi_io, true));
    let r = f();
    if let (Some(old), Some(p)) = (old, try_current()) {
        p.psi_io = old;
    }
    r
}

/// as_io の sleep_nointr
pub fn sleep_io(chan: usize) {
    as_io(|| sleep_nointr(chan));
}

/// これを持っているあいだ、いまのスレッドはメモリの回収の中 (Linux の psi_memstall_enter と leave: psi.rs の memory)
pub struct Stall(bool);

pub fn memstall() -> Stall {
    let Some(p) = try_current().filter(|_| crate::smp::holding()) else { return Stall(false) };
    p.psi_mem += 1;
    if p.psi_mem == 1 {
        crate::psi::settle(p, crate::timer::uptime_ns());
    }
    Stall(true)
}

impl Drop for Stall {
    fn drop(&mut self) {
        let Some(p) = try_current().filter(|_| self.0) else { return };
        p.psi_mem = p.psi_mem.saturating_sub(1);
        if p.psi_mem == 0 {
            crate::psi::settle(p, crate::timer::uptime_ns());
        }
    }
}

/// chan で起こされるまで眠る。killed なら Err(-EINTR)
pub fn sleep(chan: usize) -> Result<(), i64> {
    sleep_until_ns(chan, 0).map(|_| ())
}

/// chan で起こされるまで眠る。シグナルでは起きない。出したディスクの要求の終わりを
/// 待つところ (virtio_blk): シグナルで戻ると、終わりを見とどける人がいなくなる (前は sleep が EINTR ですぐ戻り、
/// 大きなロックを持ったまま回りつづけ、終わりを受ける割り込みもタイマもロックを待って、機械ごと止まった)。
/// 届いたシグナルは、システムコールから戻るときに受ける。起きたあとも、待っていたものがまだなら呼ぶ側がまた眠る
pub fn sleep_nointr(chan: usize) {
    nap(chan, 0, Nap::Never);
}

/// sleep_nointr の、deadline (tick、0 なら無し) にも起きるもの。時間切れなら false (USB のストレージの転送を待つ
/// ところ: Linux の SCSI の時間切れ)
pub fn sleep_nointr_until(chan: usize, deadline: u64) -> bool {
    nap(chan, tick_ns(deadline), Nap::Never)
}

/// sleep_nointr_until の、期限が起動からの ns のもの (USB のストレージの書きが、次の読みを何 ms か待つところ)
pub fn sleep_nointr_until_ns(chan: usize, deadline: u64) {
    nap(chan, deadline, Nap::Never);
}

/// chan で起こされるまで眠る。ふつうのシグナルでは起きず、SIGKILL (killed) でだけ EINTR で起きる (seccomp の
/// WAIT_KILLABLE_RECV)
pub fn sleep_killable(chan: usize) -> Result<(), i64> {
    sleep_killable_until(chan, 0).map(|_| ())
}

/// sleep_killable の、deadline (tick、0 なら無し) にも起きるもの。時間切れなら Ok(false) (cgroup v1 の
/// oom_kill_disable で待たせるところ)
pub fn sleep_killable_until(chan: usize, deadline: u64) -> Result<bool, i64> {
    if current().killed {
        return Err(-EINTR);
    }
    let woken = nap(chan, tick_ns(deadline), Nap::Kill);
    if current().killed { Err(-EINTR) } else { Ok(woken) }
}

/// 起動からの deadline ns まで眠る。ふつうのシグナルでは起きず、SIGKILL (killed) でだけ起きる (Linux の
/// schedule_timeout_killable: cgroup の io.max で待たせるところ)
pub fn sleep_killable_until_ns(deadline: u64) {
    while !current().killed && crate::timer::uptime_ns() < deadline {
        nap(0, deadline, Nap::Kill);
    }
}

/// chan で起こされるか deadline (tick, 0 なら無し) まで眠る。時間切れなら Ok(false)
pub fn sleep_until(chan: usize, deadline: u64) -> Result<bool, i64> {
    sleep_until_ns(chan, tick_ns(deadline))
}

/// chan で起こされるか、起動からの deadline ns (0 なら無し) まで眠る。時間切れなら Ok(false)
pub fn sleep_until_ns(chan: usize, deadline: u64) -> Result<bool, i64> {
    let stop = || {
        let p = current();
        p.killed || crate::signal::deliverable(p)
    };
    if stop() {
        return Err(-EINTR);
    }
    let woken = nap(chan, deadline, Nap::Signal);
    if stop() { Err(-EINTR) } else { Ok(woken) }
}

/// sleep_until_ns と同じで、期限は時計 due の時刻 (None は無し): 眠っているあいだに壁の時計を合わせられたら、合わせた時計で
/// 待つ (Linux の hrtimer の CLOCK_REALTIME と CLOCK_TAI: clock_nanosleep と futex)
pub fn sleep_due(chan: usize, due: Option<crate::timer::Due>) -> Result<bool, i64> {
    let at = due.and_then(|d| crate::timer::mono_of(d.clock, d.at)).unwrap_or(0);
    current().wake_due = due.filter(|d| matches!(d.clock, Clock::Real | Clock::Tai));
    let r = sleep_until_ns(chan, at);
    current().wake_due = None;
    r
}

/// 壁の時計か TAI を合わせたとき (timer::was_set): その時刻まで眠っているもの (sleep_due) の期限を直す
pub fn clock_was_set() {
    for p in live().filter(|p| p.state == State::Sleeping && p.wake_ns != 0) {
        if let Some(at) = p.wake_due.and_then(|d| crate::timer::mono_of(d.clock, d.at)) {
            p.wake_ns = at;
            p.wake_hr.set(Clock::Mono, at, nap_over, slot_of(p));
        }
    }
}

/// poll / select / epoll で待つ人 (Linux の poll_wqueues)
pub struct Polling {
    /// 見張っているものの印 (小さい順)。None なら、だれの poll_wake でも起きる
    pub keys: Option<Vec<usize>>,
    /// POLLING にいる (眠ったか、見て回るとちゅうで大きなロックをゆずった) と、いるあいだに起こされたか (Linux の triggered)
    listed: core::cell::Cell<bool>,
    hit: core::cell::Cell<bool>,
}

impl Polling {
    pub fn has(&self, key: usize) -> bool {
        self.keys.as_ref().is_none_or(|k| k.binary_search(&key).is_ok())
    }

    /// 印のそれぞれ (何でもなら ANY) を f に
    fn each(&self, mut f: impl FnMut(usize)) {
        match &self.keys {
            Some(k) => k.iter().for_each(|&k| f(k)),
            None => f(ANY),
        }
    }
}

/// poll で待つ人を、見張っている印からさがすもの: (印, スロット)。Linux では、見張られるものごとの wait queue。前は poll で眠っている
/// ものを 1 本の並びでみな見ていたので、眠っているだけのデーモンが 4000 いると、だれかがパイプに 1 バイト書くたびに 28 µs かかった
static POLLING: Bkl<alloc::collections::BTreeSet<(usize, u16)>> = Bkl::new(alloc::collections::BTreeSet::new());

/// POLLING の印のうち、だれの poll_wake でも起きるもの (印はどれも番地なので、0 はない)
const ANY: usize = 0;

/// いまのスレッドが poll で待つあいだ (1 つのスレッドに 1 つだけ)
pub struct Poller(Rc<Polling>);

impl Poller {
    pub fn new(mut keys: Option<Vec<usize>>) -> Poller {
        if let Some(k) = &mut keys {
            k.sort_unstable();
        }
        Poller(Rc::new(Polling { keys, listed: core::cell::Cell::new(false), hit: core::cell::Cell::new(false) }))
    }

    /// 見て回るとちゅうで大きなロックを放す前に: このあと印のどれかが起こせば、つぎの sleep は眠らない (Linux の poll_wait は、
    /// はじめに見るときにいつも並ぶ。aios は、とちゅうで放さなければ並ばずにすむ)
    pub fn watch(&self) {
        if let Some(i) = cur()
            && !self.0.listed.replace(true)
        {
            self.0.each(|k| _ = POLLING.get().insert((k, i as u16)));
            procs()[i].poll_keys = Some(self.0.clone());
        }
    }

    /// たくさんのものを見て回るとちゅうで: 長ければ大きなロックをゆずる (give_way)
    pub fn give_way(&self) {
        self.watch();
        give_way();
    }

    /// 印のどれかが poll_wake されるか、起動からの deadline ns (0 は無し) まで眠る。時間切れなら Ok(false)
    pub fn sleep(&self, deadline: u64) -> Result<bool, i64> {
        let p = current();
        let hit = self.0.hit.get() && !p.killed && !crate::signal::deliverable(p);
        self.watch();
        let r = if hit { Ok(true) } else { sleep_until_ns(poll_chan(), deadline) };
        self.0.hit.set(false);
        r
    }
}

impl Drop for Poller {
    fn drop(&mut self) {
        if let Some(i) = cur()
            && self.0.listed.get()
        {
            self.0.each(|k| _ = POLLING.get().remove(&(k, i as u16)));
            procs()[i].poll_keys = None;
        }
    }
}

/// 期限つきで待つシステムコールの期限 (起動からの ns): いまから ns 後。ハンドラを呼ばずにやりなおしたもの (止めて
/// SIGCONT でつづけたときなど) なら、はじめの期限のまま。aios がえらんだちがい (stop-eintr): Linux は nanosleep、
/// futex、poll だけ restart_block で期限をのこし、select と ppoll と pselect6 は止まっていたあいだだけおそく、epoll_wait、
/// semop、sigtimedwait、SO_RCVTIMEO / SO_SNDTIMEO のソケットは EINTR でもどる
pub fn timeout_at(ns: u64) -> u64 {
    let p = current();
    let at = match core::mem::take(&mut p.resume_at) {
        0 => crate::timer::uptime_ns().saturating_add(ns).max(1),
        at => at,
    };
    p.call_at = at;
    at
}

/// timeout_at の tick (sleep_until の期限: 切り上げ)
pub fn timeout_ticks(ns: u64) -> u64 {
    timeout_at(ns).div_ceil(crate::timer::TICK_NS)
}

/// ソケットの受けとりで眠るときの期限: d (tick、0 は無し。SO_RCVTIMEO から) と、いまのスレッドの受けとりの締め切り
/// (recv_deadline) の早いほう
pub fn recv_deadline(d: u64) -> u64 {
    match (current().recv_deadline, d) {
        (0, x) | (x, 0) => x,
        (a, b) => a.min(b),
    }
}

/// 条件がそろうまで何度も眠るものの期限 (recv_deadline と同じ): timeo (ns。0 は無し) は、はじめに眠るときに 1 度だけ数えはじめ、
/// end に覚える (Linux の timeo も、起こされるたびに残りがへる。起こされるたびに数えなおすと、にぎやかな口では終わらない)
pub fn wait_end(timeo: u64, end: &mut Option<u64>) -> u64 {
    recv_deadline(*end.get_or_insert_with(|| if timeo == 0 { 0 } else { timeout_ticks(timeo) }))
}

/// chan で眠っている Proc を起こし、起こした数を返す
pub fn wakeup(chan: usize) -> usize {
    let _p = crate::debug::span("proc:wakeup");
    wake_chan(chan, |_| true)
}

/// chan で眠っているものを 1 つだけ起こす (さいごに眠ったもの。Linux の __add_wait_queue_exclusive と wake_up)。起こしたか
pub fn wakeup_one(chan: usize) -> bool {
    let first = core::cell::Cell::new(true);
    wake_chan(chan, |_| first.replace(false)) > 0
}

/// 1 つだけ起こされる (wakeup_one) ところで眠った答え r: シグナルや時間切れでも、いっしょに起こされているかもしれないので、もう
/// 1 度見てからもどるように、そのエラーを Ok(Some) で返す。殺されたなら、次の人を起こす
pub fn one_of(chan: usize, r: Result<(), i64>) -> Result<Option<i64>, i64> {
    if r.is_err() && current().killed {
        wakeup_one(chan);
        return r.map(|_| None);
    }
    Ok(r.err())
}

/// chan で眠っているもののうち f に合うものを起こす (chan の並びだけを見る)
fn wake_chan(chan: usize, f: impl Fn(&Proc) -> bool) -> usize {
    let mut w = Waking::default();
    let mut i = HEADS.get()[wq_of(chan)].0;
    while i != NONE {
        let at = i as usize;
        let p = &mut procs()[at];
        // 起こしても並びは変えない (出るのは起きたほう) ので、次はいつでも読める
        i = p.wq.next;
        if p.state == State::Sleeping && p.chan == chan && f(p) {
            w.wake(at);
        }
    }
    w.done()
}

/// 何人かを、いちどに起こす: みなを wake で起こしてから、done で、走る CPU をわたす
#[derive(Default)]
struct Waking {
    n: usize,
    /// 起こしたもののうち、FIFO / RR でないものの、はじめのものと、数と、それが走ってよい CPU (sched_setaffinity)
    woken: usize,
    fair: usize,
    cpus: u64,
    /// FIFO / RR にわたした CPU
    used: u64,
}

impl Waking {
    /// 眠っている at (スロット) を起こす
    fn wake(&mut self, at: usize) {
        let p = &mut procs()[at];
        rouse(p);
        self.n += 1;
        if rt::prio(p) != 0 {
            rt::place(p, &mut self.used);
            return;
        }
        if self.fair == 0 {
            self.woken = at;
        }
        self.cpus |= p.affinity;
        self.fair += 1;
    }

    /// 起こした数
    fn done(self) -> usize {
        make_way(self.fair, self.woken, self.cpus & !self.used);
        self.n
    }
}

/// 眠っている p を走れるように
fn rouse(p: &mut Proc) {
    make_runnable(p);
    p.woken_ns = crate::timer::uptime_ns();
    crate::debug::trace_wake(p.pid, p.chan);
}

/// n こ起こした (はじめのものが woken、走ってよい CPU が cpus): 眠っている CPU があれば起こす。なければ、走っているもののうち
/// いちばん先に進んでいるものに、ゆずらせる (Linux の check_preempt_wakeup_fair)。ふだん眠っているもの (音、入力、aiwm) が、計算しつづける
/// ものに割りこめる。sysctl kernel.sched_wakeup_preempt で止められる。FIFO / RR のものは、ゆずらない
fn make_way(mut n: usize, woken: usize, cpus: u64) {
    use core::sync::atomic::Ordering;
    // ひまなこの CPU が受けた割り込みで起こした: 1 つは、割り込みから戻ってすぐ自分が走らせる (Linux の select_task_rq も、前に走った CPU が
    // ここで空いていれば、ここ)。前は、かならずほかの CPU にも割り込みを送って起こし、そちらは何も見つけずにまた眠った
    let me = crate::smp::id();
    if n > 0 && cur().is_none() && cpus >> me & 1 != 0 && crate::smp::roomier(cpus) == 0 && !CLAIMED[me].swap(true, Ordering::Relaxed) {
        n -= 1;
    }
    if n == 0 || crate::smp::wake_idle_in(n, cpus, procs()[woken].cpu) || SCHED_WAKEUP_PREEMPT.load(Ordering::Relaxed) == 0 {
        return;
    }
    // ここで走っているものに、いままで待つものがいなかったなら、番の終わりを
    if let Some(i) = cur()
        && !crate::timer::has_turn()
        && rt::prio(&procs()[i]) == 0
    {
        turn_over(&procs()[i]);
    }
    // SCHED_BATCH と SCHED_IDLE は割りこまない
    if matches!(procs()[woken].policy, 3 | 5) {
        return;
    }
    let now = crate::timer::uptime_ns();
    let mut last: Option<(i64, usize)> = None;
    for (cpu, on) in ON_CPU.iter().enumerate().take(crate::smp::online()) {
        let Some(k) = on.load(Ordering::Relaxed).checked_sub(1) else { continue };
        let p = &procs()[k];
        if cpus >> cpu & 1 != 0
            && p.state == State::Running
            && rt::prio(p) == 0
            && let Some(d) = sched::ahead(k, now.saturating_sub(p.charged_at), woken)
            && last.is_none_or(|(m, _)| d > m)
        {
            last = Some((d, cpu));
        }
    }
    if let Some((_, cpu)) = last {
        resched(cpu);
        crate::smp::PREEMPTS.fetch_add(1, Ordering::Relaxed);
    }
}

/// CPU ごとの「何も走らせていないこの CPU が、起こしたものを 1 つ引きうけた」印 (選びなおすまで)
static CLAIMED: [core::sync::atomic::AtomicBool; MAXCPU] = [const { core::sync::atomic::AtomicBool::new(false) }; MAXCPU];

/// タイムスライス (ns)。走りはじめてからこれだけたったら、待つものに順番をゆずる (/proc/sys は sysctl.rs)
pub static SCHED_TIMESLICE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(sched::SLICE);
/// 起こされたものが、走っているものに割りこむか
pub static SCHED_WAKEUP_PREEMPT: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(1);

/// CPU ごとの「EL0 へ戻るときにゆずる」印 (起こされたものを、タイムスライスの終わりまで待たせない)
static RESCHED: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// cpu で走っているものに、EL0 へ戻るときにゆずらせる。もう印がついていれば、頼んだ割り込みがまだ着いていないだけなので、送らない
/// (Linux の resched_curr)
pub fn resched(cpu: usize) {
    if RESCHED.fetch_or(1 << cpu, core::sync::atomic::Ordering::AcqRel) >> cpu & 1 == 0 {
        crate::smp::kick(cpu);
    }
}

/// この CPU にゆずる印がついているか (消さない)
pub fn resched_due() -> bool {
    RESCHED.load(core::sync::atomic::Ordering::Relaxed) >> crate::smp::id() & 1 != 0
}

/// cpu で走っているもの
pub fn on_cpu(cpu: usize) -> Option<&'static Proc> {
    ON_CPU[cpu].load(core::sync::atomic::Ordering::Relaxed).checked_sub(1).map(at_slot)
}

/// この CPU にゆずる印がついていたら消して true (EL0 へ戻る前に見る)
pub fn take_resched() -> bool {
    let bit = 1 << crate::smp::id();
    RESCHED.load(core::sync::atomic::Ordering::Relaxed) & bit != 0 && RESCHED.fetch_and(!bit, core::sync::atomic::Ordering::AcqRel) & bit != 0
}

static POLL: u8 = 0;

/// poll で待っている人が眠る channel。何かの状態が変わったらここを起こす
pub fn poll_chan() -> usize {
    (&raw const POLL) as usize
}

/// pidfd を poll で見張るときの印: どれかのプロセスが終わると起こす
pub fn pidfd_key() -> usize {
    static K: u8 = 0;
    &raw const K as usize
}

/// poll の印ごとの、さいごに起こした順の数 (epoll の ready list に、起こされた順で並べる: Linux の ep_poll_callback)。
/// 印は 1024 の箱に散らす (重なれば、ほかの印の数になって順が少し変わるだけ)
static WAKE_SEQ: [core::sync::atomic::AtomicU64; 1024] = [const { core::sync::atomic::AtomicU64::new(0) }; 1024];
static WAKE_N: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

fn wake_slot(key: usize) -> usize {
    ((key as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 54) as usize
}

/// key がさいごに poll_wake された順の数 (0 はまだ)
pub fn poll_woken_at(key: usize) -> u64 {
    WAKE_SEQ[wake_slot(key)].load(core::sync::atomic::Ordering::Relaxed)
}

/// key (パイプや端末など) が変わった: それを見張って poll で眠っているものだけを起こす。poll で眠るものがいたか
pub fn poll_wake(key: usize) -> bool {
    let n = WAKE_N.fetch_add(1, core::sync::atomic::Ordering::Relaxed) + 1;
    WAKE_SEQ[wake_slot(key)].store(n, core::sync::atomic::Ordering::Relaxed);
    let mut w = Waking::default();
    for k in [ANY, key] {
        for &(_, i) in POLLING.get().range((k, 0)..=(k, NONE)) {
            let p = &procs()[i as usize];
            if let Some(k) = &p.poll_keys {
                k.hit.set(true);
            }
            if p.state == State::Sleeping && p.chan == poll_chan() {
                w.wake(i as usize);
            }
        }
    }
    let woke = w.done() > 0;
    if let Some(f) = POLL_HOOK.val() {
        f(key, n);
    }
    woke
}

/// poll_wake を聞くもの (epoll の見張り: main.rs が epoll.rs の rang を置く)。key と、その順の数
static POLL_HOOK: crate::cell::Early<Option<fn(usize, u64)>> = crate::cell::Early::new(None);

pub fn register_poll_hook(f: fn(usize, u64)) {
    POLL_HOOK.set(Some(f));
}

/// tid のスレッドが chan で眠っていれば起こす (futex: 待つものはみな同じ chan で眠り、起こすものを選ぶ)
pub fn wake_tid(tid: u32, chan: usize) -> bool {
    wake_chan(chan, |p| p.pid == tid) > 0
}

fn kill_proc(p: &mut Proc) {
    if !p.killed {
        (p.killed, p.killed_at) = (true, crate::timer::ticks());
    }
    interrupt(p);
}

fn find(pid: u32) -> Option<&'static mut Proc> {
    by_pid(pid)
}

/// clear_tid に 0 を書いて、それを待つ futex を起こす
fn clear_child_tid(p: &mut Proc) {
    if p.clear_tid != 0 {
        let addr = p.clear_tid;
        p.clear_tid = 0;
        if p.pt().copy_out(addr, &0u32.to_le_bytes()).is_some() {
            crate::futex::wake_exit(addr);
        }
    }
}

/// いまのスレッドだけを終える (exit)。代表スレッドは、ほかのスレッドがみな終わるまで待ってから終わる (park)。戻るのは、もう
/// 殺されているとき (EINTR: 戻る途中の check_killed が終わらせる。ほかのスレッドの execve なら、代表はそのプログラムになる)
pub fn exit(code: i32) -> Result<i64, i64> {
    let p = current();
    if p.killed {
        return Err(-EINTR);
    }
    let status = exited(code);
    // ほかのスレッドがみな終わりはじめていれば、これがプロセスの終わりの値 (Linux の synchronize_group_exit: 最後の
    // スレッドの exit は exit_group と同じ)
    if !p.siblings().any(|t| !t.exiting && t.state != State::Zombie)
        && let Some(l) = find(p.tgid)
    {
        l.group_exit.get_or_insert(status);
    }
    if !p.thread && threads_alive(p.tgid) {
        park(status)?;
    }
    exit_status(status)
}

/// 代表スレッドが先に終わった (pthread_exit): 自分の分だけ片づけて、ほかのスレッドがみな終わるまで眠る。Linux では代表が
/// ゾンビのまま残り、wait と SIGCHLD は最後のスレッドが終わってから (delay_group_leader)。aios は、プロセスのもの (子の
/// 並び、タイマー、アドレス空間、ジョブ制御) を代表の Proc に置いているので、ゾンビにせずに眠らせておく。待つあいだに
/// 殺されたら (exit_group、SIGKILL、ほかのスレッドの execve) EINTR
fn park(status: i32) -> Result<(), i64> {
    exit_begin(status);
    let p = current();
    exit_mm_release(p);
    // fd の表は手放す (Linux の exit_files。/proc/PID/fd は空)。ディレクトリは残す
    let empty = p.files().bare();
    empty.freed(0);
    exit_files(p);
    let empty = Shared::new(empty);
    crate::smp::set_user_files(empty.id());
    p.files = Some(empty);
    crate::file::release_deferred(true);
    // cgroup の frozen は、終わったものを数えない
    enter_frozen(current());
    while threads_alive(current().tgid) && !current().killed {
        let _ = sleep_killable(park_chan(current()));
    }
    let p = current();
    leave_frozen(p, true);
    if p.killed { Err(-EINTR) } else { Ok(()) }
}

/// 先に終わった代表スレッドで、ほかのスレッドの終わりを待っている (/proc では Z)
pub fn parked(p: &Proc) -> bool {
    p.exiting && p.state == State::Sleeping && p.chan == park_chan(p)
}

/// 先に終わった代表スレッドが、ほかのスレッドの終わりを待つところ
fn park_chan(leader: &Proc) -> usize {
    leader as *const Proc as usize + 4
}

/// fd の表をたどるとき、これだけごとに、大きなロックをゆずるか見る
pub const FD_BATCH: usize = 256;

pub fn fd_batch(i: usize) {
    if i % FD_BATCH == FD_BATCH - 1 {
        give_way();
    }
}

/// fd の表を手放す。最後に持っていたなら、閉じる口の FLUSH を小さい番号から (Linux の exit_files の close_files:
/// filp_close の f_op->flush。FUSE。答えは見ない)
fn exit_files(p: &mut Proc) {
    if p.files.as_ref().is_some_and(|f| f.private()) {
        // (写しは 1 つずつ: 終わるときに、大きなものは取らない)
        let n = p.files().fds.len();
        for i in 0..n {
            let f = p.files().fds.get(i).cloned().flatten().map(|e| e.file);
            let _ = crate::sysfile::flush_closed(f.as_ref());
            fd_batch(i);
        }
        // たくさんなら、放すのも、とちゅうで大きなロックをゆずりながら (Linux の close_files の cond_resched)
        for i in (0..n).skip(FD_BATCH) {
            drop(p.files().set(i, None));
            fd_batch(i);
        }
    }
    p.files = None;
    crate::smp::set_user_files(0);
}

/// perf (perf.rs: なくてもよい部分) に知らせること: fork した子 (inherit で数える相手に)、スレッドの終わり (数を
/// まとめる)、exec (enable_on_exec)、prctl の PR_TASK_PERF_EVENTS_DISABLE / ENABLE
pub trait PerfHooks: Sync {
    fn fork(&self, parent: &Proc, child: &mut Proc, thread: bool);
    fn exit(&self, p: &Proc);
    fn exec(&self, p: &Proc);
    fn task_enable(&self, on: bool) -> i64;
    /// サンプリングのもの (PERF_SAMPLING が 0 でないときだけ): ページフォルト (config は PERF_COUNT_SW_PAGE_FAULTS か
    /// MIN か MAJ)、EL0 で鳴った tick、perf のブレークポイントに当たった
    fn sw_event(&self, config: u64, tf: &crate::trap::TrapFrame, addr: u64);
    /// real は tick (でなければ perf が置いた期限だけで鳴った: timer::hr_arm)
    fn tick(&self, tf: &crate::trap::TrapFrame, real: bool);
    fn bp_hit(&self, id: u64, tf: &crate::trap::TrapFrame, addr: u64);
    /// 写した (mmap、実行できるようにした mprotect: PERF_MMAP が 0 でないときだけ)。name は装置の写しの名前
    fn mmap(&self, rec: &crate::vm::MapRec, name: Option<&str>);
    /// CPU の PMU のもの (PERF_HW が 0 でないときだけ): スレッドがこの CPU で走りはじめる / 止まった (カウンタを書く /
    /// 読む: Linux の perf_event_task_sched_in / out)、PMU のあふれの割り込み (user は EL0 で鳴った)
    fn sched_in(&self, p: &Proc);
    fn sched_out(&self, p: &Proc);
    fn pmu_irq(&self, tf: &crate::trap::TrapFrame, user: bool);
}
/// CPU の PMU で数える perf のイベントの数 (0 ならスレッドの切りかえで perf を呼ばない)
pub static PERF_HW: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
/// CPU の PMU の割り込みの番号 (pmu.rs が置く。0 はなし)
pub static PMU_IRQ: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// MMAP の記録をとる perf のイベントの数 (attr.mmap、mmap2、mmap_data)
pub static PERF_MMAP: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// maps の [heap]、[stack]、[vdso] の手がかり (procfs と perf の MMAP の記録)
pub fn map_names(p: &mut Proc) -> crate::vm::MapNames {
    if p.kthread || p.mm.is_none() {
        return crate::vm::MapNames::default();
    }
    let m = p.mm();
    crate::vm::MapNames { start_brk: m.heap_start, brk: m.brk, start_stack: m.start_stack, vdso: m.vdso, vvar: m.vdso.saturating_sub(crate::memlayout::PGSIZE) }
}
/// サンプリングの perf のイベントの数 (0 ならフォルトと tick で perf を呼ばない。ページフォルトはロックなしの道を通らない)
pub static PERF_SAMPLING: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);
static PERF: crate::cell::Early<Option<&'static dyn PerfHooks>> = crate::cell::Early::new(None);

pub fn register_perf(h: &'static dyn PerfHooks) {
    PERF.set(Some(h));
}

pub fn perf() -> Option<&'static dyn PerfHooks> {
    *PERF.get()
}

/// プロセス (スレッドグループ) が終わるときに呼ぶもの (なくてもよい部分が main.rs で置く)
static EXIT_HOOK: crate::cell::Early<Option<fn(u32)>> = crate::cell::Early::new(None);

pub fn register_exit_hook(f: fn(u32)) {
    EXIT_HOOK.set(Some(f));
}

/// いまのプロセスの SEM_UNDO の戻しを、いま足す: IPC の namespace を移ったときと、unshare の CLONE_SYSVSEM (Linux の exit_sem)。ほかの
/// スレッドがいれば、戻しは分けて持っているので、プロセスが終わるときに
pub fn leave_sem() {
    let p = current();
    if let Some(f) = EXIT_HOOK.get().filter(|_| p.siblings().next().is_none()) {
        f(p.tgid);
    }
}

/// fork とスレッドを作る前に、子の入る cgroup の pids.max を見るもの (cgroup.rs の can_fork: main.rs が置く。こえれば
/// EAGAIN。Linux の cgroup_can_fork)
type ForkHook = fn(u64) -> Result<(), i64>;
static FORK_HOOK: crate::cell::Early<Option<ForkHook>> = crate::cell::Early::new(None);

pub fn register_fork_hook(f: ForkHook) {
    FORK_HOOK.set(Some(f));
}

/// cgroup の cpu controller (cgroup.rs: main.rs が register_cpu_hooks で置く)
#[derive(Clone, Copy)]
pub struct CpuHooks {
    /// そのタスクの入る組 (cpu の入れもの。なければ sched::ROOT)
    pub group: fn(&Proc) -> sched::Gid,
    /// そのタスクが使った ns を、cpu.max に (CPU_MAX のときだけ)
    pub spend: fn(&Proc, u64),
    /// 切りかえで外したスレッドの、CPU の番号と走った ns とそのうちカーネルの ns (v1 の cpuacct: CPU_ACCT のときだけ)
    pub charge: fn(&Proc, usize, u64, u64),
}
static CPU_HOOKS: crate::cell::Early<Option<CpuHooks>> = crate::cell::Early::new(None);
/// どこかに cpu.max がある
pub static CPU_MAX: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
/// cpuacct を v1 の木へ移している (なければ切りかえで charge を呼ばない)
pub static CPU_ACCT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

pub fn register_cpu_hooks(h: CpuHooks) {
    CPU_HOOKS.set(Some(h));
}

/// p を、いまの cgroup と、人とセッションの組に (Linux の sched_move_task。cgroup を移った、cpu の入れものができた・なくなった、setsid、
/// uid やユーザーの namespace が変わった)
pub fn regroup(p: &mut Proc) {
    let old = sched::Auto::fit(slot_of(p), &mut p.auto, crate::ns::payer(&p.cred));
    let mut g = CPU_HOOKS.get().map_or(sched::ROOT, |h| (h.group)(p));
    if g == sched::ROOT && sched::AUTO.load(core::sync::atomic::Ordering::Relaxed) {
        g = p.auto.as_ref().map_or(sched::ROOT, |a| a.g);
    }
    sched::enter(slot_of(p), g);
    drop(old);
}

pub fn regroup_all() {
    live().for_each(regroup);
}

/// sched.rs が、スロット i のスレッドの順番と、走ってよい CPU を見る
pub fn sched_ent(i: usize) -> &'static mut sched::Ent {
    &mut procs()[i].se
}

/// p の nice か policy が変わった
pub fn weight_changed(p: &Proc) {
    sched::moved(slot_of(p));
}

pub fn rt_ent(i: usize) -> &'static mut Rt {
    &mut procs()[i].rt
}

pub fn sched_cpus(i: usize) -> u64 {
    let p = &procs()[i];
    match p.affinity & !p.shun {
        0 => p.affinity,
        m => m,
    }
}

pub fn at_slot(i: usize) -> &'static Proc {
    &procs()[i]
}

/// f に合うスレッドを走らせている CPU に、ゆずらせる (cpu.max で止めた cgroup のもの: EL0 へ戻るときに)
pub fn resched_running(f: impl Fn(&Proc) -> bool) {
    for cpu in 0..crate::smp::online() {
        if on_cpu(cpu).is_some_and(&f) {
            resched(cpu);
        }
    }
}

/// 止めていたものが走れるようになった (cpu.max をといた): 走れるものがいれば、眠っている CPU を起こす
pub fn kick_runnable() {
    let (n, cpus) = sched::queued();
    if n > 0 {
        crate::smp::wake_idle_in(n, cpus, 0);
    }
}

/// タスクが cgroup に入った・出た (fork、exit) か、凍った・とけた: cgroup.rs の changed (cgroup.events の populated と
/// frozen を見なおして知らせる: main.rs が置く)。根の cgroup のものは何もしない (根には cgroup.events がない)
static CG_CHANGED: crate::cell::Early<Option<fn(u64)>> = crate::cell::Early::new(None);

pub fn register_cgroup_changed(f: fn(u64)) {
    CG_CHANGED.set(Some(f));
}

fn cgroup_changed(id: u64) {
    if id != crate::ns::CGROUP_ROOT
        && let Some(f) = *CG_CHANGED.get()
    {
        f(id);
    }
}

/// cgroup の pids で数えるタスク (Linux の pids_release までのもの): 片づけていないゾンビの代表はまだ数え、終わった
/// スレッドと、親を待たずに片づくゾンビ (autoreap) は数えない。カーネルのスレッドは根にいるので数えない
pub fn pids_counted(p: &Proc) -> bool {
    match p.state {
        State::Unused => false,
        State::Zombie => !p.thread && !p.autoreap && !p.kthread,
        _ => !p.kthread,
    }
}

/// PTRACE_O_SUSPEND_SECCOMP (Linux の PT_SUSPEND_SECCOMP): tracer がこの印で SEIZE か SETOPTIONS したあいだ、seccomp を見ない
pub const PT_SUSPEND_SECCOMP: u32 = 0x20_0000;

impl Proc {
    /// seccomp を止められているか (ptrace されていて PTRACE_O_SUSPEND_SECCOMP: Linux の __secure_computing)
    pub fn seccomp_suspended(&self) -> bool {
        self.ptracer != 0 && self.pt_opts & PT_SUSPEND_SECCOMP != 0
    }
}

/// スレッドの終わりのはじめ (Linux の do_exit のはじめ): tracer、perf、監査に知らせ、もうシグナルを受けない。代表が park して
/// いたなら、もうすんでいる
fn exit_begin(status: i32) {
    let p = current();
    if p.exiting {
        return;
    }
    // PTRACE_O_TRACEEXIT: 終わる前に PTRACE_EVENT_EXIT で止まる (値は wait の status。SIGKILL なら止まらない)
    if p.ptracer != 0 && p.pt_opts & 0x40 != 0 {
        crate::signal::ptrace_event(6, status as u64);
    }
    let p = current();
    crate::debug::trace_exit(p.pid, status as i64);
    // perf: このスレッドの数をまとめる (Linux の perf_event_exit_task)
    if let Some(h) = perf() {
        h.exit(p);
    }
    // 監査: exit や exit_group の中なら、その記録 (__audit_free)
    if p.audit.is_some() {
        crate::security::audit_free();
    }
    crate::signal::exiting(p);
}

/// アドレス空間を離れる前に: 持ったまま終わる robust futex に OWNER_DIED (Linux の futex_exit_release は mm_release の
/// clear_child_tid より先)、pthread_join と vfork で待つものを起こす
fn exit_mm_release(p: &mut Proc) {
    crate::futex::exit_robust_list();
    clear_child_tid(p);
    crate::futex::exit(p.pid);
    vfork_done(p);
    crate::rseq::reset(p);
}

fn exit_status(status: i32) -> ! {
    exit_begin(status);
    let p = current();
    crate::vfs::throttle_exit(p);
    if !p.thread {
        ptrace_exit(p.tgid);
    }
    exit_mm_release(p);
    if p.thread {
        // 使った時間は代表スレッドに持たせる
        let t = core::mem::take(&mut p.utime);
        let (c, s) = (cpu_ns(p), sys_ns(p));
        (p.cpu_ns, p.ran_at, p.sys_ns, p.kern_at) = (0, 0, 0, 0);
        let ru = thread_ru(p);
        if let Some(m) = p.mm.as_ref() {
            keep_maxrss(p, m);
        }
        let io = p.ioac.get();
        p.ioac = IoAc::new();
        if let Some(l) = find(p.tgid) {
            l.utime += t;
            l.cpu_dead_ns += c;
            l.sys_dead_ns += s;
            for k in 0..7 {
                l.ioac_dead[k] += io[k];
            }
            l.ru_dead.add(&ru);
        }
        let p = current();
        exit_files(p);
        // アドレス空間も、ここで離れる (Linux の exit_mm)。さいごのスレッドなら、写しで書いたものを書き出すのに眠ることがある。前は
        // スケジューラがスロットを空けるときまで持っていて、ページで持たないファイルシステム (FUSE、vfat、小さなブロックの ext4) の
        // 書き出しが、いまのプロセスのないところで始まり、カーネルが panic した
        drop_mm(p);
        uncharge_kstack(p);
        p.xstatus = find(p.tgid).and_then(|l| l.group_exit).unwrap_or(status);
        // ptrace されていれば、終わりを tracer に知らせ、受けとるまでゾンビで残る (Linux の exit_notify。tracer が SIGCHLD を
        // 無視していれば残らない)
        if p.ptracer != 0 {
            match tracer_of(p).filter(|t| !crate::signal::parent_reaps_automatically(t)) {
                Some(t) => {
                    sigchld(p, t, crate::signal::SIGCHLD);
                    wakeup(t as *mut Proc as usize);
                }
                None => p.ptracer = 0,
            }
        }
        p.state = State::Zombie;
        recount(p);
        // cgroup から出た (最後の 1 つなら cgroup.events の populated が 0 に)
        cgroup_changed(p.cgroup);
        thread_gone(p.tgid);
        sched();
        unreachable!("zombie thread ran");
    }
    // 代表スレッド: 残りのスレッドも止める
    for t in p.siblings() {
        kill_proc(t);
    }
    // プロセスが終わるときのもの (System V のセマフォの SEM_UNDO: sem.rs。Linux の exit_sem)
    if let Some(f) = *EXIT_HOOK.get() {
        f(p.tgid);
    }
    if p.tgid == 1 {
        panic!("init exited with status {}", status);
    }
    // PID の namespace の 1 番の子は、さいごにいっしょに終わる (zap_pid_ns)
    let ns_init = crate::ns::init_of(p).cloned();
    let _p = crate::debug::span("proc:exit_kids");
    if ns_init.is_none() {
        reparent_kids(slot_of(p));
    }
    drop(_p);
    let _p = crate::debug::span("proc:exit_files");
    exit_files(p);
    // 片づけに時間がかかるもの (消したファイル、外したマウント) があれば眠るので、/proc が見る空の表を
    if crate::vfs::untidy() {
        p.files = Some(empty_files());
    }
    crate::file::release_deferred(true);
    p.files = None;
    p.timers.clear();
    drop(_p);
    // アドレス空間はここで捨てる (Linux の exit_mm と同じ)。前は親が wait するまでゾンビが持っていたので、OOM で
    // 殺したものが終わっても、親が片付けるまでメモリが戻らず、そのあいだに次のものまで殺していた。ゾンビの
    // /proc/PID/stat と status の大きさは 0 になる (Linux と同じ)。外してから捨てる (exec と同じ。もうユーザーの
    // アドレスには触らない)。ほかのスレッドがまだ使っていれば、捨てるのは最後のスレッド。自分だけの表なら、ページを
    // 返すのは、この CPU が大きなロックを放してから (vm::PageTable::release_deferred)
    let _p = crate::debug::span("proc:exit_mm");
    if let Some(m) = p.mm.as_ref() {
        keep_maxrss(p, m);
    }
    drop_mm(p);
    drop(_p);
    if let Some(v) = ns_init {
        zap_pid_ns(p, &v);
    }
    let _p = crate::debug::span("proc:exit_notify");
    p.xstatus = p.group_exit.unwrap_or(status);
    uncharge_kstack(p);
    p.state = State::Zombie;
    cgroup_changed(p.cgroup);
    // 親に知らせるのは、ほかのスレッドがみな終わってから (Linux の exit_notify の thread_group_empty)。残っていれば、
    // 最後に終わるスレッドが知らせる
    if !threads_alive(p.tgid) {
        notify_exit(p);
    }
    drop(_p);
    sched();
    unreachable!("zombie ran");
}

/// PID の namespace v の 1 番 p が終わる (Linux の zap_pid_ns_processes): 中には、もうプロセスを作れなくし、のこりをみな SIGKILL で
/// 終わらせ、みな終わるまで待つ。1 番が wait で返ったときには、中のものはだれも動いていない。aios がえらんだちがい: 外から setns で
/// 入った人の子のゾンビは待たない (Linux はその親が wait するまで待つので、しないと 1 番も終われない)。前はシグナルを送るだけで待たず、親が片づけたあとも中のプロセスが動いていることがあった
fn zap_pid_ns(p: &mut Proc, v: &alloc::rc::Rc<crate::ns::Pid>) {
    // 眠って待つあいだ、/proc などがアドレス空間と fd の表を見ても止まらないように、空のものを
    p.files = Some(empty_files());
    p.mm = empty_mm();
    if p.mm.is_none() {
        // メモリがない: 待たずに SIGKILL だけ
        p.files = None;
    }
    let wait = p.mm.is_some();
    p.zapping = true;
    while wait && threads_alive(p.tgid) {
        sleep_nointr(park_chan(p));
    }
    v.close();
    crate::signal::ignore_chld(p);
    let inside = Some(v.clone());
    let others = || live().filter(|q| q.tgid != p.tgid && crate::ns::nr_in(q, &inside).is_some());
    for tgid in others().filter(|q| q.is_leader() && q.state != State::Zombie).map(|q| q.tgid).collect::<Vec<_>>() {
        kill_group(tgid, crate::signal::SIGKILL);
    }
    while wait {
        // もう終わっていた子 (これから終わるものは、SIGCHLD を無視しているのでひとりでに片づく)
        let dead: Vec<u32> = children_of(p);
        for c in dead {
            if let Some(c) = find_any(c).filter(|c| c.state == State::Zombie && c.ptracer == 0 && !threads_alive(c.tgid)) {
                free_slot(c);
            }
        }
        if others().all(|q| q.state == State::Zombie) {
            break;
        }
        sleep_nointr(p as *const Proc as usize);
    }
    if v.reboot() != 0 {
        p.group_exit = Some(v.reboot());
    }
    crate::vm::deactivate();
    crate::smp::set_user_pt(0);
    (p.mm, p.files) = (None, None);
}

/// wait で待っている (か、PID の namespace がからになるのを待っている) プロセス tgid を起こす
pub fn wake_parent(tgid: u32) {
    if let Some(p) = find(tgid) {
        wakeup(p as *mut Proc as usize);
    }
}

/// アドレス空間を捨てる (exit で。もうユーザーのアドレスにはさわらない)
fn drop_mm(p: &mut Proc) {
    crate::vm::deactivate();
    if p.mm.as_ref().filter(|m| m.private()).is_some_and(|m| !m.get().pt.release_deferred())
        && let Some(empty) = empty_mm()
    {
        // 写したファイルのページを返す (書き戻しに眠り、たくさんならゆずる): /proc などが見ても止まらないように、空のものに入れかえて
        let old = p.mm.replace(empty);
        crate::smp::set_user_pt(0);
        p.files = Some(empty_files());
        if let Some(m) = &old {
            m.get().pt.release_slowly();
        }
        drop(old);
        crate::vfs::tidy();
        p.files = None;
    }
    p.mm = None;
    crate::smp::set_user_pt(0);
    crate::vfs::leave_later();
}

/// 空のアドレス空間 (カーネルのスレッドと、終わるところで待つもの)
fn empty_mm() -> Option<Shared<Mm>> {
    let pt = PageTable::new()?;
    Some(Mm::shared(Mm { walked: 0, id: mm_id(), pt, heap_start: 0, brk: 0, start_stack: 0, vdso: 0, mmap_next: crate::aslr::MMAP, exe: Rc::new(Spot::root()), exe_id: (0, 0), args: (0, 0, 0), dumpable: 1, user_ns: crate::ns::INIT_USER, auxv: Vec::new(), thp_disable: 0, mdwe: 0, def_lock: 0, membarrier: AtomicU32::new(0), cids: 0, peak_vm: 0, coredump_filter: COREDUMP_FILTER_DEFAULT, files: Vec::new() }))
}

/// 空の fd の表
fn empty_files() -> Shared<Files> {
    Shared::new(Files { fds: Vec::new(), low: Seen::default(), cwd: Chair::root(), root_ino: None, cwd_ino: None, cwd_seen: Seen::default(), root: Chair::root(), nofile: NOFILE_SOFT, umask: 0o022, gate: Gate::default(), shelf: Default::default(), posix_locked: false, walked: 0 })
}

/// tgid のプロセスに、まだ終わっていない (ゾンビでない) スレッドが代表のほかにいるか (Linux の !thread_group_empty)。
/// ディスクを待っているスレッドは、SIGKILL のあとも待ち終わるまで終われず、ファイルとアドレス空間 (GPU のメモリも) を
/// 持っている。代表が先に終わっても、それがいなくなるまでは、親に終わったと知らせず、wait でも片づけさせない (Linux の
/// delay_group_leader)。前はすぐ知らせていたので、aiwm を起こしなおしたとき、前のゲームが GPU のメモリを持ったまま
/// 次のゲームが始まって、足りずに落ちた
///
/// 終わりを tracer がまだ受けとっていないスレッドも、いるものとして数える (Linux と同じ: release_task まで)
fn threads_alive(tgid: u32) -> bool {
    group(tgid).any(|q| q.thread && (q.state != State::Zombie || q.ptracer != 0))
}

/// tgid のスレッドが 1 つ終わった (tracer が受けとった): 代表が先に終わっていて、これが最後のスレッドなら、代表の終わりを
/// いま親に。待っている代表 (park) は起こす
fn thread_gone(tgid: u32) {
    if let Some(l) = find_leader_any(tgid).filter(|l| l.state == State::Zombie || l.exiting)
        && !threads_alive(tgid)
    {
        if l.state == State::Zombie {
            notify_exit(l);
        } else {
            wakeup(park_chan(l));
        }
    }
}

/// 終わった代表 p (ゾンビ) を、親 (親でない tracer がいれば、先に tracer だけ) と、pidfd を見張るものに知らせる。代表の
/// 終わりか、代表が先に終わっていたときは最後のスレッドの終わりから (Linux の release_task の do_notify_parent)
fn notify_exit(p: &mut Proc) {
    // pidfd を poll / epoll しているもの (印は pidfd_key。印なしで眠っているものも起きる)
    poll_wake(pidfd_key());
    // tracer が受けとってから (か離してから)、親に知らせる (Linux の exit_notify は tsk->parent (tracer) だけに。wait)
    if p.ptracer != 0 && p.ptracer != p.ppid {
        if let Some(t) = tracer_of(p) {
            sigchld(p, t, crate::signal::SIGCHLD);
            wakeup(t as *mut Proc as usize);
            return;
        }
        p.ptracer = 0;
    }
    // 親は子の並びのつなぎから (表を探さない)。init を起こすのは、ゾンビの子をわたしたときだけ (reparent_kids)
    let parent = match p.sib.parent {
        NONE => find(p.ppid),
        s => Some(&mut procs()[s as usize]),
    };
    if let Some(parent) = parent {
        let sig = exit_signal(p, parent);
        if p.ptracer == 0 && (p.self_reap || sig == crate::signal::SIGCHLD && crate::signal::parent_reaps_automatically(parent)) {
            p.autoreap = true;
            recount(p);
        } else {
            sigchld(p, parent, sig);
        }
        wakeup(parent as *mut Proc as usize);
    }
}

/// p の tracer (の代表スレッド)。終わるところなら None
fn tracer_of(p: &Proc) -> Option<&'static mut Proc> {
    find_leader(p.ptracer).filter(|t| may_trace(t))
}

/// 代表 t のプロセスは、まだ tracer になれるか。終わるところ (tracee を離した ptrace_exit のあと) なら、つないでも離す人が
/// いないので、だれも wait できないゾンビが残る
pub fn may_trace(t: &Proc) -> bool {
    !t.exiting || parked(t)
}

/// 終わった tracee t (ゾンビ) から tracer が離れた (終わりを受けとったか、tracer が終わる)。代表なら本当の親に知らせ、
/// スレッドなら片づける (Linux の wait_task_zombie の EXIT_TRACE と __ptrace_detach)
fn untrace_zombie(t: &mut Proc) {
    t.ptracer = 0;
    let tgid = t.tgid;
    if t.thread {
        free_slot(t);
        thread_gone(tgid);
    } else if !threads_alive(tgid) {
        notify_exit(t);
        if t.autoreap {
            free_slot(t);
        }
    }
}

/// スレッドグループ全体を終える。もう殺されていれば EINTR (exit と同じ。ほかのスレッドの execve を止めない: Linux の
/// do_group_exit も、group_exec_task があれば自分だけ終わる)
pub fn exit_group(code: i32) -> Result<i64, i64> {
    if current().killed {
        return Err(-EINTR);
    }
    group_exit_status(exited(code))
}

/// シグナルで終わる (既定の動作)
pub fn die(sig: i32) -> ! {
    group_exit_status(sig & 0x7f)
}

fn group_exit_status(status: i32) -> ! {
    let p = current();
    // 印は、スレッドが代表だけのときも (Linux の do_group_exit の SIGNAL_GROUP_EXIT: process_mrelease が見る)
    if let Some(leader) = find(p.tgid) {
        leader.group_exit.get_or_insert(status);
    }
    if p.thread {
        if let Some(leader) = find(p.tgid) {
            kill_proc(leader);
        }
        for t in p.siblings() {
            kill_proc(t);
        }
    }
    exit_status(status)
}

/// EL0 へ戻る前に: 終わるように言われていたら終わる
/// ユーザーへ戻るたびに通る。殺されていなければ (ふだん) 見るだけ
#[inline]
pub fn check_killed() {
    if current().killed {
        killed_now();
    }
}

#[cold]
fn killed_now() {
    let p = current();
    // 他のスレッドが execve した: このスレッド (代表) がそのプログラムになって続ける (SIGKILL が来ていなければ)
    if let Some(t) = p.exec_takeover.take().filter(|_| p.group_exit.is_none()) {
        p.killed = false;
        p.no_restart = true;
        let t = *t;
        // 呼んだスレッドのものを (de_thread)
        p.exiting = false;
        p.sigwait = 0;
        p.saved_mask = None;
        (p.sig_mask, p.sig_pending) = (t.sig_mask, t.sig_pending);
        p.sig_info.copy_from_slice(&t.sig_info);
        p.sig_more.retain(|e| e.0);
        p.sig_more.extend(t.sig_more);
        p.cred = t.cred;
        let old = rt::prio(p);
        (p.nice, p.affinity, p.policy, p.rt_priority) = (t.nice, t.affinity, t.policy, t.rt_priority);
        rt::changed(p, old);
        weight_changed(p);
        regroup(p);
        (p.slice_ns, p.reset_on_fork) = (t.slice_ns, t.reset_on_fork);
        (p.personality, p.timer_slack_ns, p.default_slack_ns, p.mce_kill) = (t.personality, t.timer_slack_ns, t.default_slack_ns, t.mce_kill);
        (p.ptracer, p.pt_opts, p.pt_seized, p.pt_syscall) = (t.ptracer, t.pt_opts, t.pt_seized, t.pt_syscall);
        (p.pt_interrupt, p.pt_sysemu, p.pt_event) = (false, false, None);
        p.stop_step();
        p.sync_cred_work();
        if t.files.as_ref().map(|f| f.id()) != p.files.as_ref().map(|f| f.id()) {
            exit_files(p);
            p.files = t.files;
        }
        finish_exec(p, t.img, &t.comm);
        exec_notify(t.tid);
        if let Some((ev, msg)) = current().pt_event.take() {
            crate::signal::ptrace_event(ev, msg);
        }
        return;
    }
    // (スレッドの値を見るのは tracer だけ: exit_status が group_exit にする)
    let status = if p.thread { 0 } else { p.group_exit.unwrap_or(SIGKILL) };
    exit_status(status);
}

pub const CLONE_VM: u64 = 0x0000_0100;
const CLONE_FILES: u64 = 0x0000_0400;
pub const CLONE_VFORK: u64 = 0x0000_4000;
const CLONE_SIGHAND: u64 = 0x0000_0800;
/// 親を、いまのプロセスの親と同じに (兄弟を作る)
const CLONE_PARENT: u64 = 0x0000_8000;
const CLONE_FS: u64 = 0x0000_0200;
/// ここから clone3 だけのもの: ハンドラを既定に戻した子、ひとりでに片づく子、no_new_privs の子、pidfd を閉じると終わる子、
/// 根のマウントだけのマウントの namespace
pub const CLONE_CLEAR_SIGHAND: u64 = 1 << 32;
pub const CLONE_AUTOREAP: u64 = 1 << 34;
pub const CLONE_NNP: u64 = 1 << 35;
pub const CLONE_PIDFD_AUTOKILL: u64 = 1 << 36;
pub const CLONE_EMPTY_MNTNS: u64 = 1 << 37;
const CLONE_THREAD: u64 = 0x0001_0000;
const CLONE_SETTLS: u64 = 0x0008_0000;
const CLONE_PARENT_SETTID: u64 = 0x0010_0000;
const CLONE_CHILD_CLEARTID: u64 = 0x0020_0000;
const CLONE_CHILD_SETTID: u64 = 0x0100_0000;

/// fork / スレッド作成。CLONE_THREAD でない CLONE_VM (vfork) はアドレス空間をコピーする
/// unshare: 自分のものを分ける。CLONE_NEW* (ns.rs) と CLONE_FILES (ファイルの表)。CLONE_FS はもう分かれているので何もしない
pub fn unshare(flags: u64) -> Result<i64, i64> {
    const CLONE_SYSVSEM: u64 = 0x0004_0000;
    /// 根のマウントだけのマウントの namespace に (clone の CLONE_PARENT_SETTID と同じ値)
    const UNSHARE_EMPTY_MNTNS: u64 = 0x0010_0000;
    if flags & !(crate::ns::SUPPORTED | CLONE_FILES | CLONE_FS | CLONE_SYSVSEM | UNSHARE_EMPTY_MNTNS) != 0 {
        return Err(-22);
    }
    let p = current();
    let empty = flags & UNSHARE_EMPTY_MNTNS != 0;
    let flags = if empty { flags | crate::ns::CLONE_NEWNS | CLONE_EMPTY_MNTNS } else { flags };
    // cwd と根を / にするので、fd の表 (cwd と根もここ) をほかと分けていてはだめ (setns と同じ)
    if empty && flags & CLONE_FILES == 0 && !p.files.as_ref().is_some_and(|f| f.private()) {
        return Err(crate::why::inval());
    }
    // しくじったら何も変えない (ユーザーの namespace だけ作って、ほかで EPERM のときも)
    let mut cred = p.cred.clone();
    crate::ns::renew(&mut cred, flags)?;
    p.cred = cred;
    p.sync_cred_work();
    regroup(p);
    if flags & CLONE_FILES != 0 {
        p.own_files()?;
    }
    if empty {
        p.files().set_root(String::new(), None);
        p.files().set_cwd(String::new());
    } else if flags & crate::ns::CLONE_NEWNS != 0
        && p.files.as_ref().is_some_and(|f| f.private())
        && let Some(ns) = &p.cred.ns.mnt
    {
        p.files().follow(ns);
    }
    if flags & (CLONE_SYSVSEM | crate::ns::CLONE_NEWIPC) != 0 {
        leave_sem();
    }
    Ok(0)
}

/// p のプロセスの終わりのシグナル (代表のもの)
fn leader_exit_signal(p: &Proc) -> u8 {
    find(p.tgid).map_or(p.exit_signal, |l| l.exit_signal)
}

/// cgroup は clone3 の CLONE_INTO_CGROUP の行き先 (cgroup.rs がたしかめた番号と、そこが凍っているか。None なら親と同じ)
pub fn clone(flags: u64, stack: usize, ptid: usize, tls: u64, ctid: usize, cgroup: Option<(u64, bool)>, pidfd: Option<usize>) -> Result<u32, i64> {
    const EAGAIN: i64 = 11;
    const ENOMEM: i64 = 12;
    let thread = flags & CLONE_THREAD != 0;
    if thread && flags & CLONE_VM == 0 {
        return Err(crate::why::inval());
    }
    let parent = current();
    // 根と cwd を、ちがう namespace のものと分けることはできない
    let flags = if flags & CLONE_EMPTY_MNTNS != 0 { flags | crate::ns::CLONE_NEWNS } else { flags };
    if flags & CLONE_FS != 0 && flags & (crate::ns::CLONE_NEWNS | crate::ns::CLONE_NEWUSER) != 0 {
        return Err(crate::why::inval());
    }
    // スレッドはシグナルのハンドラも、ハンドラを分けるものはメモリも分ける
    if (thread && flags & CLONE_SIGHAND == 0) || (flags & CLONE_SIGHAND != 0 && flags & CLONE_VM == 0) {
        return Err(crate::why::inval());
    }
    // CLONE_NEW*: 子の namespace を新しく (ns.rs。スレッドには作れない)
    if thread && flags & crate::ns::SUPPORTED != 0 {
        return Err(crate::why::inval());
    }
    // init と PID の namespace の 1 番の兄弟は作れない (木が 2 つになる: Linux の copy_process の SIGNAL_UNKILLABLE)
    if flags & CLONE_PARENT != 0 && crate::ns::unkillable(parent) {
        return Err(crate::why::inval());
    }
    // これから作る子の PID の namespace が自分のとちがえば、スレッドは作れない
    if thread && !crate::ns::same_pid_ns(&parent.cred.ns.pid, &parent.pid_ns) {
        return Err(crate::why::inval());
    }
    let sibling = flags & CLONE_PARENT != 0;
    let has = |f: u64| flags & f != 0;
    // ひとりでに片づくものは、親に知らせるシグナルを持たず、自分の兄弟も作れない (片づく人がいない)
    if has(CLONE_AUTOREAP) && (thread || sibling || has(0xff)) || sibling && find(parent.tgid).is_some_and(|l| l.self_reap) {
        return Err(crate::why::inval());
    }
    if has(CLONE_NNP) && thread {
        return Err(crate::why::inval());
    }
    // pidfd を閉じると終わるもの: 特権を増やせない子 (CLONE_NNP) でなければ、CAP_SYS_ADMIN で
    if has(CLONE_PIDFD_AUTOKILL) {
        if pidfd.is_none() || !has(CLONE_AUTOREAP) || thread {
            return Err(crate::why::inval());
        }
        if !has(CLONE_NNP) && !crate::ns::ns_capable(&parent.cred, parent.cred.ns.user_id(), crate::cred::CAP_SYS_ADMIN) {
            return Err(-1);
        }
    }
    // cwd と根を / にするので、fd の表 (cwd と根もここ) を分けるものとはいっしょにできない
    if has(CLONE_EMPTY_MNTNS) && has(CLONE_FILES) {
        return Err(crate::why::inval());
    }
    let mut cred = parent.cred.clone();
    crate::ns::renew(&mut cred, flags)?;
    // RLIMIT_NPROC (Linux の copy_process): 同じ本当の uid のタスク (スレッドも、ゾンビも) が上限に来ていれば EAGAIN。
    // root と CAP_SYS_RESOURCE、CAP_SYS_ADMIN はこえてよい
    let nproc = rlimit(parent, RLIMIT_NPROC)[0];
    // (タスクがぜんぶで上限より少なければ、数えるまでもない)
    if LIVE.get().n as u64 >= nproc
        && parent.cred.uid != 0
        && !parent.cred.capable(crate::cred::CAP_SYS_RESOURCE)
        && !parent.cred.capable(crate::cred::CAP_SYS_ADMIN)
    {
        let uid = parent.cred.uid;
        if live().filter(|t| !t.kthread && t.cred.uid == uid).count() as u64 >= nproc {
            return Err(-EAGAIN);
        }
    }
    crate::ns::may_fork(&cred.ns.pid)?;
    // cgroup の pids.max (子の入る cgroup から上。こえれば EAGAIN: 重いもの (ページ表の写し) を作る前に)
    if let Some(f) = *FORK_HOOK.get() {
        f(cgroup.map_or(parent.cgroup, |c| c.0))?;
    }
    // CLONE_VM: スレッドでなくても同じアドレス空間 (vfork と glibc の posix_spawn は、子が exec するまで親のメモリで
    // 動き、exec できなかったわけをそこに書いて知らせる)。子が exec すれば新しいものに切りかわる
    let mm = if flags & CLONE_VM != 0 {
        parent.mm.clone().unwrap()
    } else {
        parent.mm().pt.settled()?;
        let _p = crate::debug::span("proc:fork_pt");
        let pre = parent.prefork.take();
        let m = parent.mm();
        let pt = match pre {
            Some(pre) => m.pt.fork_from(pre),
            None => m.pt.fork(),
        };
        let pt = pt.ok_or(-ENOMEM)?;
        Mm::shared(Mm { walked: 0, id: mm_id(), pt, heap_start: m.heap_start, brk: m.brk, start_stack: m.start_stack, vdso: m.vdso, mmap_next: m.mmap_next, exe: m.exe.clone(), exe_id: m.exe_id, args: m.args, dumpable: m.dumpable, user_ns: m.user_ns, auxv: m.auxv.clone(), thp_disable: m.thp_disable, mdwe: m.mdwe_child(), def_lock: 0, membarrier: AtomicU32::new(m.membarrier.load(core::sync::atomic::Ordering::Relaxed)), cids: 0, peak_vm: m.peak_vm, coredump_filter: m.coredump_filter, files: m.files.clone() })
    };
    let files = if flags & CLONE_FILES != 0 {
        parent.files.clone().unwrap()
    } else {
        let _p = crate::debug::span("proc:fork_files");
        let mut f = parent.files().copy(parent.files.as_ref().is_some_and(|f| f.private()))?;
        if has(CLONE_EMPTY_MNTNS) {
            (f.root, f.root_ino, f.cwd, f.cwd_ino) = (Chair::root(), None, Chair::root(), None);
            f.cwd_seen.set(0);
        } else if has(crate::ns::CLONE_NEWNS)
            && let Some(ns) = &cred.ns.mnt
        {
            f.follow(ns);
        }
        Shared::new(f)
    };
    // pidfd は子を作る前に (Linux の copy_process の pidfd_prepare と put_user): fd がいっぱい (EMFILE) か、書けない場所
    // (EFAULT) なら子を作らない。番号は子ができてから入れる。表とメモリは写したあとなので、子のほうには見えない
    // (CLONE_FILES、CLONE_VM なら同じもの)
    let pidfd = match pidfd {
        Some(at) => {
            let f = crate::file::new(crate::file::Kind::PidFd(0), crate::file::O_RDWR | if thread { crate::file::PIDFD_THREAD } else { 0 } | if has(CLONE_PIDFD_AUTOKILL) { crate::file::PIDFD_AUTOKILL } else { 0 });
            let fd = parent.files().add(f.clone(), true, 0)?;
            if parent.pt().copy_out(at, &(fd as i32).to_le_bytes()).is_none() {
                parent.files().set(fd, None);
                return Err(-14);
            }
            Some((fd, f))
        }
        None => None,
    };
    let _p = crate::debug::span("proc:fork_slot");
    let born = || {
        // 上で眠っているあいだに SIGKILL が来ていれば、生まれない (Linux の copy_process の fatal_signal_pending)。ここから子が
        // みなに見えるまでは眠らない (見えないうちに来た SIGKILL や freeze や tracer の終わりを、子が受けそこなわないように)
        if current().killed {
            return Err(-EINTR);
        }
        // 1 番が終わった PID の namespace なら ENOMEM (Linux の alloc_pid)
        crate::ns::may_fork(&cred.ns.pid)?;
        alloc_proc()
    };
    let child = match born() {
        Ok(c) => c,
        Err(e) => {
            if let Some((fd, _)) = pidfd {
                parent.files().set(fd, None);
            }
            return Err(e);
        }
    };
    if let Some((_, f)) = &pidfd {
        crate::pidfd::opened(child.pid);
        f.borrow_mut().kind = crate::file::Kind::PidFd(child.pid);
    }
    child.mm = Some(mm);
    child.files = Some(files);
    child.sigacts = if flags & CLONE_SIGHAND != 0 {
        parent.sigacts.clone()
    } else {
        parent.sigacts.as_ref().map(|t| if has(CLONE_CLEAR_SIGHAND) { crate::signal::flushed_table(t) } else { crate::signal::copy_table(t) })
    };
    child.sig_mask = parent.sig_mask;
    child.sid = parent.sid;
    if !thread {
        child.altstack = parent.altstack;
    }
    // PID の namespace: 親がこれから作る子のもの (unshare / CLONE_NEWPID。スレッドなら自分のと同じ)
    child.thread = thread;
    LIVE.get().leaders -= thread as usize;
    child.join_pgrp(parent.pgid);
    crate::ns::number(child, cred.ns.pid.clone());
    child.cred = cred;
    child.cred.no_new_privs |= has(CLONE_NNP);
    child.self_reap = has(CLONE_AUTOREAP);
    child.sync_cred_work();
    child.comm = parent.comm;
    child.spec_ssb = parent.spec_ssb;
    // 凍っている cgroup で生まれた子は、はじめから凍る (Linux の cgroup_post_fork の CGRP_FREEZE)
    let (cg, freezing) = cgroup.unwrap_or((parent.cgroup, parent.freezing));
    child.join_cgroup(cg);
    child.freezing = freezing;
    child.frozen = false;
    child.cg1 = parent.cg1.clone();
    // memory の入れものは親のもの (CLONE_INTO_CGROUP ならそこのもの)
    child.memcg = if cgroup.is_some() { crate::memcg::of_cgroup(child.cgroup) } else { parent.memcg };
    child.memcg_high = 0;
    child.iocg = if cgroup.is_some() { crate::blkcg::of_cgroup(child.cgroup) } else { parent.iocg };
    (child.io_until, child.io_paid) = (0, false);
    // rlimit と oom_score_adj はプロセスが受けつぐ (Linux の copy_signal)。スレッドは代表のものを使う
    if !thread {
        let l = if parent.thread { find_leader_any(parent.tgid) } else { None };
        let l: &Proc = match l {
            Some(l) => l,
            None => parent,
        };
        child.rlim = l.rlim.clone();
        child.oom_score_adj = l.oom_score_adj;
        child.oom_score_adj_min = l.oom_score_adj_min;
    }
    (child.fsize_max, child.mem_limited) = (parent.fsize_max, parent.mem_limited);
    // personality とタイマーのゆとりはスレッドごと (copy_process: ゆとりの既定は親のいまの値)。PDEATHSIG は受けつがない
    child.mce_kill = parent.mce_kill;
    child.personality = parent.personality;
    // nice と決まりは受けつぐ。SCHED_RESET_ON_FORK なら、実時間は SCHED_OTHER に、負の nice は 0 に、slice は既定に
    // (Linux の sched_fork)
    child.nice = parent.nice;
    child.affinity = parent.affinity;
    child.auto = parent.auto.clone();
    sched::forked(slot_of(parent), slot_of(child));
    child.policy = parent.policy;
    child.rt_priority = parent.rt_priority;
    child.slice_ns = parent.slice_ns;
    child.reset_on_fork = false;
    if parent.reset_on_fork {
        if matches!(parent.policy, 1 | 2 | 6) {
            child.policy = 0;
            child.nice = 0;
            child.rt_priority = 0;
        } else if parent.nice < 0 {
            child.nice = 0;
        }
        child.slice_ns = 0;
    }
    child.timer_slack_ns = parent.timer_slack_ns;
    child.default_slack_ns = parent.timer_slack_ns;
    child.exec_id = parent.exec_id;
    (child.parent_exec, child.exit_signal) = if sibling { (parent.parent_exec, leader_exit_signal(parent)) } else { (parent.exec_id, (flags & 0xff) as u8) };
    if thread {
        child.join_group(parent.tgid);
        child.ppid = parent.ppid;
    } else {
        child.ppid = if sibling { parent.ppid } else { parent.tgid };
        // 子の並びは代表スレッドに
        let leader = if sibling || parent.thread { find(child.ppid).map(|l| slot_of(l)) } else { Some(slot_of(parent)) };
        if let Some(l) = leader {
            kid_link(l, slot_of(child));
        }
    }
    // 監査の入れもの (TASK の組のルールは子の pid と cred で見る)
    child.audit = crate::security::audit_alloc(child);
    unsafe {
        fp_save(&mut child.fp);
        child.tls = crate::arch::Tls::read();
    }
    if flags & CLONE_SETTLS != 0 {
        child.tls.tls = tls;
    }
    let ptf = parent.tf() as *const TrapFrame;
    let ctf = child.tf();
    unsafe { core::ptr::copy_nonoverlapping(ptf, ctf, 1) };
    ctf.set_ret(0);
    if stack != 0 {
        ctf.set_sp(stack as u64);
    }
    // 親が 1 命令ずつ進められていても、子はちがう (Linux の copy_process の user_disable_single_step。前は x86 で、進められている
    // プロセスの fork した子が SIGTRAP で死んだ)
    child.sud = parent.sud.forked();
    child.rseq = if flags & CLONE_VM != 0 { crate::rseq::Rseq::NONE } else { parent.rseq.forked() };
    child.pt_forced = parent.pt_forced;
    child.stop_step();
    let tid = child.pid;
    if flags & CLONE_CHILD_SETTID != 0 {
        child.set_child_tid = ctid;
    }
    if flags & CLONE_CHILD_CLEARTID != 0 {
        child.clear_tid = ctid;
    }
    // CLONE_VFORK: 子が exec するか終わるまで親は待つ (子は親のスタックの上で動くので、先に親が動くと壊れる)
    let vfork = flags & CLONE_VFORK != 0;
    if vfork {
        child.vfork_parent = parent.pid;
        child.vfork_child = flags & CLONE_VM != 0 && !child.thread;
    }
    let chan = vfork_chan(child);
    // ptrace されていて、その種類の知らせ (PTRACE_O_TRACEFORK / VFORK / CLONE) を頼まれていれば、子も同じ tracer に
    // つなぎ (SEIZE でなければ SIGSTOP、SEIZE なら PTRACE_EVENT_STOP で止まる)、親は戻る前にその知らせで止まる
    // (trap.rs が pt_event を見る。Linux の kernel_clone の ptrace_event_pid)。CLONE_UNTRACED ならつながない
    const CLONE_UNTRACED: u64 = 0x0080_0000;
    let (event, opt) = if vfork { (2, 0x4) } else if flags & 0xff == crate::signal::SIGCHLD as u64 { (1, 0x2) } else { (3, 0x8) };
    let parent = current();
    if parent.ptracer != 0 && parent.pt_opts & opt != 0 && flags & CLONE_UNTRACED == 0 {
        child.ptracer = parent.ptracer;
        child.pt_opts = parent.pt_opts;
        child.pt_seized = parent.pt_seized;
        child.sync_cred_work();
        if child.pt_seized {
            child.pt_interrupt = true;
        } else {
            crate::signal::send_thread(child, crate::signal::SIGSTOP, crate::signal::SigInfo::ZERO);
        }
        parent.pt_event = Some((event, crate::ns::to_local(tid).unwrap_or(tid) as u64));
    }
    // perf の inherit: 子も数える (Linux の perf_event_init_task)
    if let Some(h) = perf() {
        h.fork(current(), child, thread);
    }
    drop(_p);
    let _p = crate::debug::span("proc:fork_run");
    // カーネルのスタックは作ったタスクの memory の入れものに (Linux の dup_task_struct: CLONE_INTO_CGROUP の先でなく)
    child.kstack_memcg = crate::memcg::charge_stack(KSTACK_PAGES);
    if flags & CLONE_PARENT_SETTID != 0 {
        // 親から見た番号 (clone の返す値と同じ。PID の namespace の中なら中の番号)。書くあいだに眠ることがあるので、子は
        // 起こされない眠りで (Linux の TASK_NEW: みなに見えて、走りだすのは書いたあと)
        let seen = crate::ns::child_seen(child);
        child.nointr = true;
        child.state = State::Sleeping;
        parent.pt().copy_out(ptid, &seen.to_le_bytes());
        child.nointr = false;
    }
    if cgroup.is_some() || flags & crate::ns::CLONE_NEWUSER != 0 {
        regroup(child);
    }
    make_runnable(child);
    rt::place(child, &mut 0);
    // 空だった cgroup に入った (cgroup.events の populated)
    recount(child);
    cgroup_changed(child.cgroup);
    drop(_p);
    if vfork {
        // PTRACE_EVENT_VFORK は待つ前に (Linux の kernel_clone: ptrace_event_pid のあとで wait_for_vfork_done)
        if let Some((ev, msg)) = current().pt_event.take() {
            crate::signal::ptrace_event(ev, msg);
        }
        // SIGKILL でだけ起きる眠りで待つ (Linux の wait_for_vfork_done の TASK_KILLABLE。ps の D)。ほかのシグナルと
        // PTRACE_INTERRUPT と cgroup.freeze は、子がアドレス空間を離れてから受ける。待つあいだは凍ったものと数える
        // (cgroup_enter_frozen: 凍らせた cgroup で子が凍っても、親が待ちつづけて frozen が 1 にならないことがない)。
        // 前はふつうの眠りで、届いたシグナルがあるとゆずりながら回りつづけ、子が凍ると大きなロックの番を進めずに機械ごと止まった
        let me = current().pid;
        enter_frozen(current());
        while find(tid).is_some_and(|c| c.vfork_parent == me) && !current().killed {
            let _ = sleep_killable(chan);
        }
        leave_frozen(current(), false);
        // 子がアドレス空間を離れた: PTRACE_O_TRACEVFORKDONE なら PTRACE_EVENT_VFORK_DONE (GETEVENTMSG は子の番号)
        let p = current();
        if p.ptracer != 0 && p.pt_opts & crate::signal::PTRACE_O_TRACEVFORKDONE != 0 && !p.killed {
            crate::signal::ptrace_event(crate::signal::PTRACE_EVENT_VFORK_DONE, crate::ns::to_local(tid).unwrap_or(tid) as u64);
        }
    }
    Ok(tid)
}

/// vfork の親が眠る channel (子の Proc の番地から。wait のもの (Proc の番地) とも futex (奇数) ともちがう)
fn vfork_chan(child: &Proc) -> usize {
    child as *const Proc as usize + 2
}

/// vfork の子が exec したか終わった: 待っている親を起こす
fn vfork_done(p: &mut Proc) {
    if p.vfork_parent != 0 {
        p.vfork_parent = 0;
        wakeup(vfork_chan(p));
    }
}

pub fn execve(path: &str, argv: &[Vec<u8>], envp: &[Vec<u8>]) -> Result<(), i64> {
    execve_target(exec::Target::path(path)?, argv, envp)
}

/// execve と execveat: 開いたプログラム (t) に入れかわる。comm は t.comm()
pub fn execve_target(t: exec::Target, argv: &[Vec<u8>], envp: &[Vec<u8>]) -> Result<(), i64> {
    let comm = String::from(t.comm());
    let img = exec::exec_target(t, argv, envp)?;
    let p = current();
    // 代表でないスレッドが execve した (zig cc -MM は働き手のスレッドから clang に execve する):
    // Linux では他のスレッドが消えて、このスレッドが代表の PID で新しいプログラムになる。ここでは読みこんだものを
    // 代表スレッドにわたして、代表スレッドがそれになる (親から見て、プロセスは終わらずに execve したように見える)
    if p.thread {
        if let Some(l) = find(p.tgid).filter(|l| l.state != State::Zombie && !l.killed) {
            l.exec_takeover = Some(alloc::boxed::Box::new(Takeover {
                img,
                comm,
                tid: crate::ns::to_local(p.pid).unwrap_or(p.pid),
                cred: p.cred.clone(),
                files: p.files.clone(),
                sig_mask: p.sig_mask,
                sig_pending: p.sig_pending,
                sig_info: p.sig_info.to_vec(),
                sig_more: p.sig_more.extract_if(.., |e| !e.0).collect(),
                nice: p.nice,
                affinity: p.affinity,
                policy: p.policy,
                rt_priority: p.rt_priority,
                slice_ns: p.slice_ns,
                reset_on_fork: p.reset_on_fork,
                personality: p.personality,
                timer_slack_ns: p.timer_slack_ns,
                default_slack_ns: p.default_slack_ns,
                mce_kill: p.mce_kill,
                ptracer: p.ptracer,
                pt_opts: p.pt_opts,
                pt_seized: p.pt_seized,
                pt_syscall: p.pt_syscall,
            }));
            // tracer は代表の番号のほうへ。このスレッドの番号は、知らせずに消える
            (p.ptracer, p.pt_syscall, p.pt_sysemu) = (0, false, false);
            p.stop_step();
            p.sync_cred_work();
            for t in p.siblings() {
                kill_proc(t);
            }
            // このスレッドはシステムコールから戻るところ (check_killed) で終わる。ここで exit すると、呼んだ側
            // (sys_execve) がコピーした引数と環境 (zig cc は 1000 を超える) が片づけられずに残る
            (p.killed, p.killed_at) = (true, crate::timer::ticks());
            return Ok(());
        }
    }
    finish_exec(p, img, &comm);
    exec_notify(crate::ns::to_local(p.pid).unwrap_or(p.pid));
    Ok(())
}

/// exec を tracer に知らせる (tid は exec の前の番号)
fn exec_notify(tid: u32) {
    let p = current();
    if p.ptracer != 0 && p.pt_opts & crate::signal::PTRACE_O_TRACEEXEC != 0 {
        // PTRACE_EVENT_EXEC (値は exec の前の tid)。新しいプログラムで、戻る前に止まる (entry.rs)
        p.pt_event = Some((4, tid as u64));
    } else if p.ptracer != 0 && !p.pt_seized {
        // ptrace されていれば (SEIZE でなく、PTRACE_O_TRACEEXEC でもなければ) 自分に SIGTRAP (Linux の ptrace_event の
        // 古い形の exec の知らせ)
        crate::signal::send_thread(p, crate::signal::SIGTRAP, crate::signal::SigInfo::from(crate::signal::SI_USER));
    }
}

/// execve の続き: 読みこんだプログラムに p を入れかえる (他のスレッドは消える)。comm は新しい名前
fn finish_exec(p: &mut Proc, mut img: Image, comm: &str) {
    // dumpable (Linux の begin_new_exec): ふつうは 1 にもどる。読めないプログラムか、exec の前の euid と uid (egid と gid)
    // がちがえば fs.suid_dumpable。setuid / setgid で euid / egid が変わっても (下の commit_creds)
    let suid_dumpable = crate::exec::SUID_DUMPABLE.load(core::sync::atomic::Ordering::Relaxed) as u8;
    let mut dumpable = if img.nondump || p.cred.euid != p.cred.uid || p.cred.egid != p.cred.gid { suid_dumpable } else { 1 };
    let (old_euid, old_egid, old_fsuid, old_fsgid) = (p.cred.euid, p.cred.egid, p.cred.fsuid, p.cred.fsgid);
    // setuid / setgid のプログラムなら euid / egid (と保存された id) が変わる。no_new_privs なら変えない
    // (砂場の中から sudo で外へ出られないように: exec.rs が決めたもの)
    p.cred.euid = img.euid;
    p.cred.egid = img.egid;
    p.cred.suid = p.cred.euid;
    p.cred.sgid = p.cred.egid;
    // fs の id は euid と egid に、capability は exec.rs が作りなおしたもの (Linux の cap_bprm_creds_from_file: cred::exec_caps)。
    // KEEP_CAPS は exec で外れる
    p.cred.fsuid = p.cred.euid;
    p.cred.fsgid = p.cred.egid;
    p.cred.cap_prm = img.caps.prm;
    p.cred.cap_eff = img.caps.eff;
    p.cred.cap_amb = img.caps.amb;
    p.cred.securebits &= !crate::cred::SECBIT_KEEP_CAPS;
    p.set_comm(comm.as_bytes());
    // 終わりのシグナルは SIGCHLD に (Linux の de_thread)。子の終わりのシグナルも、このあとは SIGCHLD (exit_signal)
    p.exit_signal = crate::signal::SIGCHLD as u8;
    p.exec_id = p.exec_id.wrapping_add(1);
    crate::security::audit_proctitle_free(p);
    // 他のスレッドは消える
    for t in p.siblings() {
        kill_proc(t);
    }
    // 呼ばれるハンドラは既定に戻す (無視はそのまま)。他のスレッドとは切り離す
    if let Some(t) = p.sigacts.as_ref() {
        p.sigacts = Some(crate::signal::flushed_table(t));
    }
    p.altstack = AltStack::NONE;
    p.timers.clear();
    // LSM: exec で決まったラベルに (AppArmor の onexec は使いおわり、change_hat の前と token も消える: bprm_committed_creds)。
    // 新しいラベルでプログラムを写せなければ、Linux と同じく戻れないところの先で SIGSEGV (security::bprm_mmap_file)
    p.cred.label = img.bprm.label.clone();
    crate::security::bprm_committed_creds(&mut p.cred);
    let mut fatal = img.bprm.fatal;
    // 前のプログラムの robust futex と PI の futex (Linux の futex_exec_release: 前のアドレス空間で、外す前に)
    crate::futex::exit_robust_list();
    crate::futex::exit(p.pid);
    crate::rseq::reset(p);
    // PR_SET_SYSCALL_USER_DISPATCH ははずれる
    if core::mem::take(&mut p.sud.on) {
        p.sync_cred_work();
    }
    let old = p.mm.take();
    let scripts = core::mem::take(&mut img.scripts);
    // 前のアドレス空間のいちばん多かったときは、プロセスの maxrss に (Linux の exec_mmap)
    if let Some(o) = old.as_ref() {
        keep_maxrss(p, o);
    }
    p.load_image(img);
    // 前のプログラムの浮動小数のレジスタ (丸めかたも) と TLS のレジスタはのこさない (Linux の flush_thread)。前は、丸めかたを変えて
    // から exec すると、次のプログラムの計算まで変わった
    fp_restore(&FpState::ZERO);
    p.tls = crate::arch::Tls::ZERO;
    p.tls.load();
    // ptrace のハードウェアのブレークポイントとウォッチポイントは消える (Linux の flush_thread の
    // flush_ptrace_hw_breakpoint。perf のものは残る)
    crate::hwdebug::flush_ptrace(p);
    // perf の enable_on_exec (Linux の perf_event_exec)
    if let Some(h) = perf() {
        h.exec(p);
    }
    // 前のアドレス空間から受けつぐ印: PR_SET_THP_DISABLE (MMF_DISABLE_THP) と PR_SET_MDWE と coredump_filter (Linux の mmf_init_flags。
    // 前は load_image が外したあとの self.mm を見ていて、どちらも exec で既定にもどっていた)
    if let Some(o) = old.as_ref() {
        let (thp, mdwe, filter) = (o.get().thp_disable, o.get().mdwe_child(), o.get().coredump_filter);
        p.mm().thp_disable = thp;
        p.mm().pt.nohuge = thp;
        p.mm().mdwe = mdwe;
        p.mm().coredump_filter = filter;
        // 書けて実行もできるセグメントのあるプログラムは、もう始められない (Linux の elf_load の EACCES は SIGSEGV に)
        fatal |= mdwe != 0 && p.mm().pt.has_wx(p.mm().start_stack);
    }
    if p.cred.euid != old_euid || p.cred.egid != old_egid || p.cred.fsuid != old_fsuid || p.cred.fsgid != old_fsgid {
        dumpable = suid_dumpable;
    }
    p.mm().dumpable = dumpable;
    // id が変われば PDEATHSIG は外れる (commit_creds)
    if p.cred.euid != old_euid || p.cred.egid != old_egid || p.cred.fsuid != old_fsuid || p.cred.fsgid != old_fsgid {
        p.pdeath_signal = 0;
    }
    if fatal {
        crate::signal::send_thread(p, crate::signal::SIGSEGV, crate::signal::SigInfo::from(crate::signal::SI_KERNEL));
    }
    p.pt().activate();
    crate::smp::set_user_pt(p.pt() as *const crate::vm::PageTable as usize);
    // 前のアドレス空間 (fork した写し) のページを返すのも、exit と同じく大きなロックを放してから
    if let Some(m) = old.as_ref().filter(|m| m.private()) {
        m.get().pt.release_deferred();
    }
    // vfork の子: 親のメモリを離れたので、親は動ける
    p.vfork_child = false;
    vfork_done(p);
    // files を他と共有していたなら切り離す (Linux の unshare_files。表が取れなければ、戻れないところの先なので SIGSEGV)。していなければ
    // そのまま使う (fcntl のレコードロックの持ち主はこの表なので、exec のあとも持ったまま: fcntl_locking(2))
    let own = if p.files.as_ref().is_some_and(|f| f.private()) {
        p.files().shelf = Default::default();
        true
    } else if p.own_files().is_ok() {
        true
    } else {
        crate::signal::send_thread(p, crate::signal::SIGSEGV, crate::signal::SigInfo::from(crate::signal::SI_KERNEL));
        false
    };
    // 大きい番号から閉じる (Linux 7.4 の close_cloexec_files。filp_close の f_op->flush: FUSE の FLUSH)
    p.files().freed(0);
    for i in (0..p.files().fds.len()).rev().take_while(|_| own) {
        if p.files().fds[i].as_ref().is_some_and(|f| f.cloexec)
            && let Some(f) = p.files().set(i, None)
        {
            let _ = crate::sysfile::flush_closed(Some(&f.file));
        }
    }
    // 前のアドレス空間 (持っていた前のプログラム)、それから #! のスクリプトを閉じる (Linux はどれも fput の task_work で、
    // execve から戻るときに積んだのと逆の順: O_CLOEXEC の口、exec_mmap の mmput、exec_binprm のスクリプト)
    if let Some(m) = old.as_ref().filter(|m| m.private()) {
        m.get().pt.release_slowly();
    }
    drop(old);
    drop(scripts);
}

const WNOHANG: u64 = 1;
const WUNTRACED: u64 = 2;
const WCONTINUED: u64 = 8;
/// waitid の WNOWAIT: 知らせるだけで、回収しない (状態もそのまま)
pub const WNOWAIT: u64 = 0x100_0000;
/// 終わった子を知らせる (wait4 はいつも。waitid は WEXITED のときだけ)
pub const WEXITED: u64 = 4;
/// 終わりのシグナル (clone の flags) が SIGCHLD でない子だけ (__WCLONE) と、どちらも (__WALL)
pub const WCLONE: u64 = 0x8000_0000;
pub const WALL: u64 = 0x4000_0000;

/// 子の終了 (と WUNTRACED なら停止、WCONTINUED なら再開) を待つ。(pid, status) を返す。
/// pid: > 0 はその子、0 は同じプロセスグループ、-1 はどれでも、< -1 はグループ -pid
/// 子を待つ。返す番号は、待つほうから見たもの (PID の namespace の中なら中の番号。片づける前に読む)
/// wait4 と waitid の rusage の時間 (Linux の getrusage(p, RUSAGE_BOTH)): 子のプロセスの [ユーザー, カーネル] ns と、子が
/// 回収した孫の分
fn rusage_both(c: &Proc) -> Usage {
    usage(c, Who::Both)
}

pub fn wait(pid: i64, options: u64) -> Result<(u32, i32), i64> {
    const ECHILD: i64 = 10;
    let me = current();
    let (my_tgid, my_pgid) = (me.tgid, me.pgid);
    // 子の並びは代表スレッドが持つ (親が待つのも代表スレッドのアドレス)
    let leader = if me.thread { slot_of(find(my_tgid).ok_or(-ECHILD)?) } else { slot_of(me) };
    loop {
        let mut have = false;
        // Linux と同じく古い子から (子の並びは fork した順、init にわたされたものはそのあと)
        let mut i = procs()[leader].kids.0;
        while i != NONE {
            let c = &mut procs()[i as usize];
            i = c.sib.next;
            let wanted = match pid {
                p if p > 0 => c.pid as i64 == p,
                0 => c.pgid == my_pgid,
                -1 => true,
                p => c.pgid as i64 == -p,
            };
            if !wanted {
                continue;
            }
            // 終わりのシグナルが SIGCHLD でない子は __WCLONE でだけ、SIGCHLD の子は __WCLONE でないときだけ、__WALL ならどちら
            // も (自分が ptrace しているものも: Linux の eligible_child)
            if options & WALL == 0 && c.ptracer != my_tgid && (c.exit_signal as i32 != crate::signal::SIGCHLD) != (options & WCLONE != 0) {
                continue;
            }
            // 終わった子 (ゾンビ) は、WEXITED で待つときだけ待つ相手 (WSTOPPED / WCONTINUED だけなら、ほかにいなければ ECHILD:
            // Linux の wait_task_zombie)
            if c.state == State::Zombie && options & WEXITED == 0 {
                continue;
            }
            have = true;
            // 代表は終わったが、ほかのスレッドがまだ (ディスクを待っているものなど): まだ終わっていない子として
            // (Linux の delay_group_leader。最後のスレッドが終わると notify_exit が起こす)
            if c.state == State::Zombie && threads_alive(c.tgid) {
                continue;
            }
            // ほかの人が ptrace している子の終わりは、tracer が受けとってから (Linux の wait_consider_task)
            if c.state == State::Zombie && c.ptracer != 0 && c.ptracer != my_tgid {
                continue;
            }
            let keep = options & WNOWAIT != 0;
            // ptrace で止まった子 (WUNTRACED がなくても: Linux の wait_task_stopped の ptrace)
            if c.ptracer == my_tgid && c.pt_status != 0 && !c.pt_reported {
                if !keep {
                    c.pt_reported = true;
                }
                current().wait_ru = rusage_both(c);
                current().wait_uid = c.cred.uid;
                return Ok((crate::ns::to_local(c.pid).unwrap_or(c.pid), c.pt_status));
            }
            if c.state == State::Zombie && options & WEXITED != 0 {
                let r = (crate::ns::to_local(c.pid).unwrap_or(c.pid), c.xstatus);
                current().wait_ru = rusage_both(c);
                current().wait_uid = c.cred.uid;
                if !keep {
                    let _p = crate::debug::span("proc:reap");
                    let t = c.utime + c.cutime;
                    // 子の走った時間 (Linux の wait_task_zombie: 子の分と、子が回収した孫の分)
                    let (u, s) = user_sys_ns(c, false);
                    let (cc, cs) = (u + s + c.child_cpu_ns, s + c.child_sys_ns);
                    // 子の読み書きの数 (子のスレッドと、子が回収した孫の分) は親のプロセスの数に (task_io_accounting_add)
                    let io = io_counts(c, false);
                    // getrusage の数といちばん多く持ったページの数 (Linux の wait_task_zombie の cmin_flt や cmaxrss)
                    let both = usage(c, Who::Both);
                    let cmax = c.maxrss.max(c.cmaxrss);
                    free_slot(c);
                    procs()[leader].ru_child.add(&both.ru);
                    procs()[leader].cmaxrss = procs()[leader].cmaxrss.max(cmax);
                    procs()[leader].cutime += t;
                    procs()[leader].child_cpu_ns += cc;
                    procs()[leader].child_sys_ns += cs;
                    for k in 0..7 {
                        procs()[leader].ioac_dead[k] += io[k];
                    }
                }
                return Ok(r);
            }
            if options & WUNTRACED != 0 && c.stop_report != 0 {
                let sig = c.stop_report;
                if !keep {
                    c.stop_report = 0;
                }
                current().wait_ru = rusage_both(c);
                current().wait_uid = c.cred.uid;
                return Ok((crate::ns::to_local(c.pid).unwrap_or(c.pid), (sig << 8) | 0x7f));
            }
            if options & WCONTINUED != 0 && c.cont_report {
                if !keep {
                    c.cont_report = false;
                }
                current().wait_ru = rusage_both(c);
                current().wait_uid = c.cred.uid;
                return Ok((crate::ns::to_local(c.pid).unwrap_or(c.pid), 0xffff));
            }
        }
        // 子でない tracee (ATTACH したものと、子のスレッド: Linux の ptraced の並び)
        for t in tracees(my_tgid).filter(|t| t.thread || t.ppid != my_tgid) {
            let wanted = match pid {
                p if p > 0 => t.pid as i64 == p,
                0 => t.pgid == my_pgid,
                -1 => true,
                p => t.pgid as i64 == -p,
            };
            if !wanted {
                continue;
            }
            have = true;
            // 終わった tracee: tracer が終わりを受けとり、離して本当の親にわたす (回収は親。スレッドはここで回収)
            if t.state == State::Zombie {
                if options & WEXITED == 0 || !t.thread && threads_alive(t.tgid) {
                    continue;
                }
                let r = (crate::ns::to_local(t.pid).unwrap_or(t.pid), t.xstatus);
                current().wait_ru = rusage_both(t);
                current().wait_uid = t.cred.uid;
                if options & WNOWAIT == 0 {
                    untrace_zombie(t);
                }
                return Ok(r);
            }
            if t.pt_status != 0 && !t.pt_reported {
                if options & WNOWAIT == 0 {
                    t.pt_reported = true;
                }
                current().wait_ru = rusage_both(t);
                current().wait_uid = t.cred.uid;
                return Ok((crate::ns::to_local(t.pid).unwrap_or(t.pid), t.pt_status));
            }
        }
        if !have {
            return Err(-ECHILD);
        }
        if options & WNOHANG != 0 {
            return Ok((0, 0));
        }
        sleep(&mut procs()[leader] as *mut Proc as usize)?;
    }
}

/// タイマの割り込みから: いま動いているプロセスに 1 tick つける。
/// カーネルの中では割り込みを止めているので、動いていたのはユーザーモード
pub fn account_tick() {
    if let Some(i) = cur() {
        let p = &mut procs()[i];
        p.utime += 1;
        account(p);
    }
}

/// 走っている p の、まだ数えていない時間を、順番と cpu.max に
fn account(p: &mut Proc) {
    let now = crate::timer::uptime_ns();
    let ns = now.saturating_sub(core::mem::replace(&mut p.charged_at, now));
    rt::ran(slot_of(p), ns);
    spend(p, ns);
}

/// ふつうのものと FIFO / RR とが入れかわる p (優先度はもう変えてある) の、まだ数えていない時間を、ふつうのものとして
pub fn charge_fair(p: &mut Proc, fair: bool) {
    let now = crate::timer::uptime_ns();
    let ns = now.saturating_sub(core::mem::replace(&mut p.charged_at, now));
    if fair && p.state == State::Running {
        sched::ran(slot_of(p), ns);
    }
}

/// p が ns 使った: 入れものの cpu.max に (FIFO / RR には効かない: Linux の CFS_BANDWIDTH)
fn spend(p: &Proc, ns: u64) {
    if CPU_MAX.load(core::sync::atomic::Ordering::Relaxed)
        && rt::prio(p) == 0
        && let Some(h) = CPU_HOOKS.get()
    {
        (h.spend)(p, ns);
    }
}

// ---- 長いシステムコール ----

/// CPU ごとの、カーネルに長くいるものの見張り
#[repr(align(64))]
struct Stay {
    /// 写したページの数
    pages: core::sync::atomic::AtomicU32,
    /// 見はじめたときの大きなロックの番と時刻 (番が変わっていれば、そのあいだに放している)
    turn: core::sync::atomic::AtomicUsize,
    since: core::sync::atomic::AtomicU64,
    /// 待っている CPU に渡して、また取った時刻 (まだなら since と同じ)
    lent: core::sync::atomic::AtomicU64,
    /// スケジューラに、ロックを放して割り込みを受けてから選ぶように頼む印
    air: core::sync::atomic::AtomicBool,
}
static STAY: [Stay; MAXCPU] = [const {
    use core::sync::atomic::*;
    Stay { pages: AtomicU32::new(0), turn: AtomicUsize::new(0), since: AtomicU64::new(0), lent: AtomicU64::new(0), air: AtomicBool::new(false) }
}; MAXCPU];

/// これより長く大きなロックを持ったままなら、放してゆずる
const STAY_NS: u64 = 2_000_000;
/// 待っている CPU があれば、これより長く持っていたところで、ロックだけ渡す (fork のように何度もロックを取るものが、そのたびに
/// STAY_NS 待たないように)
const LEND_NS: u64 = 100_000;

/// ユーザーのメモリを 1 ページ写すたびに (vm::PageTable::with_page): 64 ページに 1 度 give_way。写すところはもともと眠ることが
/// ある (FUSE のページ) ので、借りも、変わるものへの参照も持っていない (AIOS_YIELD=1 のカーネルと fuzz がたしかめる)
#[inline]
pub fn copied_page() {
    let pages = &STAY[crate::smp::id()].pages;
    let n = pages.load(core::sync::atomic::Ordering::Relaxed).wrapping_add(1);
    pages.store(n, core::sync::atomic::Ordering::Relaxed);
    if n % 64 == 0 {
        give_way();
    }
}

/// 長いくりかえしの中から: 大きなロックを STAY_NS より長く持っていれば、放して、来ている割り込みを受け、ゆずる (Linux の
/// cond_resched)。カーネルは割り込みを止めて動くので、こうしないと、大きな長さの 1 回の呼び出し (getrandom、mincore) のあいだ、
/// ほかの CPU はカーネルに入れず、cpu0 ならタイマも止まる: ふつうの人が機械を止められ、20 秒で softlockup の panic になった。
/// ロックは短く放しながらでも、割り込みは止めたままなので、この CPU のタイマの時刻が過ぎていれば、すぐ (この CPU で期限を決めて
/// 眠っているものが、ほかの CPU の tick まで 10 ms 待っていた)。起こされたものにゆずる印がついていても、すぐ。
/// 使った時間は順番と cpu.max にもつける (割り込みが来ないので、tick では数えられない)。cgroup の memory と io の上限をこえていれば、
/// ここで払う (眠る)
#[cold]
pub fn give_way() {
    use core::sync::atomic::Ordering::Relaxed;
    if !crate::smp::holding() || cur().is_none() || noio_on() || awake_on() {
        return;
    }
    // 1 回の呼び出しがたくさん使うなら、cgroup の上限はそのとちゅうでも守らせる (Linux の try_charge_memcg の終わりの
    // __mem_cgroup_handle_over_high と、読みの中で待つ blk-throttle)。ユーザーへ戻る前だけ (entry::pay) だと、64 MiB の write や
    // sendfile 1 回で、16 MiB の箱が 80 〜 130 MiB まで持てた
    let me = current();
    if me.memcg_high > crate::memcg::OVER_BATCH {
        crate::memcg::handle_high();
    }
    if me.io_until != 0 {
        crate::blkcg::wait();
    }
    let s = &STAY[crate::smp::id()];
    if crate::timer::late() || take_resched() {
        account(current());
        s.air.store(true, Relaxed);
        return yield_now();
    }
    let (turn, now) = (crate::smp::turn(), crate::timer::uptime_ns());
    if s.turn.swap(turn, Relaxed) != turn {
        s.since.store(now, Relaxed);
        s.lent.store(now, Relaxed);
        return;
    }
    let ns = now.saturating_sub(s.lent.load(Relaxed));
    if now.saturating_sub(s.since.load(Relaxed)) >= STAY_NS {
        account(current());
        s.air.store(true, Relaxed);
        yield_now();
    } else if ns >= LEND_NS && RESCHED.load(Relaxed) >> crate::smp::id() & 1 != 0 && rt::top(crate::smp::id()) > rt::prio(current()) {
        // FIFO / RR のものが起きて、この CPU を待っている
        account(current());
        yield_now();
    } else if ns >= LEND_NS && crate::smp::waited() {
        account(current());
        crate::smp::unlocked(|| {});
        s.turn.store(crate::smp::turn(), Relaxed);
        s.lent.store(crate::timer::uptime_ns(), Relaxed);
    }
}

/// nice ごとの重み (Linux の sched_prio_to_weight: nice 0 が 1024、1 ちがうと 1.25 倍ほど)
pub const NICE_WEIGHT: [u32; 40] = [
    88761, 71755, 56483, 46273, 36291, 29154, 23254, 18705, 14949, 11916, 9548, 7620, 6100, 4904, 3906, 3121, 2501, 1991, 1586, 1277, 1024, 820, 655, 526, 423, 335, 272, 215, 172, 137, 110, 87,
    70, 56, 45, 36, 29, 23, 18, 15,
];

/// スレッドの重み (SCHED_IDLE は 3: Linux の WEIGHT_IDLEPRIO)
pub fn weight(p: &Proc) -> u32 {
    if p.policy == 5 { 3 } else { NICE_WEIGHT[(p.nice as i32 + 20).clamp(0, 39) as usize] }
}

/// Linux の normal_prio: SCHED_OTHER などは 120 + nice、FIFO / RR は 99 - rt_priority、DEADLINE は -1
pub fn normal_prio(p: &Proc) -> i32 {
    match p.policy {
        1 | 2 => 99 - p.rt_priority as i32,
        6 => -1,
        _ => 120 + p.nice as i32,
    }
}

/// Linux の p->prio: normal_prio か、PI で上げられていれば、それ
pub fn kprio(p: &Proc) -> i32 {
    match p.rt.boost {
        0 => normal_prio(p),
        b => normal_prio(p).min(99 - b as i32),
    }
}

/// SCHED_OTHER の slice (ns): sched_setattr で決めたものか、Linux の既定 (0.7 ms × (1 + log2 CPU の数 (8 まで)))
pub fn slice_ns(p: &Proc) -> u64 {
    if p.slice_ns != 0 {
        return p.slice_ns;
    }
    let cpus = crate::smp::online().clamp(1, 8) as u64;
    700_000 * (1 + (63 - cpus.leading_zeros() as u64))
}

/// タイマの割り込みから (real は tick か): いま動いているものがタイムスライスを使いきって、この CPU で走れるものが待っているか (ゆずるか)
pub fn slice_expired(real: bool) -> bool {
    let Some(p) = cur().map(|i| &mut procs()[i]) else { return false };
    if rt::prio(p) != 0 {
        return real && rt::tick(p);
    }
    turn_over(p) || real && rt::over_fair(crate::smp::id())
}

/// CPU ごとの、crowded がつづいた tick の数
static CROWDED: [core::sync::atomic::AtomicU32; MAXCPU] = [const { core::sync::atomic::AtomicU32::new(0) }; MAXCPU];

/// tick から: 1 つのコアの 2 つのスレッドがどちらも働いているあいだに、まるごと空いているコアがある: そちらへ移るために、ゆずるか (Linux の
/// SMT のあいだの負荷分散: sched_balance_rq の active balance)。起こすときに空いているコアを選ぶので (smp::wake_idle_in)、これは、あとから
/// 空いたときのもの。すこしのあいだのことなら移らない。両方が移らないように、番号の若いほうは長く待つ。
/// ここより速いコア (P コア) が空いたときも、そちらへ (Linux の SD_ASYM_PACKING)
pub fn crowded() -> bool {
    use core::sync::atomic::Ordering::Relaxed;
    let (me, n) = (crate::smp::id(), &CROWDED[crate::smp::id()]);
    let Some(p) = cur().map(|i| &mut procs()[i]) else { return false };
    if rt::prio(p) != 0 || crate::smp::roomier(p.affinity) == 0 {
        n.store(0, Relaxed);
        return false;
    }
    let first = crate::smp::core(me).trailing_zeros() as usize == me;
    if n.fetch_add(1, Relaxed) < if first { 12 } else { 4 } {
        return false;
    }
    n.store(0, Relaxed);
    p.shun = if crate::smp::shared() { crate::smp::core(me) } else { !crate::smp::faster(me) } as u64;
    true
}

/// CPU ごとの、走っているもののほかに、待つものを見つけた時刻 (ns。0 はいない)
static WAIT_SEEN: [core::sync::atomic::AtomicU64; MAXCPU] = [const { core::sync::atomic::AtomicU64::new(0) }; MAXCPU];
/// 待つものを見つけてから、これだけは (ns) ゆずらない。起こした CPU がまだ来ていなければ、この 4 倍 (VM の中では、ホストに止められていることがある)
const PATIENCE: u64 = 1_000_000;

/// 走っているふつうのもの p が、番を使いきったか。番の終わりを決めていなければ (走りはじめたときは、待つものがいなかった)、決める:
/// もう使いきっていれば、いま待ちはじめたもののために PATIENCE ののちに。それより早くはゆずらない: 眠っていた CPU が起こされて、
/// 待つものを取りにくるところかもしれない。前は、そのあいだに tick が来た CPU がみなゆずったので、だれかが起きるたびに、計算しているもの
/// が、空いている CPU があるのに、よその CPU へ移された
fn turn_over(p: &Proc) -> bool {
    use core::sync::atomic::Ordering::Relaxed;
    let seen = &WAIT_SEEN[crate::smp::id()];
    if !sched::waiting(crate::smp::id()) {
        seen.store(0, Relaxed);
        return false;
    }
    let now = crate::timer::uptime_ns();
    let left = SCHED_TIMESLICE.load(Relaxed).saturating_sub(now.saturating_sub(p.ran_at));
    if !crate::timer::has_turn() {
        crate::timer::turn(left.max(PATIENCE));
    }
    match seen.load(Relaxed) {
        0 => {
            seen.store(now, Relaxed);
            false
        }
        // (時計の丸めで、番の終わりがほんの少し早く見えることがある)
        t => left == 0 && now.saturating_sub(t) >= if crate::smp::coming() { 4 * PATIENCE } else { PATIENCE - PATIENCE / 16 },
    }
}

/// sched_yield: 順番をゆずる (1 スライスぶん後ろに。FIFO / RR は、同じ優先度のもののうしろに)。この CPU で待っているものがいなければ、
/// そのまま
pub fn yield_voluntary() {
    let cpu = crate::smp::id();
    if rt::top(cpu) != 0 || rt::prio(current()) == 0 && sched::waiting(cpu) {
        current().yielded = true;
        yield_now();
    }
}

/// スレッドグループ全体の utime (tick)
/// スレッドが CPU で走った時間 (ns)。いま走っていれば、走りはじめてからの分も
// [lockless]
pub fn cpu_ns(p: &Proc) -> u64 {
    let ran = p.ran_at;
    p.cpu_ns + if ran != 0 { crate::timer::uptime_ns().saturating_sub(ran) } else { 0 }
}

/// プロセス (スレッドグループ) が CPU で走った時間 (ns): 生きているスレッドと、終わったスレッドの分
pub fn group_cpu_ns(tgid: u32) -> u64 {
    let dead = find_leader_any(tgid).map_or(0, |l| l.cpu_dead_ns);
    dead + group(tgid).map(|p| cpu_ns(p)).sum::<u64>()
}

/// EL0 からの例外 (大きなロックの道と割り込み) の入口: ここからカーネルの時間 (sys_ns)。大きなロックなしの速い道
/// (getpid などのシステムコール、ページフォルト) は数えない (ユーザーの時間に入る): 短く、QEMU (TCG) では時計を
/// 読むのに 200 ns ほどかかり、getppid が 4 割遅くなったので。Linux の VIRT_CPU_ACCOUNTING_GEN のように出入りで測る
// [lockless]
pub fn kernel_enter() {
    if let Some(p) = try_current() {
        p.kern_at = crate::timer::uptime_ns().max(1);
    }
}

/// EL0 へもどる (例外の出口、新しいスレッドのはじめ): カーネルにいた時間を sys_ns に
// [lockless]
pub fn kernel_leave() {
    if let Some(p) = try_current() {
        if p.kern_at != 0 {
            let d = crate::timer::uptime_ns().saturating_sub(p.kern_at);
            p.sys_ns += d;
            SYS_NS[crate::smp::id().min(MAXCPU - 1)].fetch_add(d, core::sync::atomic::Ordering::Relaxed);
            p.kern_at = 0;
        }
    }
}

/// スレッドがカーネルで走った時間 (ns)。いまカーネルで走っていれば、その分も
pub fn sys_ns(p: &Proc) -> u64 {
    let k = p.kern_at;
    p.sys_ns + if k != 0 && p.ran_at != 0 { crate::timer::uptime_ns().saturating_sub(k) } else { 0 }
}

/// (ユーザーの時間, カーネルの時間) ns。スレッドか (でなければスレッドグループの、終わったスレッドの分も)
pub fn user_sys_ns(p: &Proc, thread: bool) -> (u64, u64) {
    let (cpu, sys) = if thread {
        (cpu_ns(p), sys_ns(p))
    } else {
        let tgid = p.tgid;
        let l = find_leader_any(tgid);
        let (dc, ds) = l.map_or((0, 0), |l| (l.cpu_dead_ns, l.sys_dead_ns));
        let (c, s) = group(tgid).fold((0, 0), |(c, s), q| (c + cpu_ns(q), s + sys_ns(q)));
        (dc + c, ds + s)
    };
    let sys = sys.min(cpu);
    (cpu - sys, sys)
}

/// pidfd のようす (Linux の pidfd_poll): (終わった, 片づけられた)。thread なら PIDFD_THREAD の pidfd で、pid はそのスレッドの
/// 番号 (スレッドは終わるとすぐ片づくので、両方とも true になる)。プロセスのものは代表がゾンビなら終わった、もういなければ
/// 片づけられた
pub fn pidfd_state(pid: u32, thread: bool) -> (bool, bool) {
    let p = by_pid(pid).filter(|p| thread || !p.thread);
    match p {
        None => (true, true),
        // プロセスの pidfd は、スレッドがみな終わってから読める (Linux の pidfd_poll の thread_group_exited)
        Some(p) => (p.state == State::Zombie && (thread || !threads_alive(p.tgid)), false),
    }
}

/// 止められたスレッドグループの再開を待つ (SIGCONT か SIGKILL まで)。
/// 止まっている間に来た他のシグナルは、再開してから届ける
/// 止まっているスレッドグループの数 (set_stopped が変える。大きなロックの中で)。0 なら、ユーザーへ戻るたびに
/// グループの代表を表から探さない (Linux もスレッドごとの印 JOBCTL_STOP_PENDING を見るだけで、探さない)
static STOPPED_GROUPS: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// グループの代表の stopped を変える (止まっているグループの数も)
pub fn set_stopped(l: &mut Proc, on: bool) {
    use core::sync::atomic::Ordering::Relaxed;
    if l.stopped != on {
        l.stopped = on;
        if on {
            STOPPED_GROUPS.fetch_add(1, Relaxed);
        } else {
            STOPPED_GROUPS.fetch_sub(1, Relaxed);
        }
    }
}

/// 止まっているスレッドグループがあるか (なければ stop_while_stopped は何もしない)
#[inline]
pub fn any_stopped() -> bool {
    STOPPED_GROUPS.load(core::sync::atomic::Ordering::Relaxed) != 0
}

static FREEZE_CHAN: u8 = 0;

/// 凍っているものが眠るチャンネル (とかすときにみな起こし、起きたものが見なおす)
fn freeze_chan() -> usize {
    &raw const FREEZE_CHAN as usize
}

/// 凍ったものと数える (Linux の cgroup_enter_frozen): 凍らせるわなで眠るもの (freeze_while_frozen) と、グループの止まり
/// (stop_while_stopped)、ptrace の止まり (ptrace_sleep)、vfork の子を待つ親 (clone)。cgroup.events の frozen は、凍らせて
/// いる cgroup の中と子孫がみなこれなら 1 (cgroup.rs の frozen)
fn enter_frozen(p: &mut Proc) {
    if !p.frozen {
        p.frozen = true;
        cgroup_changed(p.cgroup);
    }
}

/// 凍ったものと数えるのをやめる (Linux の cgroup_leave_frozen)。always でなければ、凍らせているあいだは数えたまま
/// (このあとの freeze_while_frozen がそのまま眠る: frozen が 1 → 0 → 1 とゆれない)
fn leave_frozen(p: &mut Proc, always: bool) {
    if p.frozen && (always || !p.freezing) {
        p.frozen = false;
        cgroup_changed(p.cgroup);
    }
}

/// 凍らせるわなで眠っている (/proc/PID/wchan の do_freezer_trap。止まりや vfork の待ちで凍ったと数えているものはちがう)
pub fn in_freezer(t: &Proc) -> bool {
    t.frozen && t.chan == freeze_chan()
}

/// cgroup.freeze で凍らされていれば、とけるか、終わらせるシグナル (SIGKILL と、ハンドラのない既定で終わるもの) まで
/// 眠る (Linux の do_freezer_trap: ほかのシグナルは来ても受けとらずに眠りなおす)。シグナルを受けとる前に (signal.rs の
/// deliver_now)
pub fn freeze_while_frozen() {
    loop {
        let p = current();
        if !p.freezing || p.killed || crate::signal::fatal_pending(p) {
            // とけた (cgroup.events の frozen)
            if p.frozen {
                p.frozen = false;
                cgroup_changed(p.cgroup);
            }
            return;
        }
        // 凍った (cgroup のみなが凍れば cgroup.events の frozen が 1 に)
        if !p.frozen {
            p.frozen = true;
            cgroup_changed(p.cgroup);
        }
        let p = current();
        p.chan = freeze_chan();
        p.state = State::Sleeping;
        wq_enter();
        sched();
        wq_exit();
        current().chan = 0;
    }
}

/// t を凍らせる (眠っているシステムコールからも出てきてもらう: interrupt) か、とかす (cgroup.rs の cgroup.freeze と移すとき)
pub fn set_freezing(t: &mut Proc, on: bool) {
    if t.freezing == on {
        return;
    }
    t.freezing = on;
    if on {
        interrupt(t);
    } else {
        wakeup(freeze_chan());
    }
}

pub fn stop_while_stopped() {
    let mut slept = false;
    loop {
        if !any_stopped() {
            break;
        }
        let p = current();
        // ptrace されているものは、グループの止まりも tracer に知らせて止まる (signal.rs の traced_stop)。tracer が続け
        // させたら、グループが止まっていても走る (Linux と同じ)
        if p.killed || p.ptracer != 0 {
            break;
        }
        let Some(l) = find(p.tgid) else { break };
        if !l.stopped {
            break;
        }
        // 止まっているあいだは凍ったものと数える (Linux の do_signal_stop の cgroup_enter_frozen)。凍らせているあいだに
        // 続けさせられたら、数えたまま freeze_while_frozen へ (呼ぶ側の signal.rs が続けて呼ぶ)
        enter_frozen(p);
        slept = true;
        p.chan = stop_chan(l);
        p.state = State::Sleeping;
        wq_enter();
        sched();
        wq_exit();
        current().chan = 0;
    }
    if slept {
        leave_frozen(current(), false);
    }
}

/// ptrace で止まっているあいだ眠る (Linux の TASK_TRACED): tracer が続けさせる (pt_resume)、離す (ptracer が 0)、
/// SIGKILL まで (signal::ptrace_stop)。止まっているあいだは凍ったものと数える (Linux の ptrace_stop の
/// cgroup_enter_frozen と cgroup_leave_frozen(true))
pub fn ptrace_sleep() {
    let mut slept = false;
    loop {
        let p = current();
        if p.killed || p.ptracer == 0 || p.pt_resume.is_some() || p.pt_retrap {
            break;
        }
        enter_frozen(p);
        slept = true;
        p.chan = pt_chan(p);
        p.state = State::Sleeping;
        wq_enter();
        sched();
        wq_exit();
        current().chan = 0;
    }
    if slept {
        leave_frozen(current(), true);
    }
}

/// ptrace で止まっている tracee が待つところ (tracer がここを起こす)
pub fn pt_chan(p: &Proc) -> usize {
    p as *const Proc as usize + 2
}

/// スレッドグループ tgid が ptrace しているもの (ゾンビも)
fn tracees(tgid: u32) -> impl Iterator<Item = &'static mut Proc> {
    find_leader_any(tgid).is_some_and(|l| l.tracer).then(live).into_iter().flatten().filter(move |t| t.ptracer == tgid)
}

/// t の tracer を、スレッドグループ tgid に
pub fn trace_by(t: &mut Proc, tgid: u32) {
    t.ptracer = tgid;
    if let Some(l) = find_leader_any(tgid) {
        l.tracer = true;
    }
}

/// tracer のスレッドグループが終わる: その tracee を離す (PTRACE_O_EXITKILL なら殺す。Linux の exit_ptrace)
fn ptrace_exit(tgid: u32) {
    // もう終わっていて、終わりを受けとっていないもの (tracer が親でもある代表は、このあと reparent_kids がわたす)
    let dead: Vec<u32> = tracees(tgid).filter(|t| t.state == State::Zombie).map(|t| t.pid).collect();
    for pid in dead {
        let Some(t) = by_pid(pid) else { continue };
        if !t.thread && t.ppid == tgid {
            t.ptracer = 0;
        } else {
            untrace_zombie(t);
        }
    }
    for t in tracees(tgid).filter(|t| t.state != State::Zombie) {
        if t.pt_opts & crate::signal::PTRACE_O_EXITKILL != 0 {
            kill_proc(t);
        }
        t.ptracer = 0;
        t.pt_seized = false;
        (t.pt_syscall, t.pt_sysemu) = (false, false);
        t.pt_interrupt = false;
        t.stop_step();
        t.sync_cred_work();
        wakeup(pt_chan(t));
    }
}

pub fn stop_chan(leader: &Proc) -> usize {
    leader as *const Proc as usize + 1
}

/// 眠っているスレッドをシグナルで起こす (sleep は EINTR で戻る。sleep_nointr の中なら起こさない: 戻ってから受ける)
pub fn interrupt(t: &mut Proc) {
    match t.state {
        State::Sleeping if !t.nointr && (!t.killable || t.killed) => {
            make_runnable(t);
            rt::place(t, &mut 0);
        }
        // ほかの CPU のユーザーモードで走っている: すぐに戻ってきてもらう
        State::Running => crate::smp::kick(t.cpu),
        _ => {}
    }
}

/// スレッドグループ全体を終わらせる (SIGKILL)
pub fn kill_group(tgid: u32, sig: i32) {
    if let Some(leader) = find(tgid) {
        leader.group_exit.get_or_insert(sig & 0x7f);
    }
    for t in group(tgid).filter(|p| p.state != State::Zombie) {
        kill_proc(t);
    }
}

pub fn threads_of(tgid: u32) -> Vec<&'static mut Proc> {
    group(tgid).filter(|p| p.state != State::Zombie).collect()
}

/// 資格情報が f に合う Proc (スレッドも、回収されるまでのゾンビも) の数 (seccomp の listener: フィルタを使う人)
pub fn count_live(f: impl Fn(&crate::cred::Cred) -> bool) -> usize {
    live().filter(|p| p.state != State::Unused && f(&p.cred)).count()
}

/// 終わったもの (ゾンビ) も
pub fn find_any(pid: u32) -> Option<&'static mut Proc> {
    by_pid(pid)
}

pub fn find_where(f: impl Fn(&Proc) -> bool) -> Option<&'static mut Proc> {
    live().find(|p| p.state != State::Unused && p.state != State::Zombie && f(p))
}

/// いま CPU で走っているもの
pub fn running() -> impl Iterator<Item = &'static mut Proc> {
    ON_CPU.iter().filter_map(|on| on.load(core::sync::atomic::Ordering::Relaxed).checked_sub(1)).map(|i| &mut procs()[i])
}

pub fn find_thread(tid: u32) -> Option<&'static mut Proc> {
    by_pid(tid).filter(|p| p.state != State::Zombie)
}

pub fn find_leader(tgid: u32) -> Option<&'static mut Proc> {
    by_pid(tgid).filter(|p| p.state != State::Zombie && !p.thread)
}

pub fn all_leader_procs() -> Vec<&'static mut Proc> {
    live().filter(|p| p.state != State::Unused && p.state != State::Zombie && !p.thread).collect()
}

/// find_leader と同じだが、終わってまだ回収されていないもの (ゾンビ) も。Linux では回収されるまでいる (kill は 0、
/// getpgid も答える、/proc/PID もある)
pub fn find_leader_any(tgid: u32) -> Option<&'static mut Proc> {
    by_pid(tgid).filter(|p| !p.thread)
}

/// leaders_in_pgrp と同じだが、ゾンビも
pub fn leaders_in_pgrp_any(pgid: u32) -> Vec<u32> {
    pgrp(pgid).map(|p| p.tgid).collect()
}

/// グループ pgid のセッション (Linux の session_of_pgrp: グループにだれもいなければ、その番号のプロセスの)。どちらもなければ None
pub fn session_of_pgrp(pgid: u32) -> Option<u32> {
    pgrp(pgid).next().or_else(|| find_leader_any(pgid)).map(|p| p.sid)
}

/// プロセスグループ pgid が孤児か (Linux の will_become_orphaned_pgrp): グループの中に、親がちがうグループで同じセッションの
/// ものが 1 つもない。終わったもの (ゾンビ) と、親が init のものは数えない。孤児のグループには、端末からの止めるシグナル
/// (SIGTSTP、SIGTTIN、SIGTTOU) の既定の動作をしない (だれも続けさせられないので)
pub fn pgrp_orphaned(pgid: u32) -> bool {
    for p in pgrp(pgid) {
        if p.state == State::Zombie || p.ppid <= 1 {
            continue;
        }
        if let Some(parent) = find_leader_any(p.ppid)
            && parent.pgid != pgid
            && parent.sid == p.sid
        {
            return false;
        }
    }
    true
}

pub fn leaders_in_pgrp(pgid: u32) -> Vec<u32> {
    pgrp(pgid).filter(|p| p.state != State::Zombie).map(|p| p.tgid).collect()
}

pub fn current_leader() -> &'static mut Proc {
    let p = current();
    // 自分が代表なら、表を探さない
    if p.is_leader() {
        return p;
    }
    let tgid = p.tgid;
    find_leader(tgid).unwrap_or_else(current)
}

/// (tgid, 実 uid): siginfo の送り主
pub fn current_ids() -> (u32, u32) {
    match cur() {
        Some(i) => (procs()[i].tgid, procs()[i].cred.uid),
        None => (0, 0),
    }
}

/// いまの EL0 の FP/SIMD レジスタ (ハードウェアにあるもの) を写す / 戻す
pub fn fp_snapshot() -> FpState {
    let mut f = FpState::ZERO;
    unsafe { fp_save(&mut f) };
    f
}

pub fn fp_restore(f: &FpState) {
    unsafe { fp_load(f) };
}

/// いまのプロセスが io_sleepable の中か (プロセスがなければ false)
// [lockless]
pub fn io_sleep_ok() -> bool {
    cur().is_some_and(|i| procs()[i].io_sleep > 0 && procs()[i].awake == 0)
}

/// f のあいだ、ファイルの読み書きも眠らない: ファイルをもとにしたディスク (block.rs の node) の、眠ってはいけない読み書き
pub fn awake<R>(f: impl FnOnce() -> R) -> R {
    current().awake += 1;
    let r = f();
    current().awake -= 1;
    r
}

pub fn awake_on() -> bool {
    cur().is_some_and(|i| procs()[i].awake > 0)
}

/// f のあいだ、ディスクを待つときに眠ってよい (読むだけの道で、RefCell を借りたまま呼ばないところ)
pub fn io_sleepable<R>(f: impl FnOnce() -> R) -> R {
    current().io_sleep += 1;
    let r = f();
    current().io_sleep -= 1;
    r
}

/// いま、書いた人として書き出しを待ってよいか: カーネルのスレッド (書き出しのスレッド、loop) は待たず、読みをやりなおす途中
/// (io_restart) と眠れないところ (noio) でも待たない
pub fn may_throttle() -> bool {
    crate::smp::holding() && cur().is_some_and(|i| !procs()[i].kthread && procs()[i].io_want.is_none() && procs()[i].noio == 0 && procs()[i].awake == 0)
}

/// f のあいだ、書き出し (ext4 の flush) はディスクを眠って待つ (ほかの CPU は大きなロックと ext4 のロックを使える)。
/// 呼ぶのは、RefCell も ext4 の中のものも持っていないところ (fsync、sync、RWF_SYNC の書きのあと、reboot)
pub fn flush_sleepable<R>(f: impl FnOnce() -> R) -> R {
    current().flush_sleep += 1;
    let r = f();
    current().flush_sleep -= 1;
    r
}

/// 書き出しのはじめ: flush_sleepable の印を取って 0 にする (書き出しの中で呼ぶ書き出し: MAP_SHARED のページを書く
/// ときの maybe_flush などは、借りているものがあるので眠らせない)。flush_sleep_restore で戻す
pub fn flush_sleep_take() -> u32 {
    match cur() {
        Some(i) => core::mem::take(&mut procs()[i].flush_sleep),
        None => 0,
    }
}

pub fn flush_sleep_restore(n: u32) {
    if let Some(i) = cur() {
        procs()[i].flush_sleep = n;
    }
}

/// 読みたいブロック: (ファイルシステムの番号, はじめのブロック, 数)
pub type IoWant = (usize, u64, u64);

/// ファイルシステムのブロック [b, b + n) をキャッシュに読む、眠る関数 (extfs が置く: fn(usize, u64, u64) -> bool)
static IO_FETCH: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

fn io_fetch() -> Option<fn(usize, u64, u64) -> bool> {
    let f = IO_FETCH.load(core::sync::atomic::Ordering::Acquire);
    // SAFETY: set_io_fetch が fn(usize, u64, u64) -> bool だけを置く
    (f != 0).then(|| unsafe { core::mem::transmute::<usize, fn(usize, u64, u64) -> bool>(f) })
}

pub fn set_io_fetch(f: fn(usize, u64, u64) -> bool) {
    IO_FETCH.store(f as usize, core::sync::atomic::Ordering::Release);
}

/// io_restart がやりなおす回数の上限 (1 回に少なくとも 1 ブロック進む)
const IO_RESTARTS: usize = 4096;

/// 先に読んでおくもの (io_restart、ready_together) が、読むそばから捨てられて、そろわない人の数
static STARVED: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

/// そろわない人がいるか。キャッシュをみな捨てる人 (vm/drop_caches) は、いなくなるまで待つ: 捨てつづける人がいると、いくつものブロックが
/// いっしょに要るもの (rename) がいつまでも進まず、しまいに大きなロックを持ったままディスクを待っていた (KVM の CI の test/heldread.c)
pub fn io_starved() -> bool {
    STARVED.load(core::sync::atomic::Ordering::Relaxed) != 0
}

/// 落とすまで、そろわない人に数える
struct Starved;

impl Starved {
    fn new() -> Starved {
        STARVED.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        Starved
    }
}

impl Drop for Starved {
    fn drop(&mut self) {
        STARVED.fetch_sub(1, core::sync::atomic::Ordering::Relaxed);
    }
}

/// 読むだけの f を、ディスクを待つあいだは何も持たずに: f がキャッシュにないブロックを読もうとしたら、そこでしくじらせて
/// (io_want。答えは捨てる) 全部ほどいてから、眠って読み、f を頭からやりなおす。f は途中で眠らないので、大きなロックの中で
/// ひとつづきに動く (Linux はディレクトリのロックを持ったまま眠る)。前はパスをたどるあいだの読みが眠れず、USB メモリの
/// 書きが終わるのを、大きなロックを持って回って待っていた。呼ぶのは、借りているもの (RefCell、開いたファイル) も、途中まで
/// 書きかえたものもないところ。f は何度動いても同じもの
pub fn io_restart<R>(mut f: impl FnMut() -> R) -> R {
    let Some(fetch) = io_fetch().filter(|_| cur().is_some_and(|i| procs()[i].io_want.is_none() && procs()[i].noio == 0 && procs()[i].awake == 0)) else { return f() };
    let mut starved = None;
    for i in 0..IO_RESTARTS {
        if i == 32 {
            starved = Some(Starved::new());
        }
        current().io_want = Some((0, 0, 0));
        let r = f();
        match current().io_want.take() {
            Some((fs, b, n)) if n > 0 => {
                // 読めないところ (EIO) は、f にたずねさせる
                if !fetch(fs, b, n) {
                    break;
                }
            }
            _ => return r,
        }
    }
    let r = f();
    drop(starved);
    r
}

/// f (先に眠って読んでおくもの: Inode::ready) を、大きなロックを 1 度も放さずに終わるまでくり返す。あとの 1 つを読むのに眠るあいだに、
/// はじめの 1 つの読んだものが、また捨てられていることがある。もどったときには、みなキャッシュにある。f の引数は、2 度めからか
/// (vfs::ready_or_again: 書き残しが減るのを待つのは 1 度だけ)。前は 8 回であきらめていて、キャッシュを捨てつづける人がいると、
/// 数千回に 1 度はそのまま進んだ。2 度めでもそろわなければ、捨てる人に待ってもらう
pub fn ready_together(mut f: impl FnMut(bool)) {
    let mut _starved = None;
    for k in 0..256 {
        if k == 2 {
            _starved = Some(Starved::new());
        }
        let turn = crate::smp::turn();
        f(k > 0);
        if crate::smp::turn() == turn {
            break;
        }
    }
}

/// io_restart の中なら、fs のブロック [b, b + n) を読みたいと書きとめて true: 読まずに EAGAIN でもどること
pub fn io_want(fs: usize, b: u64, n: u64) -> bool {
    let Some(i) = cur() else { return false };
    match &mut procs()[i].io_want {
        Some(w) => {
            // はじめの 1 つを (しくじったあとの読みは、やりなおしではたずねないかもしれない)
            if w.2 == 0 {
                *w = (fs, b, n);
            }
            true
        }
        None => false,
    }
}

/// 大きなロックなしの道が、ブロック [b, b + n) がキャッシュになくてやめる (ふつうの道へ行く前に、入口が読む: fast_fetch)
// [lockless]
pub fn fast_want(fs: usize, b: u64, n: u64) {
    if let Some(i) = cur() {
        procs()[i].fast_want = Some((fs, b, n));
    }
}

/// 大きなロックの中で: 速い道がほしがったブロックがあれば、眠って読む。読めたら true (速い道をやりなおせる)。
/// シグナルでは起きない (io_sleepable の読み)
pub fn fast_fetch((fs, b, n): IoWant) -> bool {
    io_fetch().is_some_and(|f| f(fs, b, n))
}

/// fast_want を取りだす
pub fn fast_want_take() -> Option<IoWant> {
    current().fast_want.take()
}

/// いまのプロセスは noio の中か: ディスクを読まない (キャッシュになければ EAGAIN。preadv2 の RWF_NOWAIT)
// [lockless]
pub fn noio_on() -> bool {
    cur().is_some_and(|i| procs()[i].noio > 0)
}

// [lockless]
pub fn noio<R>(f: impl FnOnce() -> R) -> R {
    // (休んでいる CPU が、終わったプロセスのものを返すとちゅうなら、いまのプロセスはない: そのまま)
    if try_current().is_none() {
        return f();
    }
    current().noio += 1;
    let r = f();
    current().noio -= 1;
    r
}

/// 同じく dontcache の中か: 新しく読んだものをキャッシュに残さない (RWF_DONTCACHE。前からあったものは残る)
// [lockless]
pub fn dontcache_on() -> bool {
    cur().is_some_and(|i| procs()[i].dontcache > 0)
}

/// いまの read の先読みの知らせ (read_hinted)
pub fn read_hint() -> crate::vfs::FaultRa {
    cur().map_or(crate::vfs::FaultRa::NONE, |i| procs()[i].read_hint)
}

/// f のあいだの読みは、hint のもの (ExtFs::window)
pub fn read_hinted<R>(hint: crate::vfs::FaultRa, f: impl FnOnce() -> R) -> R {
    current().read_hint = hint;
    let r = f();
    current().read_hint = crate::vfs::FaultRa::NONE;
    r
}

pub fn dontcache<R>(f: impl FnOnce() -> R) -> R {
    current().dontcache += 1;
    let r = f();
    current().dontcache -= 1;
    r
}
