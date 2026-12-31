#![no_std]
#![no_main]

extern crate alloc;

mod ipc;
mod aiproc;
mod cgroup;
mod cgroup1;
mod apparmor;
mod audit;
mod auditfilter;
mod perf;
mod ptrace;
mod kcmp;
mod securityfs;
mod efipstore;
mod efirt;
mod efivarfs;
mod trace;
mod fail;
mod oom;
#[macro_use]
mod uart;
mod uhid;
mod fbcon;
mod arch;
mod acpi;
mod aml;
mod kms;
mod kmsg;
mod landlock;
mod lastwords;
mod timerfd;
mod signalfd;
mod sort;
mod shm;
mod msg;
mod newmount;
mod sem;
mod console;
mod tty;
mod devpts;
mod blkq;
#[cfg(aios_yield)]
mod borrows;
#[cfg(aios_cov)]
mod cov;
mod block;
mod blkqueue;
mod cred;
mod cuts;
mod mappers;
mod mntuse;
mod security;
mod debug;
mod defrag;
mod drm;
mod syncobj;
mod edid;
mod crypto;
mod drivers;
mod dtb;
mod efi;
mod epoll;
mod irqact;
mod inotify;
mod entry;
mod exec;
mod extfs;
mod fanotify;
mod fuse;
mod loopdev;
mod fastdir;
mod file;
mod locks;
mod lsm_syscalls;
mod lockstat;
mod quota;
mod fs;
mod futex;
mod heap;
mod home;
mod fasync;
mod tlsf;
mod initrd;
mod kalloc;
mod kstack;
mod kbd;
mod blkcg;
mod memcg;
mod prof;
mod ptable;
mod inet;
mod addrconf;
mod igmp;
mod mld;
mod net;
mod netconf;
mod netif;
mod netlink;
mod nftables;
mod nfhook;
mod conntrack;
mod ctnetlink;
mod pagelist;
mod parts;
mod pidfd;
mod posix_timers;
mod proc;
mod procvm;
mod psi;
mod smp;
mod rt;
mod sched;
mod procfs;
mod ns;
mod nullfs;
mod seccomp;
mod sysfs;
mod sysusb;
mod sysrq;
mod rand;
mod reloc;
mod rseq;
mod sud;
mod aslr;
mod signal;
mod sockdiag;
mod socket;
mod gate;
mod syncookie;
mod tcpinfo;
mod sockfilter;
mod spinlock;
mod splice;
mod cell;
mod statc;
mod swap;
mod syscall;
mod sysctl;
mod sysfile;
mod timer;
mod tmpfs;
mod unix;
mod ntfs;
mod vfat;
mod vfs;
mod input;
mod usbfs;
mod sysscsi;
mod sysacpi;
mod syscpufreq;
mod cputopo;
mod crash;
mod commit;
mod membarrier;
mod hwdog;
mod hwmon;
mod systty;
mod sysmisc;
mod sysmm;
mod hwrng;
mod devkmsg;
mod ged;
mod sndctl;
mod sndmon;
mod sndtimer;
mod sound;
mod module;
mod vdsoelf;
mod vm;
mod watchdog;
mod why;
mod usb;
mod whylog;
mod workingset;

// CPU の種類ごとの部品は、どこからも crate::NAME で
use arch::{cpuvuln, hwdebug, irq, memlayout, mmio, pmu, trap, vdso};
use drivers::bus::{pci, virtio};
use drivers::disk::{ahci, nvme, sd, virtio_blk};
use drivers::gpu::{gpu, simpledrm, virtgpu};
#[cfg(aios_nvidia)]
use drivers::gpu::{nvdrm, nvidia};
use drivers::hwmon::applesmc;
use drivers::input::{playstation, usbhid};
use drivers::net::{ax88772, r8169, virtio_net};
use drivers::rng::{bcm2835_rng, virtio_rng};
use drivers::sound::{hda, virtio_snd};
use drivers::usb::{ehci, usbstor, xhci};
use core::panic::PanicInfo;

#[unsafe(no_mangle)]
// AIOS_TEST_HANG のものは途中で止まるので、そのあとはたどりつかない
#[cfg_attr(aios_test_hang, allow(unreachable_code, unused_variables))]
pub extern "C" fn kmain() -> ! {
    // CPU の番号 (smp::id) は 0
    arch::set_boot_cpu_id();
    // 出力の場所 (UART) は DTB で決まるので、何よりも先に DTB を読む
    let has_dtb = dtb::init();
    // DTB がなければ ACPI の表 (UEFI の機械。UART も SPCR から)
    arch::boot::memory_map(|n, desc| efi::save_memory(n, desc));
    let has_acpi = !has_dtb && acpi::init(arch::boot::rsdp(efi::runtime().acpi20));
    // UEFI から起動したなら、そのコマンドライン (EFI スタブの efi.rs が覚えたもの) を DTB の bootargs より先に
    dtb::set_cmdline(arch::boot::cmdline(efi::cmdline()));
    uart::early_init();
    fbcon::init(efi::screen());
    println!();
    println!("aios {} ({})", env!("AIOS_RELEASE"), core::str::from_utf8(arch::abi::MACHINE).unwrap_or("?"));
    println!("hello from {}", arch::level());
    // AIOS_TEST_HANG=1 でビルドしたもの (test/vm-boot.sh) だけ: aiosd まで来ない新しいカーネルのふりをする
    #[cfg(aios_test_hang)]
    {
        println!("AIOS_TEST_HANG: stopping here on purpose");
        loop {
            core::hint::spin_loop();
        }
    }

    trap::init();
    if has_dtb {
        if let Some((base, size)) = dtb::memory() {
            memlayout::set_ram(base as usize, size as usize);
        }
    }
    if has_acpi {
        // RAM は EFI のメモリマップから。使えないところ (ACPI の表、ランタイムサービス、すき間) はよける
        efi::memory_args();
        if let Some((base, size)) = efi::memory() {
            memlayout::set_ram(base as usize, size as usize);
            memlayout::set_holes(efi::holes());
        }
        efi::reserve_firmware();
    } else {
        // UEFI のランタイムサービスの RAM はよけて (Linux の efi_init と memblock)
        efi::reserve_runtime();
    }
    fbcon::init(efi::screen());
    lastwords::find_kept();
    let early = kalloc::init(heap::boot_extra());
    heap::init(early);
    // 大きなロックなしの stat の表の大きさを RAM から (ほかの CPU とユーザーの前に)
    statc::init();
    workingset::init();
    println!("kalloc: {} pages free", kalloc::nfree());
    // UEFI のランタイムサービス (efivarfs が使う)
    efirt::init();
    entry::register_firmware_fault(efirt::fault);
    // CPU のぜい弱性 (Spectre / Meltdown) と、SSBS の手当て
    cpuvuln::init();
    // コードを書きかえるのはここまで: カーネルのどこも、書けるか走らせられるかのどちらかだけに
    memlayout::protect();
    arch::pstate::init();
    // カーネルのスタックの番地を、カーネルの写像につなぐ (KPTI の nG を決めたあと、最初のプロセスの前に)
    kstack::init();
    println!("initrd: {} entries", initrd::count());
    dtb::summary();
    // 実験のために切ったところ (aios.off=)
    parts::init();
    aslr::init();
    addrconf::boot();
    // LSM をつなぐ (Linux の security_init と CONFIG_LSM="landlock,apparmor": capability は cred.rs の has_cap でいつも先)。
    // 切ったもの (aios.off=) もつなぐ: 動かしたまま入れなおせるように、切ったかはそれぞれがフックの中で見る
    security::register(&landlock::LSM);
    security::register(&apparmor::LSM);
    // seccomp (LSM ではない: Linux の CONFIG_SECCOMP)。切ったもの (aios.off=seccomp) もつなぐ (切るのはシステムコールだけ)
    security::register_seccomp(&seccomp::OPS);
    // audit (LSM ではない: Linux の CONFIG_AUDITSYSCALL)。起動の記録 (audit::init) はいままでどおりあとで
    security::register_audit(&audit::OPS);
    // スワップ (Linux の CONFIG_SWAP)。回収は vm.rs (vmscan)、区画とスロットは swap.rs
    vm::register_swap(&swap::OPS);
    syscall::register(swap::SYSCALLS, swap::sys);
    // なくても動くところが持つシステムコール (Linux の COND_SYSCALL: syscall.rs の表に。置かなければ ENOSYS)
    syscall::register(epoll::SYSCALLS, epoll::sys);
    proc::register_poll_hook(epoll::rang);
    syscall::register(timerfd::SYSCALLS, timerfd::sys);
    syscall::register(signalfd::SYSCALLS, signalfd::sys);
    syscall::register(shm::SYSCALLS, shm::sys);
    syscall::register(msg::SYSCALLS, msg::sys);
    syscall::register(newmount::SYSCALLS, newmount::sys);
    syscall::register(sem::SYSCALLS, sem::sys);
    proc::register_exit_hook(sem::exit);
    ns::register_ipc_gone(ipc::gone);
    ns::register_net_gone(|id| {
        gate::gone(id);
        netconf::gone(id);
    });
    syscall::register(inotify::SYSCALLS, inotify::sys);
    syscall::register(fanotify::SYSCALLS, fanotify::sys);
    // ファイルのロック (Linux の CONFIG_FILE_LOCKING): flock と、fcntl のロック・閉じたときに外すもの (file::FileLocks)
    file::register_locks(&locks::OPS);
    syscall::register(locks::SYSCALLS, locks::sys);
    syscall::register(quota::SYSCALLS, quota::sys);
    // LSM のシステムコール (lsm_*: Linux の security/lsm_syscalls.c、landlock_*: security/landlock/syscalls.c)
    syscall::register(lsm_syscalls::SYSCALLS, lsm_syscalls::sys);
    syscall::register(landlock::SYSCALLS, landlock::sys);
    // splice、tee、sendfile、copy_file_range と、大きなロックなしの splice
    syscall::register(splice::SYSCALLS, splice::sys);
    syscall::register_fast_splice(splice::fast);
    // ptrace (止まるところは signal.rs と proc.rs)
    syscall::register(ptrace::SYSCALLS, ptrace::sys);
    syscall::register(kcmp::SYSCALLS, kcmp::sys);
    syscall::register(procvm::SYSCALLS, procvm::sys);
    // perf_event_open (ソフトウェアの数) と、fork / exit / exec / prctl で知らせてもらうもの
    syscall::register(perf::SYSCALLS, perf::sys);
    proc::register_perf(&perf::HOOKS);
    lastwords::register(net::last_words);
    // ファイルの出来事の知らせ (Linux の fsnotify: vfs::notify) を inotify へ
    vfs::notify::register(&inotify::OPS);
    vfs::notify::register_fan(&fanotify::OPS);
    // AF_UNIX: fd を閉じたあとの gc (システムコールの終わり) と、大きなロックなしの read / write (syscall::fast)
    file::register_release_deferred(unix::gc_check);
    file::on_each_kept(unix::each_sent);
    file::on_each_kept(loopdev::each_kept);
    file::on_each_kept(swap::each_kept);
    file::register_fast_rw_sock(unix::fast_rw);
    syscall::register(socket::SYSCALLS, socket::sys);
    syscall::register(module::SYSCALLS, module::sys);
    // 調べもの (Linux の Kernel hacking: tracepoint と fault-inject、aios の prof) と、しくじったわけをためるもの (whylog)。
    // core は debug.rs と why.rs の入り口を呼び、ここでつなぐ (止まっているあいだは ON を見るだけ)
    debug::register_trace(&trace::OPS);
    debug::register_prof(&prof::OPS);
    debug::register_fail(&fail::OPS);
    why::register_log(&whylog::OPS);
    signal::on_fatal(crash::record);
    debug::register_sysrq(sysrq::handle);

    irq::init();
    irq::enable_ipi();
    timer::init();
    // CPU の PMU (ARMv8 PMUv3: DTB の arm,armv8-pmuv3。割り込みは GIC のあとで)
    pmu::init();
    // itimer と POSIX タイマー (Linux の CONFIG_POSIX_TIMERS)、timerfd
    syscall::register(posix_timers::SYSCALLS, posix_timers::sys);
    timer::every(1, posix_timers::tick);
    timer::every(1, timer::cpu_run);
    timer::on_set(posix_timers::clock_was_set);
    timer::on_set(timerfd::clock_was_set);
    signal::on_dequeue(posix_timers::dequeued);
    signal::on_heard(posix_timers::heard);
    vdso::init();
    // ACPI の機械は RTC を表に書かない (PL031 は DTB だけ): 読めなければ、時刻は EFI の GetTime から (Linux の rtc-efi)。
    // QEMU は PL031 も読めるので、ちがいを出す (test/acpi-boot.sh でたしかめる)。PC では聞かない
    if arch::rtc::EFI && has_acpi && let Some(t) = efirt::get_time() {
        if timer::has_rtc() {
            let rtc = timer::epoch_ns() / 1_000_000_000;
            println!("efi: GetTime {} (the RTC says {}, {}s apart)", t, rtc, t.abs_diff(rtc));
        } else {
            timer::set_realtime(t * 1_000_000_000);
            println!("efi: the time is from GetTime ({})", t);
        }
    }
    uart::init();
    // PCI のバスをたどって BAR を割り当てる (Linux の pci_host_probe と MCFG: /sys/bus/pci に)。virtio-pci の装置を
    // 使うもの (乱数、ディスク、ネット) より前に
    if !parts::off(parts::Part::Pci) {
        pci::init();
        // 装置の番犬: ここから先で固まっても、起こしなおせるように
        drivers::watchdog::init();
    }
    // 乱数: 起動のときのもと (UEFI がくれたもの、DTB の rng-seed、CPU の RNDR) と、乱数の装置 (virtio-rng かラズパイのもの)。
    // 使う人 (ネット、exec) より前に
    efi::take_seed(|b| rand::seed("efi-rng", b));
    rand::init();
    if parts::off(parts::Part::VirtioRng) || !virtio_rng::init() {
        if !parts::off(parts::Part::Bcm2835Rng) {
            bcm2835_rng::init();
        }
    }
    rand::jitter();
    rand::summary();
    // ACPI の電源ボタンと GED (QEMU の system_powerdown: GED の割り込みから AML の _EVT が Notify する。PC では PM1 のボタン)
    ged::init();
    arch::power::prepare(sysacpi::s5, sysacpi::pts5);
    audit::init();
    // 装置のないファイルシステム (Linux の register_filesystem: mount(2) と、起動のときの /proc や /sys が引く)
    vfs::register_filesystem("proc", procfs::mount);
    vfs::register_filesystem("sysfs", sysfs::mount);
    // 部屋やコンテナの /dev/pts (マウントごとに別の端末の組)
    vfs::register_filesystem("devpts", devpts::mount);
    vfs::register_filesystem("securityfs", |_| Ok(securityfs::new_root()));
    vfs::register_filesystem("efivarfs", |_| efivarfs::new_root());
    // cgroup (v1 の名前つきの木: cgroup1.rs。controller は v2 にあるまま) と cgroup2 (分けあう 1 つの木。cgroup.rs)。
    // clone3 の CLONE_INTO_CGROUP の行き先もそこで決める
    vfs::register_filesystem("cgroup", cgroup1::mount);
    vfs::register_filesystem("cgroup2", cgroup::mount);
    // FUSE (/dev/fuse とマウント: fuse.rs)
    vfs::register_filesystem("fuse", fuse::mount);
    vfs::register_filesystem_dev("fuseblk", fuse::mount_blk);
    // ルートのほかの ext4 (Linux の ext4_init_fs の順)
    vfs::register_filesystem_dev("ext3", |s, d, ro| extfs::mount_dev("ext3", s, d, ro));
    vfs::register_filesystem_dev("ext2", |s, d, ro| extfs::mount_dev("ext2", s, d, ro));
    vfs::register_filesystem_dev("ext4", |s, d, ro| extfs::mount_dev("ext4", s, d, ro));
    vfs::register_filesystem_dev("vfat", vfat::mount_dev);
    // mount が装置を見てつける名前は ntfs (Linux では、いまは別の口)
    vfs::register_filesystem_dev("ntfs3", ntfs::mount_dev);
    vfs::register_filesystem_dev("ntfs", ntfs::mount_dev);
    vfs::register_filesystem("fusectl", fuse::mount_ctl);
    fuse::init();
    loopdev::init();
    devkmsg::init();
    // /dev/hwrng (hw_random: 乱数の装置のドライバは、それより前に hwrng.rs に置いている)
    hwrng::init();
    // /dev/uhid (Bluetooth の装置)
    uhid::init();
    // /dev/watchdog (ソフトの番犬。softdog.soft_active_on_boot=1 なら、ここから数える)
    watchdog::init();
    vm::register_sleepy_sync(fuse::sync_fs);
    syscall::register_cgroup_fd(cgroup::into_cgroup);
    // fork とスレッドを作る前に pids.max を (cgroup v2 の pids controller)
    proc::register_fork_hook(cgroup::can_fork);
    // タスクが入った・出た・凍った・とけた: cgroup.events を見なおして知らせる (poll の POLLPRI と inotify)
    proc::register_cgroup_changed(cgroup::changed);
    // cpu controller: 入れものごとの組 (sched.rs) と、走った時間を cpu.max に。期間の終わりに quota を足す
    proc::register_cpu_hooks(proc::CpuHooks { group: cgroup::cpu_group, spend: cgroup::cpu_spend, charge: cgroup::cpuacct_charge });
    // memory controller: CLONE_INTO_CGROUP の子の入れもの、memory.max をこえた charge の回収と OOM、memory.high の回収と
    // 待ち、memory.events のできごと (スワップの swap.max)、v1 の cgroup.event_control のしきい値の知らせ
    memcg::register_hooks(memcg::Hooks {
        of_cgroup: cgroup::mem_of,
        oom: cgroup::mem_oom,
        high: cgroup::mem_high,
        room: cgroup::mem_room,
        event: cgroup::mem_event,
        thresholds: cgroup::mem_thresholds,
    });
    // io controller: CLONE_INTO_CGROUP の子の入れもの
    blkcg::register_hooks(blkcg::Hooks { of_cgroup: cgroup::io_of });
    timer::every(1, cgroup::cpu_period_tick);
    // /dev/stdin や /proc/self/fd/N で、名前のないものを開くとき [quirk tty-root-fdlink] (proc の magic link)
    sysfile::register_fd_link(procfs::fd_link_file);
    // ルート: ディスクがあれば (block::mount_root: Linux の mount_root)、なければ initramfs
    fs::init(block::mount_root());
    // 前の起動が落ちていれば、UEFI の変数に残したもの。これから落ちたら、そこにも残す
    efipstore::init();
    lastwords::register_store(efipstore::save);
    if !parts::off(parts::Part::Net) {
        net::init();
    }

    // ここからは大きなロックを持って (smp.rs)
    smp::lock();
    proc::user_init();
    vfs::start_flusher();
    vm::collapse::start();
    sysrq::start();
    efipstore::start();
    usb::start_hub();
    blkq::hire(block::FsDisk::root().lanes());
    // NVIDIA の GPU (AIOS_NVIDIA をつけてビルドしたものだけ)
    #[cfg(aios_nvidia)]
    nvidia::init();
    smp::start();
    memlayout::check_wx();
    proc::scheduler()
}

fn halt() -> ! {
    loop {
        arch::wait_event();
    }
}

#[panic_handler]
fn panic(info: &PanicInfo) -> ! {
    lastwords::run(|| {
        println!("panic: {}", info);
        backtrace(arch::frame_pointer());
        lastwords::scene();
    })
}

/// フレームポインタ (x29) をたどって、呼んだところの番地を出す (.cargo/config.toml の force-frame-pointers)。
/// addr2line -e カーネルの ELF -f -C 番地 ... で関数と行になる
fn backtrace(fp: usize) {
    // ヒープを使わない (ヒープが足りなくて panic したときにも出せるように)
    print!("backtrace:");
    frames(fp, |lr| print!(" {:#x}", lr));
    println!();
}

/// fp から先の、呼んだところの番地を f に
fn frames(mut fp: usize, mut f: impl FnMut(usize)) {
    for _ in 0..32 {
        if fp % 16 != 0 || !memlayout::is_stack(fp, 16) {
            break;
        }
        let (next, lr) = unsafe { (*(fp as *const usize), *((fp + 8) as *const usize)) };
        if lr == 0 {
            break;
        }
        f(lr);
        if next <= fp {
            break;
        }
        fp = next;
    }
}
