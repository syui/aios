// /sys: デバイスの様子を見せる小さなファイルシステム (Linux の sysfs の、プログラムがよく読むところだけ)
//
//   /sys/block/vda/{size,stat,dev,ro,removable,uevent,...}  ディスク全体 (psutil はここがあるものを数える)。virtio-blk なら
//                                                    Linux と同じく .../virtioN/block/vda へのリンク (ほかはじかに)。
//                                                    /sys/class/block と /sys/dev/block (MA:MI) もそこへのリンク
//   /sys/block/vda/queue/{hw_sector_size,logical_block_size,physical_block_size,rotational}
//   /sys/block/vda/vda1/{size,start,stat,dev,partition,ro,uevent,...}   区画
//   /sys/class/net/{eth0,lo}/{address,mtu,operstate,carrier,ifindex,type,flags,uevent}  .../virtioN/net/eth0 と
//                                                    /sys/devices/virtual/net/lo へのリンク
//   /sys/class/net/IF/statistics/{rx,tx}_{bytes,packets,errors,dropped}
//   /sys/class/input/{inputN,eventN}               virtio-input の装置の .../virtioN/input/inputN (name、id/、capabilities/
//                                                    など: Linux の input_dev) と、その下の eventN へのリンク。
//                                                    /sys/dev/char/13:N も eventN へのリンク
//   /sys/devices/system/cpu/{online,possible,present} と cpuN/online
//   /sys/devices/system/cpu/cpuN/topology/*          同じコアやパッケージの CPU (cputopo.rs)
//   /sys/devices/system/cpu/{cpufreq,intel_pstate}  周波数 (syscpufreq.rs。決めるもののある機械だけ)
//   /sys/devices/system/cpu/vulnerabilities/*       Spectre / Meltdown などの様子 (cpuvuln.rs。Linux 7.3 と同じ 19 のファイル)
//   /sys/kernel/security                             securityfs をかぶせるところ (securityfs.rs)
//   /sys/kernel/mm/transparent_hugepage/*            大きなページ (sysmm.rs)
//   /sys/kernel/cgroup/{delegate,features}           cgroup2 の任せてよいファイルとマウントのオプション (cgroup.rs)
//   /sys/fs/cgroup                                   cgroup2 をかぶせるところ (中は空)
//   /sys/firmware/efi/{fw_platform_size,systab}      UEFI から起動したとき (arm64 の Linux と同じもの。systab は root だけ)
//   /sys/firmware/efi/efivars                        efivarfs をかぶせるところ (efivarfs.rs)
//   /sys/firmware/acpi/tables/SIG                    ACPI で起こしたとき、表そのもの (同じ名前がいくつかなら SSDT1、SSDT2。root だけ)
//   /sys/firmware/acpi/{pm_profile,hotplug/}         Linux と同じ (hotplug/force_remove、container・pci_root・processor/enabled)
//   /sys/module/apparmor/parameters/enabled          Y (aios.off=apparmor なら N。libapparmor の aa_is_enabled が読む)
//   /sys/bus/virtio/{devices/virtioN,drivers/NAME}   virtio の装置 (virtio.rs がバスにのせたもの。Linux の drivers/virtio/
//                                                    virtio.c) と、ドライバ (つかんだ装置へのリンク)
//   /sys/devices/platform/ADDR.virtio_mmio/{driver,driver_override,modalias,uevent,subsystem}  virtio-mmio の装置 (DTB の
//                                                    名前と、Linux と同じ uevent)
//   .../virtioN/{device,vendor,status,features,modalias,uevent,driver,subsystem}
//                                                    virtio の装置 (virtio-mmio の装置か、PCI の装置の下)
//   /sys/dev/char/MA:MI、/sys/class/CLASS/NAME       ドライバが add_chrdev で置いた文字デバイス (DRM の card0 と renderD128:
//                                                    libdrm の drmGetDevices2 が読む)。どちらも次へのリンク:
//   .../virtioN/CLASS/NAME/{uevent,dev,device,subsystem}  (その virtio の装置の下)
//   /sys/bus/platform/{devices/NAME,drivers/NAME,...}  platform の装置 (aios が置くもの: virtio-mmio と DTB の PCI の
//                                                    ホストブリッジ) と、ドライバ (virtio-mmio、pci-host-generic)
//   /sys/bus/pci/{devices/NAME,drivers/NAME,slots,...}  PCI の装置 (pci.rs が見つけたもの。Linux の pci-sysfs.c) と、
//                                                    ドライバ (つかんだ装置へのリンク。装置の driver はそこへのリンク)。装置は
//   /sys/devices/pci0000:00/0000:00:00.0/...         ACPI ならここ、DTB はホストブリッジの platform の装置の下
//                                                    (/sys/devices/platform/4010000000.pcie/pci0000:00)。ブリッジの下は
//                                                    その中に入れ子。pci_bus/0000:BB と /sys/class/pci_bus も
// 大きさはセクタ (512 バイト)、stat は /proc/diskstats の 4 列目からの 17 列と同じ
use crate::vfs::*;
use alloc::format;
use alloc::rc::Rc;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::any::Any;

const EACCES: i64 = 13;
const EBUSY: i64 = 16;
const EOPNOTSUPP: i64 = 95;
const SYSFS_MAGIC: u64 = 0x6265_6572;

/// ディスクのファイル (名前、mode: Linux の disk_attrs と uevent。cache_type と serial は virtio-blk のもの: virtblk_attrs。
/// cache_type は CONFIG_WCE を話しあえば書ける: virtblk_attrs_are_visible)
const DISK_FILES: [(&str, u32); 20] = [
    ("alignment_offset", 0o444),
    ("cache_type", 0o444),
    ("capability", 0o444),
    ("dev", 0o444),
    ("discard_alignment", 0o444),
    ("diskseq", 0o444),
    ("events", 0o444),
    ("events_async", 0o444),
    ("events_poll_msecs", 0o644),
    ("ext_range", 0o444),
    ("hidden", 0o444),
    ("inflight", 0o444),
    ("partscan", 0o444),
    ("range", 0o444),
    ("removable", 0o444),
    ("ro", 0o444),
    ("serial", 0o444),
    ("size", 0o444),
    ("stat", 0o444),
    ("uevent", 0o644),
];
/// ディスクの中の空のディレクトリ (Linux の holders と slaves: 上にのせたもの、下にあるもの)
const DISK_DIRS: [&str; 2] = ["holders", "slaves"];
/// 根のディスクの queue/ のファイルと mode (Linux の queue_attrs と blk_mq_queue_attrs: blk-mq のディスクはみな同じ。
/// io_timeout は timeout のある装置 (NVMe と SD。virtio-blk にはない) だけ。iosched はエレベータのつまみの
/// ディレクトリで、none のときはない)。中身は queue_file、書けるものは blkqueue.rs
const QUEUE_FILES: [(&str, u32); 50] = [
    ("add_random", 0o644),
    ("async_depth", 0o644),
    ("atomic_write_boundary_bytes", 0o444),
    ("atomic_write_max_bytes", 0o444),
    ("atomic_write_unit_max_bytes", 0o444),
    ("atomic_write_unit_min_bytes", 0o444),
    ("chunk_sectors", 0o444),
    ("dax", 0o444),
    ("discard_granularity", 0o444),
    ("discard_max_bytes", 0o644),
    ("discard_max_hw_bytes", 0o444),
    ("discard_zeroes_data", 0o444),
    ("dma_alignment", 0o444),
    ("fua", 0o444),
    ("hw_sector_size", 0o444),
    ("io_poll", 0o644),
    ("io_poll_delay", 0o644),
    ("io_timeout", 0o644),
    ("iosched", 0),
    ("iostats", 0o644),
    ("iostats_passthrough", 0o644),
    ("logical_block_size", 0o444),
    ("max_discard_segments", 0o444),
    ("max_hw_sectors_kb", 0o444),
    ("max_integrity_segments", 0o444),
    ("max_sectors_kb", 0o644),
    ("max_segment_size", 0o444),
    ("max_segments", 0o444),
    ("max_write_streams", 0o444),
    ("minimum_io_size", 0o444),
    ("nomerges", 0o644),
    ("nr_requests", 0o644),
    ("nr_zones", 0o444),
    ("optimal_io_size", 0o444),
    ("physical_block_size", 0o444),
    ("read_ahead_kb", 0o644),
    ("rotational", 0o644),
    ("rq_affinity", 0o644),
    ("scheduler", 0o644),
    ("stable_writes", 0o644),
    ("virt_boundary_mask", 0o444),
    ("write_cache", 0o644),
    ("write_same_max_bytes", 0o444),
    ("write_stream_granularity", 0o444),
    ("write_zeroes_max_bytes", 0o444),
    ("write_zeroes_unmap_max_bytes", 0o644),
    ("write_zeroes_unmap_max_hw_bytes", 0o444),
    ("zone_append_max_bytes", 0o444),
    ("zone_write_granularity", 0o444),
    ("zoned", 0o444),
];

/// queue/ にそのファイルがあるか (io_timeout は timeout のある装置だけ: Linux の queue_attr_visible)
fn queue_has(name: &str) -> bool {
    name != "io_timeout" || crate::block::queue_hw(0).timeout_ms.is_some()
}

/// 根のディスクの queue/ のファイルの中身 (Linux の queue_*_show)。書けるつまみと、それで変わるもの (要求の数、先読み、
/// max_sectors_kb など) は blkqueue.rs、ほかの形は block::limits
fn queue_file(name: &str) -> String {
    if let Some(v) = crate::blkqueue::show(1, &crate::block::queue_hw(0), name) {
        return v;
    }
    let l = crate::block::limits(&crate::block::root_disk());
    let a = crate::block::atomic(crate::block::root_disk().disk);
    match name {
        "atomic_write_boundary_bytes" => format!("{}\n", a.map_or(0, |a| a.boundary)),
        "atomic_write_max_bytes" => format!("{}\n", a.map_or(0, |a| a.max)),
        "atomic_write_unit_max_bytes" => format!("{}\n", a.map_or(0, |a| a.unit_max)),
        "atomic_write_unit_min_bytes" => format!("{}\n", a.map_or(0, |a| a.unit_min)),
        "dma_alignment" => format!("{}\n", l.dma_align),
        "hw_sector_size" | "logical_block_size" => format!("{}\n", l.logical),
        "max_discard_segments" => format!("{}\n", l.discard_segs.max(1)),
        "max_integrity_segments" => format!("{}\n", l.integrity_segs),
        "max_segment_size" => format!("{}\n", u32::MAX),
        "max_segments" => format!("{}\n", l.segments),
        "minimum_io_size" => format!("{}\n", l.io_min),
        "optimal_io_size" => format!("{}\n", l.io_opt),
        "physical_block_size" => format!("{}\n", l.physical),
        "virt_boundary_mask" => format!("{}\n", l.virt_boundary),
        "write_zeroes_max_bytes" => format!("{}\n", l.zeroes_max as u64 * 512),
        "zoned" => "none\n".into(),
        _ => "0\n".into(),
    }
}
/// 区画のファイル (Linux の part_attrs と uevent)
const PART_FILES: [&str; 10] = ["alignment_offset", "dev", "discard_alignment", "inflight", "partition", "ro", "size", "start", "stat", "uevent"];
/// 入力の装置のファイル (Linux の input_dev_attrs と uevent)、capabilities の中 (名前と種類)、id の中 (名前と
/// bustype, vendor, product, version の何番目か)、eventN の中
const INP_FILES: [(&str, u32); 7] =
    [("inhibited", 0o644), ("modalias", 0o444), ("name", 0o444), ("phys", 0o444), ("properties", 0o444), ("uevent", 0o644), ("uniq", 0o444)];
const INP_CAPS: [(&str, u8); 9] = [("abs", 3), ("ev", 0), ("ff", 0x15), ("key", 1), ("led", 0x11), ("msc", 4), ("rel", 2), ("snd", 0x12), ("sw", 5)];
const INP_IDS: [(&str, usize); 4] = [("bustype", 0), ("product", 2), ("vendor", 1), ("version", 3)];
const EVDEV_FILES: [&str; 2] = ["dev", "uevent"];
/// NVMe の controller (nvme0) のファイル (Linux の nvme_dev_attrs で PCIe の装置に見えるものと uevent。admin_timeout、
/// io_timeout、reset_controller と dev (/dev/nvme0) はまだ)
const NVME_FILES: [(&str, u32); 18] = [
    ("address", 0o444),
    ("cntlid", 0o444),
    ("cntrltype", 0o444),
    ("dctype", 0o444),
    ("firmware_rev", 0o444),
    ("kato", 0o444),
    ("model", 0o444),
    ("numa_node", 0o444),
    ("passthru_err_log_enabled", 0o644),
    ("queue_count", 0o444),
    ("quirks", 0o444),
    ("rescan_controller", 0o200),
    ("serial", 0o444),
    ("sqsize", 0o444),
    ("state", 0o444),
    ("subsysnqn", 0o444),
    ("transport", 0o444),
    ("uevent", 0o644),
];
/// NVMe の namespace (nvme0n1) のファイル (Linux の nvme_ns_attrs: uuid、nguid、eui は ID があるときだけ)
const NS_FILES: [(&str, u32); 9] = [
    ("csi", 0o444),
    ("eui", 0o444),
    ("metadata_bytes", 0o444),
    ("nguid", 0o444),
    ("nsid", 0o444),
    ("nuse", 0o444),
    ("passthru_err_log_enabled", 0o644),
    ("uuid", 0o444),
    ("wwid", 0o444),
];
/// NVMe の diag の中 (controller と namespace)
const NVME_DIAG: [[&str; 2]; 2] = [["command_error_count", "reset_count"], ["command_error_count", "command_retries_count"]];
/// diag の数のうち aios が数えないもの (reset_count と command_retries_count: aios は controller をリセットせず、コマンドを
/// やりなおさない。書いた数のまま)
static NVME_KEPT: [core::sync::atomic::AtomicU64; 2] = [core::sync::atomic::AtomicU64::new(0), core::sync::atomic::AtomicU64::new(0)];
/// passthru_err_log_enabled (controller と namespace。aios に passthru のコマンドはないので覚えるだけ)
static NVME_ERR_LOG: [core::sync::atomic::AtomicBool; 2] = [core::sync::atomic::AtomicBool::new(false), core::sync::atomic::AtomicBool::new(false)];
const NET_FILES: [&str; 8] = ["address", "mtu", "operstate", "carrier", "ifindex", "type", "flags", "uevent"];
const NET_STATS: [&str; 8] = ["rx_bytes", "tx_bytes", "rx_packets", "tx_packets", "rx_errors", "tx_errors", "rx_dropped", "tx_dropped"];
const CPU_FILES: [&str; 3] = ["online", "possible", "present"];
const EFI_FILES: [&str; 2] = ["fw_platform_size", "systab"];
/// /sys/kernel/cgroup のファイル
const CG_FILES: [&str; 2] = ["delegate", "features"];
/// /sys/firmware/acpi/hotplug の下 (Linux の container、pci_root、processor のドライバのもの) と、その enabled
/// (Linux の既定: container は 0、ほかは 1。root が 0 か 1 を書ける。aios はそのまま覚えるだけ)
const ACPI_HOTPLUG: [&str; 3] = ["container", "pci_root", "processor"];
static HOTPLUG_ON: [core::sync::atomic::AtomicBool; 3] =
    [core::sync::atomic::AtomicBool::new(false), core::sync::atomic::AtomicBool::new(true), core::sync::atomic::AtomicBool::new(true)];
/// ネットワークのインターフェース: eth0 と lo (番号は netlink と ioctl の SIOCGIFINDEX と同じ: lo 1、eth0 2)
const NETS: [&str; 2] = ["eth0", "lo"];

/// モジュールとして見せるドライバ (NVIDIA: ユーザーの側のライブラリが、/sys/module/nvidia/initstate で動いているかを見る)
static MODULES: crate::spinlock::SpinLock<Vec<&'static str>> = crate::spinlock::SpinLock::new(Vec::new());

#[cfg(aios_nvidia)]
pub fn add_module(name: &'static str) {
    MODULES.lock().push(name);
}

#[derive(Clone, Copy, PartialEq)]
enum Node {
    Root,
    Block,
    Disk,
    DiskFile(u8),
    /// /sys/block/NAME (装置の下のディスクへのリンク)、ディスクの中のリンク (0 device、1 subsystem) と空のディレクトリ
    /// (DISK_DIRS)、区画の subsystem
    BlockLink,
    DiskLink(u8),
    DiskSub(u8),
    PartSubsys(u16),
    /// /sys/class/block と /sys/dev/block、その中のリンク (区画の番号: 0 はディスク)
    ClassBlock,
    ClassBlockLink(u16),
    DevBlock,
    DevBlockLink(u16),
    /// virtio の装置の下の block (0)、net (1) と input (2)
    VDir(u8, u8),
    /// 入力の装置 inputN (input.rs の番号)、そのファイル (INP_FILES)、リンク (0 device、1 subsystem、eventN の 2 device と
    /// 3 subsystem)、中のディレクトリ (0 capabilities、1 id、2 eventN) とその中のファイル
    Inp(u8),
    InpFile(u8, u8),
    InpLink(u8, u8),
    InpSub(u8, u8),
    InpSubFile(u8, u8, u8),
    /// /sys/class/input とその中のリンク (0 inputN、1 eventN)、/sys/dev/char/13:N
    ClassInput,
    ClassInputLink(u8, u8),
    DevCharInput(u8),
    /// PCI の装置 (eth0 の r8169) の下の net
    PciNet,
    /// USB の口の下の net (USB の LAN)
    UsbNet,
    /// NVMe: PCI の装置の下の nvme、controller の nvme0、そのファイル (NVME_FILES)、リンク (0 device、1 subsystem)、diag
    /// (0 controller の、1 namespace の) とその中、nvme0n1 の NVMe のファイル (NS_FILES)、/sys/class/nvme とその中の nvme0
    NvmeDir,
    NvmeCtl,
    NvmeFile(u8),
    NvmeLink(u8),
    NvmeDiag(u8),
    NvmeDiagFile(u8, u8),
    NsFile(u8),
    ClassNvme,
    ClassNvmeLink,
    /// USB の装置の木 (/sys/bus/usb と PCI の装置の下の usbN: sysusb.rs が中を決める)
    Usb(crate::sysusb::U),
    /// USB のストレージの SCSI の木とディスク (/sys/bus/scsi、USB の口の下の hostN: sysscsi.rs が中を決める)
    Scsi(crate::sysscsi::S),
    /// ACPI の装置 (/sys/devices/LNXSYSTM:00、/sys/bus/acpi、firmware_node: sysacpi.rs が中を決める)
    AcpiNs(crate::sysacpi::A),
    /// tty (/sys/class/tty、/sys/devices/virtual/tty、UART の serial-base、/sys/bus/amba: systty.rs が中を決める)
    Tty(crate::systty::T),
    /// 温度とファン (hwmon.rs)
    Hwmon(crate::hwmon::T),
    /// misc の装置 (/sys/class/misc、/sys/devices/virtual/misc、/sys/dev/char の 10:N: sysmisc.rs が中を決める)
    Misc(crate::sysmisc::T),
    /// /sys/kernel/mm (sysmm.rs が中を決める)
    Mm(crate::sysmm::T),
    /// CPU の周波数 (/sys/devices/system/cpu の cpufreq と intel_pstate: syscpufreq.rs が中を決める)
    Freq(crate::syscpufreq::T),
    /// /sys/devices/virtual/input (uhid の入力の装置)
    VirtualInput,
    /// /sys/devices/virtual と net (lo など、装置のないネットのインターフェース)
    Virtual,
    VirtualNet,
    /// ディスクの bdi (Linux の mm/backing-dev.c: /sys/devices/virtual/bdi/MAJ:MIN と /sys/class/bdi)。番号は 0 が根の
    /// ディスク、ほかは block.rs の足したディスク。中のファイル (BDI_FILES) と subsystem
    VirtualBdi,
    Bdi(u8),
    BdiFile(u8, u8),
    BdiLink(u8),
    ClassBdi,
    ClassBdiLink(u8),
    /// /sys/class/net の中のリンク、インターフェースの中のリンク (0 device、1 subsystem)
    ClassNetLink(u8),
    NetLink(u8, u8),
    Queue,
    QueueFile(u8),
    /// queue/iosched (いまのエレベーターのもの) とそのファイル (blkqueue::IOSCHED の番号)
    Iosched,
    IoschedFile(u8),
    /// 区画 (番号)
    Part(u16),
    PartFile(u16, u8),
    Class,
    ClassNet,
    Net(u8),
    NetFile(u8, u8),
    NetStats(u8),
    NetStat(u8, u8),
    Devices,
    System,
    Cpu,
    CpuFile(u8),
    CpuN(u16),
    CpuOnline(u16),
    /// cpuN/topology とそのファイル (cputopo::files の番号)
    CpuTopo(u16),
    CpuTopoFile(u16, u8),
    Vulns,
    Vuln(u8),
    Kernel,
    Security,
    /// /sys/fs、/sys/fs/cgroup、/sys/kernel/cgroup とその中のファイル (CG_FILES の番号)
    Fs,
    FsCgroup,
    /// /sys/fs/fuse と、fusectl のマウント点 connections (Linux の fuse_sysfs_init。どちらも空)
    FsFuse,
    FsFuseConns,
    KernelCgroup,
    KernelCgroupFile(u8),
    Module,
    ModAa,
    ModAaParams,
    ModAaEnabled,
    /// /sys/module/NAME (MODULES の番号) と、その initstate
    Mod(u8),
    ModInit(u8),
    Firmware,
    Efi,
    EfiFile(u8),
    EfiVars,
    /// /sys/firmware/acpi と tables、その中の表 (acpi::sysfs_tables の番号)
    Acpi,
    AcpiTables,
    AcpiTable(u8),
    /// tables/data と tables/dynamic (Linux が作る空のディレクトリ。0 と 1) と /sys/firmware/acpi/pm_profile
    AcpiSub(u8),
    AcpiPmProfile,
    /// /sys/firmware/acpi/hotplug と force_remove (Linux はもう 1 にできない: 0 だけ)
    AcpiHotplug,
    AcpiForceRemove,
    /// hotplug/container、pci_root、processor (Linux の acpi_sysfs_add_hotplug_profile: ドライバの名前) と enabled
    AcpiHp(u8),
    AcpiHpEnabled(u8),
    /// /sys/dev、/sys/dev/char と、その中のリンク (CHRDEVS の番号)
    Dev,
    DevChar,
    DevCharLink(u8),
    /// /sys/bus
    Bus,
    /// /sys/bus/platform と devices、drivers、ファイル (EV_BUS_FILES と同じもの)、devices の中のリンク (platform の装置:
    /// virtio の番号、PLAT_ACPI からの ACPI の装置か PLAT_HOST)、drivers の中のドライバ (PLAT_DRIVERS の番号) と、
    /// そのファイル (DRV_FILES) とリンク (platform の装置)。platform の装置の driver のリンク
    BusPlatform,
    BusPlatDevs,
    BusPlatDrivers,
    BusPlatFile(u8),
    BusPlatLink(u8),
    PlatDrv(u8),
    PlatDrvFile(u8, u8),
    PlatDrvLink(u8, u8),
    PlatDriver(u8),
    /// /sys/bus/event_source (perf の種類: perf.rs の SOURCES) と devices、drivers (空)、ファイル (EV_BUS_FILES)、
    /// devices の中のリンク。/sys/devices/NAME と、そのファイル (EV_DEV_FILES)
    EvBus,
    EvBusDevs,
    EvBusDrivers,
    EvBusFile(u8),
    EvBusLink(u8),
    EvDev(u8),
    EvDevFile(u8, u8),
    /// CPU の PMU (pmu.rs) の cpus と、caps (0)・events (1)・format (2) のディレクトリとその中
    EvPmuCpus,
    EvPmuDir(u8),
    EvPmuEnt(u8, u8),
    /// /sys/devices/platform と、その中の virtio-mmio の装置 (virtio の番号: ADDR.virtio_mmio か LNRO0005:NN) と
    /// ACPI の装置 (PLAT_ACPI から)、そのファイル (HOST_FILES と同じものと PLAT_WAIT) と subsystem
    Platform,
    /// /sys/devices/platform/uevent (Linux の platform_bus の装置のもの。中は空)
    PlatUevent,
    VPlat(u8),
    VPlatFile(u8, u8),
    VPlatSubsys(u8),
    /// ACPI の電源ボタン (PNP0C0C:NN) の input/ (中は inputN)
    VPlatInput(u8),
    /// virtio の装置 virtioN (virtio の番号: virtio-mmio の装置か PCI の装置の下)、そのファイル (VIRTIO_FILES)、
    /// リンク (0 driver、1 subsystem)
    Virtio(u8),
    VirtioFile(u8, u8),
    VirtioLink(u8, u8),
    /// /sys/bus/virtio と devices、drivers、ファイル (EV_BUS_FILES と同じもの)、devices の中のリンク (virtio の番号)、
    /// drivers の中のドライバ (VIRTIO_DRIVERS の番号) と、そのファイル (DRV_FILES) とリンク (virtio の番号)
    BusVirtio,
    BusVirtioDevs,
    BusVirtioDrivers,
    BusVirtioFile(u8),
    BusVirtioLink(u8),
    VirtioDrv(u8),
    VirtioDrvFile(u8, u8),
    VirtioDrvLink(u8, u8),
    /// virtio の装置の下の CLASS のディレクトリ (その装置のその CLASS のはじめの CHRDEVS の番号)
    PlatClass(u8),
    /// 文字デバイスのディレクトリと、その中のもの
    Chr(u8),
    ChrUevent(u8),
    ChrDev(u8),
    ChrDevice(u8),
    ChrSubsys(u8),
    /// /sys/class/CLASS (その CLASS のはじめの番号) と、その中のリンク
    ClassOf(u8),
    ClassLink(u8),
    /// /sys/bus/pci と devices、drivers と slots (0、1: slots は空)、ファイル (pci::BUS_FILES)、devices の中のリンク
    /// (pci::devs の番号)、drivers の中のドライバ (pci::DRIVERS の番号) と、そのファイル (pci::DRIVER_FILES) とリンク
    /// (pci::devs の番号)
    BusPci,
    BusPciDevs,
    BusPciSub(u8),
    BusPciFile(u8),
    BusPciLink(u8),
    BusPciDrv(u8),
    BusPciDrvFile(u8, u8),
    BusPciDrvLink(u8, u8),
    /// DTB のホストブリッジの platform の装置 (4010000000.pcie) と、そのファイル (HOST_FILES) と subsystem
    PciHost,
    PciHostFile(u8),
    PciHostSubsys,
    /// pci0000:00 と、そのファイル (uevent と、ACPI なら waiting_for_supplier)
    PciRoot,
    PciRootFile(u8),
    /// 装置 (pci::devs の番号)、そのファイル (pci::DEV_FILES)、subsystem、link (ASPM。空のディレクトリ)、driver (リンク)
    PciDev(u8),
    PciFile(u8, u8),
    PciSubsys(u8),
    PciDriver(u8),
    PciLinkDir(u8),
    /// BAR のファイル (resourceN、resourceN_wc、rom: pci::bar_file の番号) と、link/ の ASPM (pci::ASPM_FILES の番号)
    PciBar(u8, u8),
    PciAspm(u8, u8),
    /// MSI-X か MSI の割り込み (Linux の msi_irqs/: 割り込みの番号のファイルで、中身は msix か msi。番号は aios の
    /// INTID) と、
    /// その k 番目
    PciMsi(u8),
    PciMsiFile(u8, u8),
    /// pci_bus (ルートのバスは ROOT_BUS、ほかはブリッジの装置の番号) と、その中の 0000:BB、ファイル (PCI_BUS_FILES)、
    /// リンク (0 device、1 subsystem)
    PciBusDir(u8),
    PciBus(u8),
    PciBusFile(u8, u8),
    PciBusLink(u8, u8),
    /// /sys/class/pci_bus と、その中のリンク
    ClassPciBus,
    ClassPciBusLink(u8),
}

/// pci_bus の番号でルートのバスを表すもの (装置は 255 より少ない: pci.rs)
const ROOT_BUS: u8 = 255;
/// DTB のホストブリッジの platform の装置のファイル (Linux の driver と of_node のリンクはない: その先を見せていない)
/// /sys/bus/event_source のファイル (名前、mode): Linux の bus_attrs と uevent
const EV_BUS_FILES: [(&str, u32); 3] = [("drivers_autoprobe", 0o644), ("drivers_probe", 0o200), ("uevent", 0o200)];
/// /sys/devices/NAME (perf の種類) のもの: perf_event_mux_interval_ms、subsystem (リンク)、type、uevent
/// perf の種類 k が CPU の PMU か
fn is_pmu(k: u8) -> bool {
    crate::perf::sources().get(k as usize).is_some_and(|s| s.0 == crate::pmu::name() && crate::pmu::present())
}

const EV_DEV_FILES: [(&str, u32); 4] = [("perf_event_mux_interval_ms", 0o644), ("subsystem", 0o777), ("type", 0o444), ("uevent", 0o644)];
const HOST_FILES: [(&str, u32); 3] = [("driver_override", 0o644), ("modalias", 0o444), ("uevent", 0o644)];
/// pci_bus/0000:BB のファイル (waiting_for_supplier は DTB のルートのバスだけ)
const PCI_BUS_FILES: [(&str, u32); 5] = [("cpuaffinity", 0o444), ("cpulistaffinity", 0o444), ("rescan", 0o200), ("uevent", 0o644), ("waiting_for_supplier", 0o444)];

fn pci_dev(i: u8) -> Result<&'static crate::pci::Dev, i64> {
    crate::pci::devs().get(i as usize).ok_or(-ENOENT)
}

/// virtioN のファイル (名前、mode: Linux の virtio_dev_groups と uevent)
const VIRTIO_FILES: [(&str, u32); 6] = [("device", 0o444), ("features", 0o444), ("modalias", 0o444), ("status", 0o444), ("uevent", 0o644), ("vendor", 0o444)];
/// /sys/bus/virtio/drivers のドライバ (名前、モジュールか: モジュールは読みこんだときだけ。ほかはカーネルの中)
const VIRTIO_DRIVERS: [(&str, bool); 6] =
    [("virtio_blk", false), ("virtio_gpu", true), ("virtio_input", true), ("virtio_net", false), ("virtio_rng", false), ("virtio_snd", true)];
/// ドライバのディレクトリのファイル (Linux の driver_attrs の bind、unbind と uevent: 書くだけ 0200)
const DRV_FILES: [&str; 3] = ["bind", "uevent", "unbind"];
/// /sys/bus/platform/drivers のドライバ (aios が /sys に置く platform の装置のもの: DTB の PCI のホストブリッジ、
/// virtio-mmio、ACPI の UART (ARMH0011)、GED (ACPI0013) と電源ボタン (PNP0C0C): ged.rs。ファームウェアの画面: simpledrm.rs。Mac の
/// SMC (APP0001): applesmc.rs)
const PLAT_DRIVERS: [&str; 7] = ["pci-host-generic", "virtio-mmio", "sbsa-uart", "acpi-ged", "acpi-button", "simple-framebuffer", "applesmc"];
/// platform の装置の番号のうち、PCI のホストブリッジと、ファームウェアの画面 (simple-framebuffer.0。PCI の GPU の画面なら、Linux の
/// sysfb_init と同じく、platform でなくその装置の下) と、ACPI の装置 (sysacpi::plat_dev の番号 + PLAT_ACPI。virtio の
/// 装置のあるものは virtio の番号のほう)。ほかは virtio の番号
const PLAT_HOST: u8 = 255;
const PLAT_FB: u8 = 254;
const PLAT_ACPI: u8 = 128;
/// platform の装置のファイルのうち waiting_for_supplier (ドライバのない ACPI の装置だけ: Linux は fwnode のある装置に
/// 置き、ドライバがつくと消す)
const PLAT_WAIT: u8 = 3;

fn virtio_drivers() -> impl Iterator<Item = usize> {
    (0..VIRTIO_DRIVERS.len()).filter(|&d| !VIRTIO_DRIVERS[d].1 || crate::module::loaded(VIRTIO_DRIVERS[d].0))
}

/// /sys/devices/platform に置くものがあるか (virtio-mmio の装置、ACPI の装置、DTB の PCI のホストブリッジか AMBA の
/// 装置)
fn has_platform() -> bool {
    crate::pci::host().is_some()
        || crate::virtio::devices().iter().any(|d| matches!(d.at, crate::virtio::At::Mmio(_)))
        || crate::sysacpi::plat_count() > 0
        || !crate::systty::platform().is_empty()
}

/// ACPI の UART の platform の装置の番号 (systty.rs の ctrl の親)
fn uart_plat() -> Option<u8> {
    plat_devs().find(|&k| plat_dev(k).is_some_and(|d| crate::systty::under_plat(&d.0).is_some()))
}

/// platform の装置 (virtio の番号、PLAT_ACPI からか PLAT_HOST) の名前と、つながっているドライバ (PLAT_DRIVERS の
/// 番号。aios のドライバのない ACPI の装置は None)
fn plat_dev(k: u8) -> Option<(String, Option<usize>)> {
    if k == PLAT_HOST {
        return crate::pci::host().map(|h| (h.dir.clone(), Some(0)));
    }
    if k == PLAT_FB {
        return crate::simpledrm::sysfs().map(|_| ("simple-framebuffer.0".into(), Some(5)));
    }
    if k >= PLAT_ACPI {
        let (name, hid, node) = crate::sysacpi::plat_dev(k - PLAT_ACPI)?;
        if crate::virtio::devices().iter().any(|d| matches!(d.at, crate::virtio::At::Mmio(pa) if vplat_name(pa) == name)) {
            return None;
        }
        let drv = if hid == "ARMH0011" { Some("sbsa-uart") } else { crate::hwmon::driver(name).or_else(|| crate::ged::driver(node)) };
        return Some((name.into(), drv.and_then(|d| PLAT_DRIVERS.iter().position(|p| *p == d))));
    }
    match vdev(k).ok()?.at {
        crate::virtio::At::Mmio(pa) => Some((vplat_name(pa), Some(1))),
        _ => None,
    }
}

/// ファームウェアの画面のある PCI の装置
fn fb_pci() -> Option<u8> {
    crate::simpledrm::sysfs()?.map(|i| i as u8)
}

/// platform の装置 k の道 (/sys/devices から)
fn plat_path(k: u8) -> Option<String> {
    let name = plat_dev(k)?.0;
    Some(match fb_pci().filter(|_| k == PLAT_FB) {
        Some(i) => format!("{}/{}", crate::pci::path(i as usize), name),
        None => format!("platform/{}", name),
    })
}

/// platform の装置 k から /sys までの ../
fn plat_up(k: u8) -> Option<String> {
    Some("../".repeat(1 + plat_path(k)?.split('/').count()))
}

/// platform のバスの装置 (virtio の番号、PLAT_ACPI から、PLAT_FB か PLAT_HOST)
fn plat_devs() -> impl Iterator<Item = u8> {
    let acpi = crate::sysacpi::plat_count().min((PLAT_FB - PLAT_ACPI) as usize) as u8;
    (0..(crate::virtio::devices().len() as u8).min(PLAT_ACPI))
        .chain(PLAT_ACPI..PLAT_ACPI + acpi)
        .chain([PLAT_FB, PLAT_HOST])
        .filter(|&k| plat_dev(k).is_some())
}

/// platform の装置 name があるか、platform の装置 k の名前 (sysacpi.rs の physical_node と firmware_node)
pub fn plat_exists(name: &str) -> bool {
    plat_devs().any(|k| plat_dev(k).is_some_and(|d| d.0 == name))
}

pub fn plat_name(k: u8) -> Option<String> {
    plat_dev(k).map(|d| d.0)
}

/// virtioN の名前の N (その装置があるときだけ)
fn virtio_num(name: &str) -> Option<u8> {
    let k: u8 = name.strip_prefix("virtio")?.parse().ok()?;
    (vdev(k).is_ok() && name == format!("virtio{}", k)).then_some(k)
}

fn vdev(k: u8) -> Result<crate::virtio::Dev, i64> {
    crate::virtio::devices().get(k as usize).copied().ok_or(-ENOENT)
}

/// virtio-mmio の装置の platform の名前 (Linux の of_device_make_bus_id: 番地とノードの名前)
fn vplat_name(pa: usize) -> String {
    match crate::acpi::present().then(|| crate::acpi::instance("LNRO0005", pa as u64)).flatten() {
        // ACPI: Linux の acpi_create_platform_device は ACPI の装置の名前 (_HID:NN) のまま
        Some(n) => format!("LNRO0005:{:02x}", n),
        None => format!("{:x}.virtio_mmio", pa),
    }
}

/// PCI の装置 i にのっている virtio の装置の番号
fn pci_virtio(i: u8) -> Option<u8> {
    crate::virtio::devices().iter().position(|d| d.at == crate::virtio::At::Pci(i as usize)).map(|k| k as u8)
}

/// virtioN の道 (/sys/devices から) と、その段の数
fn virtio_path(k: u8) -> Option<(String, usize)> {
    let p = match vdev(k).ok()?.at {
        crate::virtio::At::Mmio(pa) => format!("platform/{}/virtio{}", vplat_name(pa), k),
        crate::virtio::At::Pci(i) => format!("{}/virtio{}", crate::pci::path(i), k),
    };
    let n = p.split('/').count();
    Some((p, n))
}

/// /sys/devices から pci0000:00 までの道と、その段の数
fn pci_root_path() -> (String, usize) {
    match crate::pci::host() {
        Some(h) => (format!("platform/{}/pci0000:00", h.dir), 3),
        None => ("pci0000:00".into(), 1),
    }
}

/// pci_bus/0000:BB の道 (/sys/devices から) と、/sys からの段の数
fn pci_bus_path(b: u8) -> Option<(String, usize)> {
    let (root, n) = pci_root_path();
    if b == ROOT_BUS {
        return Some((format!("{}/pci_bus/0000:{:02x}", root, crate::pci::root_bus()?), 1 + n + 2));
    }
    let d = pci_dev(b).ok()?;
    let p = crate::pci::path(b as usize);
    Some((format!("{}/pci_bus/0000:{:02x}", p, d.below?.0), 1 + n + crate::pci::depth(b as usize) + 1 + 2))
}

/// その pci_bus にある、または上がその装置の装置 (None はルートのバス)
fn pci_children(up: Option<usize>) -> impl Iterator<Item = usize> {
    crate::pci::devs().iter().enumerate().filter(move |(_, d)| d.up == up).map(|(i, _)| i)
}

fn pci_bus_files(b: u8) -> impl Iterator<Item = usize> {
    (0..PCI_BUS_FILES.len()).filter(move |&k| k != 4 || (b == ROOT_BUS && crate::pci::host().is_some()))
}

fn pci_root_files() -> impl Iterator<Item = (usize, &'static str)> {
    [(0, "uevent"), (1, "waiting_for_supplier")].into_iter().filter(|&(k, _)| k == 0 || crate::pci::host().is_none())
}

/// DTB のノードの uevent の行 (Linux の of_device_uevent)
fn of_uevent(h: &crate::pci::Host) -> String {
    let mut s = format!("OF_NAME={}\nOF_FULLNAME={}\nOF_TYPE={}\n", h.of_name, h.of_full, h.of_type);
    for (i, c) in h.compat.iter().enumerate() {
        s.push_str(&format!("OF_COMPATIBLE_{}={}\n", i, c));
    }
    s.push_str(&format!("OF_COMPATIBLE_N={}\n", h.compat.len()));
    s
}

/// of:NnameTtypeCcompat... (Linux の of_modalias)
fn of_modalias(h: &crate::pci::Host) -> String {
    let mut s = format!("of:N{}T{}", h.of_name, h.of_type);
    for c in &h.compat {
        s.push('C');
        s.push_str(&c.replace(' ', "_"));
    }
    s
}

/// 文字デバイスを下に置く装置: virtioN の N か、PCI の装置 (pci::devs の番号)、ファームウェアの画面 (PLAT_FB)
#[derive(Clone, Copy, PartialEq)]
pub enum Parent {
    Virtio(usize),
    #[cfg_attr(not(aios_nvidia), allow(dead_code))]
    Pci(usize),
    Fb,
}

impl Parent {
    /// /sys/devices からの道と、その段の数
    fn path(self) -> Option<(String, usize)> {
        match self {
            Parent::Virtio(k) => virtio_path(k as u8),
            Parent::Pci(i) => {
                let p = crate::pci::path(i);
                let n = p.split('/').count();
                Some((p, n))
            }
            Parent::Fb => {
                let p = plat_path(PLAT_FB)?;
                let n = p.split('/').count();
                Some((p, n))
            }
        }
    }

    fn node(self) -> Node {
        match self {
            Parent::Virtio(k) => Node::Virtio(k as u8),
            Parent::Pci(i) => Node::PciDev(i as u8),
            Parent::Fb => Node::VPlat(PLAT_FB),
        }
    }

    /// この装置の下の CLASS の並び (はじめの文字デバイスの番号)
    fn classes(self, l: &[ChrDev]) -> impl Iterator<Item = usize> {
        (0..l.len()).filter(move |&j| l[j].parent == self && first_class_in(l, j))
    }
}

/// ドライバが置く文字デバイス (Linux の device_create のうち、プログラムが読むところ)
#[derive(Clone)]
pub struct ChrDev {
    pub major: u32,
    pub minor: u32,
    /// card0
    pub name: String,
    /// /dev の下の名前 (dri/card0)
    pub devname: String,
    /// uevent の DEVTYPE (drm_minor)
    pub devtype: &'static str,
    /// /sys/class の下の名前 (drm)
    pub class: &'static str,
    pub parent: Parent,
}

static CHRDEVS: crate::spinlock::SpinLock<Vec<ChrDev>> = crate::spinlock::SpinLock::new(Vec::new());

/// 文字デバイスを /sys に (同じ major:minor があれば置きかえる)
pub fn add_chrdev(d: ChrDev) {
    let mut l = CHRDEVS.lock();
    if let Some(o) = l.iter_mut().find(|o| o.major == d.major && o.minor == d.minor) {
        *o = d;
    } else if l.len() < 32 {
        l.push(d);
    }
}

fn chrdevs() -> Vec<ChrDev> {
    CHRDEVS.lock().clone()
}

fn chrdev(i: u8) -> Result<ChrDev, i64> {
    CHRDEVS.lock().get(i as usize).cloned().ok_or(-ENOENT)
}

/// i の CLASS (または装置とその CLASS) を持つはじめの番号か
fn first_class(l: &[ChrDev], i: usize) -> bool {
    !l[..i].iter().any(|o| o.class == l[i].class)
}

fn first_class_in(l: &[ChrDev], i: usize) -> bool {
    !l[..i].iter().any(|o| o.parent == l[i].parent && o.class == l[i].class)
}

pub struct SysInode {
    fs: usize,
    node: Node,
}

/// マウント (data は見ない)
pub fn mount(_data: &str) -> Result<InodeRef, i64> {
    crate::ns::may_mount(crate::proc::try_current().and_then(|p| p.cred.ns.net.as_ref()).map(|n| &n.own))?;
    Ok(Rc::new(SysInode { fs: new_fs_id(), node: Node::Root }))
}

/// ディスクがあるか (区画の表かディスク全体の大きさが読めたとき)
fn has_disk() -> bool {
    !crate::block::parts().is_empty()
}

/// ディスクがのっている virtio の装置 (virtio-blk のとき。ほかのディスクは /sys/block にじかに置く)
fn disk_virtio() -> Option<u8> {
    crate::block::virtio_index().map(|k| k as u8)
}

/// はじめのディスクの NVMe の controller (NVMe のとき。ほかの NVMe は sysscsi.rs に)
fn disk_nvme() -> Option<&'static crate::nvme::Ident> {
    crate::nvme::ident(0).filter(|_| crate::block::on_nvme())
}

/// ディスクが装置の下にあるか (virtio-blk と NVMe: /sys/block/NAME はそこへのリンク、ディスクの中に device)
fn disk_dev() -> bool {
    disk_virtio().is_some() || disk_nvme().is_some()
}

/// NVMe の controller のディレクトリの道 (/sys から) と段の数: devices/PCI の装置/nvme/nvme0
fn nvme_ctl_path() -> Option<(String, usize)> {
    let p = crate::pci::path(disk_nvme()?.pci);
    let n = p.split('/').count();
    Some((format!("devices/{}/nvme/nvme0", p), n + 3))
}

/// nvme0n1 の NVMe のファイル f を置くか (Linux の nvme_ns_attrs_are_visible: uuid は UUID か NGUID、nguid と eui は
/// その ID があるとき)
fn ns_file(d: &crate::nvme::Ident, f: usize) -> bool {
    match NS_FILES[f].0 {
        "uuid" => d.uuid != [0; 16] || d.nguid != [0; 16],
        "nguid" => d.nguid != [0; 16],
        "eui" => d.eui64 != [0; 8],
        _ => true,
    }
}

/// nvme0n1 の NVMe のファイルの番号 (NVMe のディスクで、置くものなら)
fn ns_find(name: &str) -> Option<u8> {
    let d = disk_nvme()?;
    (0..NS_FILES.len()).find(|&f| NS_FILES[f].0 == name && ns_file(d, f)).map(|f| f as u8)
}

/// Linux の %pU (16 バイトを前から、8-4-4-4-12 の小文字の 16 進)
fn pu(b: &[u8; 16]) -> String {
    let h = |r: core::ops::Range<usize>| b[r].iter().map(|c| format!("{:02x}", c)).collect::<String>();
    format!("{}-{}-{}-{}-{}", h(0..4), h(4..6), h(6..8), h(8..10), h(10..16))
}

/// Linux の wwid_show: UUID、NGUID、EUI64 の順に。どれもなければ vendor、serial と model (終わりの空白と NUL を除いて
/// 16 進) と nsid
fn nvme_wwid(d: &crate::nvme::Ident) -> String {
    let hex = |b: &[u8]| b.iter().map(|c| format!("{:02x}", c)).collect::<String>();
    let trim = |b: &[u8]| hex(&b[..b.iter().rposition(|&c| c != b' ' && c != 0).map_or(0, |i| i + 1)]);
    if d.uuid != [0; 16] {
        format!("uuid.{}\n", pu(&d.uuid))
    } else if d.nguid != [0; 16] {
        format!("eui.{}\n", hex(&d.nguid))
    } else if d.eui64 != [0; 8] {
        format!("eui.{}\n", hex(&d.eui64))
    } else {
        format!("nvme.{:04x}-{}-{}-{:08x}\n", d.vid, trim(&d.sn), trim(&d.mn), d.nsid)
    }
}

/// NVMe の diag の数 (w: 0 controller、1 namespace。f: NVME_DIAG の何番目か)
fn nvme_diag(w: u8, f: u8) -> &'static core::sync::atomic::AtomicU64 {
    match (w, f) {
        (0, 0) => &crate::nvme::ADMIN_ERRORS,
        (_, 0) => &crate::nvme::IO_ERRORS,
        (0, _) => &NVME_KEPT[0],
        _ => &NVME_KEPT[1],
    }
}

fn nvme_err_log(w: usize) -> String {
    if NVME_ERR_LOG[w].load(core::sync::atomic::Ordering::Relaxed) { "on\n" } else { "off\n" }.into()
}

/// Linux の kstrtobool (はじめの文字で決まる。on と off は 2 文字め)
pub fn kstrtobool(b: &[u8]) -> Result<bool, i64> {
    match b {
        [b'y' | b'Y' | b't' | b'T' | b'1', ..] | [b'o' | b'O', b'n' | b'N', ..] => Ok(true),
        [b'n' | b'N' | b'f' | b'F' | b'0', ..] | [b'o' | b'O', b'f' | b'F', ..] => Ok(false),
        _ => Err(-EINVAL),
    }
}

/// virtio のドライバの bind と unbind に書く名前 (virtioN。終わりの改行はよい: Linux の sysfs_streq)
fn virtio_arg(b: &[u8]) -> Option<usize> {
    let s = core::str::from_utf8(b).ok()?;
    let n = s.strip_suffix('\n').unwrap_or(s).strip_prefix("virtio")?;
    if n.is_empty() || !n.bytes().all(|c| c.is_ascii_digit()) || (n.len() > 1 && n.starts_with('0')) {
        return None;
    }
    n.parse().ok()
}

/// Linux の kstrtoul の base 0 (0x で始まれば 16 進、0 で始まれば 8 進。前の + と終わりの改行はよい)
pub fn kstrtoul(b: &[u8]) -> Option<u64> {
    let s = core::str::from_utf8(b).ok()?;
    let s = s.strip_suffix('\n').unwrap_or(s);
    let s = s.strip_prefix('+').unwrap_or(s);
    let (r, d) = match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) => (16, h),
        None if s.len() > 1 && s.starts_with('0') => (8, &s[1..]),
        None => (10, s),
    };
    if d.is_empty() || !d.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    u64::from_str_radix(d, r).ok()
}

/// ディスクのディレクトリの道 (/sys から) と、その段の数: virtio-blk なら devices/.../virtioN/block/vda、NVMe なら
/// devices/.../nvme/nvme0/nvme0n1 (Linux と同じ)、ほかは block/NAME
fn disk_path() -> (String, usize) {
    if let Some((p, n)) = nvme_ctl_path() {
        return (format!("{}/{}", p, disk_name()), n + 1);
    }
    match disk_virtio().and_then(virtio_path) {
        Some((p, n)) => (format!("devices/{}/block/{}", p, disk_name()), n + 3),
        None => (format!("block/{}", disk_name()), 2),
    }
}

/// 区画の番号 (0 はディスク) のディレクトリの道 (/sys から)
fn blk_path(num: u16) -> String {
    let d = disk_path().0;
    if num == 0 { d } else { format!("{}/{}", d, part_name(num)) }
}

/// USB の口のディレクトリの下の SCSI のホスト
fn scsi_under(u: crate::sysusb::U) -> Vec<(String, crate::sysscsi::S)> {
    crate::sysusb::intf_of(u).map_or(Vec::new(), |(b, d, i)| crate::sysscsi::usb_children(b, d, i))
}

/// /sys/class の SCSI のもの (usb_storage か ahci が起きてから: sysscsi.rs の present)
fn scsi_classes() -> Vec<(String, crate::sysscsi::S)> {
    if !crate::sysscsi::present() {
        return Vec::new();
    }
    crate::sysscsi::CLASSES.iter().enumerate().map(|(c, x)| (String::from(*x), crate::sysscsi::S::Class(c as u8))).collect()
}

/// from (/sys からのディレクトリ) に置く to へのリンク (Linux の sysfs_get_target_path: from と、to の親の共通の
/// 祖先まで上がる)
pub fn rel(from: &str, to: &str) -> String {
    let f: Vec<&str> = from.split('/').collect();
    let t: Vec<&str> = to.split('/').collect();
    let c = f.iter().zip(&t[..t.len() - 1]).take_while(|(a, b)| a == b).count();
    format!("{}{}", "../".repeat(f.len() - c), t[c..].join("/"))
}

/// bdi のファイル (Linux の bdi_dev_attrs と uevent)
const BDI_FILES: [(&str, u32); 10] = [
    ("max_bytes", 0o644),
    ("max_ratio", 0o644),
    ("max_ratio_fine", 0o644),
    ("min_bytes", 0o644),
    ("min_ratio", 0o644),
    ("min_ratio_fine", 0o644),
    ("read_ahead_kb", 0o644),
    ("stable_pages_required", 0o444),
    ("strict_limit", 0o644),
    ("uevent", 0o644),
];

/// bdi のあるディスク: 名前 (MAJ:MIN) と番号 (0 は根のディスク、ほかは block.rs の足したディスク)
fn bdis() -> Vec<(String, u8)> {
    let mut v = Vec::new();
    if has_disk()
        && let Some((ma, mi)) = crate::block::disk_dev()
    {
        v.push((format!("{}:{}", ma, mi), 0));
    }
    v.extend(crate::block::gendisks().map(|(n, g)| (format!("{}:{}", g.major, g.first_minor), n)));
    v
}

pub fn bdi_name(d: u8) -> Option<String> {
    bdis().into_iter().find(|b| b.1 == d).map(|b| b.0)
}

/// bdi のファイルの中身。max_bytes は書き出しを待つページの上限 (Linux の bdi_get_bytes: max_ratio が 100 なので
/// global_dirty_limits の dirty_thresh。dirty_ratio の 20% を空きのページに)。先読みは Linux の blk_apply_bdi_limits
/// (回るディスク (virtio-blk) は 1 回に運ぶ上限 4 MiB の 2 倍、ほかは 128 KiB。足したディスクはそのドライバの ra_kb)
fn bdi_file(d: u8, f: u8) -> String {
    match BDI_FILES[f as usize].0 {
        "max_bytes" => format!("{}\n", crate::kalloc::nfree() * 20 / 100 * crate::memlayout::PGSIZE),
        "max_ratio" => "100\n".into(),
        "max_ratio_fine" => "1000000\n".into(),
        "read_ahead_kb" => crate::blkqueue::bdi_ra_show(crate::blkqueue::key(d), &crate::block::queue_hw(d)),
        "uevent" => String::new(),
        _ => "0\n".into(),
    }
}

/// ディスクと区画の名前と番号 (/sys/class/block の中: 0 はディスク)
fn blk_names() -> Vec<(String, u16)> {
    let mut v = Vec::new();
    if !crate::block::parts().is_empty() {
        v.push((disk_name(), 0));
    }
    for p in crate::block::parts().into_iter().filter(|p| p.num != 0) {
        v.push((part_name(p.num as u16), p.num as u16));
    }
    v
}

/// 区画の番号 (0 はディスク) の MA:MI (/sys/dev/block の名前)
fn dev_name(num: u16) -> String {
    let (ma, mi) = crate::block::dev_of_part(&crate::block::Part { start: 0, len: 0, num: num as usize, disk: 0 });
    format!("{}:{}", ma, mi)
}

/// eth0 のリンクが上がっているか (virtio-net の status)
fn eth_carrier() -> bool {
    crate::net::carrier().is_none_or(|c| c.0)
}

/// eth0 がのっている virtio の装置 (virtio-net のとき)
fn net_virtio(n: u8) -> Option<u8> {
    if NETS[n as usize] == "eth0" { crate::net::virtio_index().map(|k| k as u8) } else { None }
}

/// eth0 がじかにのっている PCI の装置 (r8169 のとき)
fn net_pci(n: u8) -> Option<u8> {
    match crate::net::parent() {
        Some(crate::net::Parent::Pci(i)) if NETS[n as usize] == "eth0" => Some(i as u8),
        _ => None,
    }
}

/// eth0 がのっている USB の口のディレクトリと、/sys/devices からの道 (USB の LAN のとき)
fn net_usb(n: u8) -> Option<(crate::sysusb::U, String)> {
    match crate::net::parent() {
        Some(crate::net::Parent::Usb(b, d, i)) if NETS[n as usize] == "eth0" => crate::sysusb::intf_dir(b, d, i),
        _ => None,
    }
}

/// USB の口のディレクトリの下に net があるか
fn net_under(u: crate::sysusb::U) -> bool {
    crate::sysusb::intf_of(u).is_some_and(|(b, d, i)| matches!(crate::net::parent(), Some(crate::net::Parent::Usb(x, y, z)) if (x, y, z) == (b, d, i)))
}

/// いまあるインターフェース (NETS の番号)
fn nets() -> impl Iterator<Item = u8> {
    (0..NETS.len() as u8).filter(|&n| NETS[n as usize] != "eth0" || crate::net::present())
}

/// 装置のないインターフェースか (/sys/devices/virtual/net)
fn net_virtual(n: u8) -> bool {
    net_virtio(n).is_none() && net_pci(n).is_none() && net_usb(n).is_none()
}

/// インターフェース n のディレクトリの道 (/sys から) と段の数: virtio-net の eth0 は devices/.../virtioN/net/eth0、r8169 の
/// eth0 は devices/pci0000:00/.../net/eth0、USB の LAN は devices/.../usbN/N-P/N-P:1.0/net/eth0、ほか (lo) は
/// devices/virtual/net/NAME (Linux と同じ)
fn net_path(n: u8) -> (String, usize) {
    let pci = || net_pci(n).map(|i| crate::pci::path(i as usize)).map(|p| (p.clone(), p.split('/').count()));
    let usb = || net_usb(n).map(|(_, p)| (p.clone(), p.split('/').count()));
    match net_virtio(n).and_then(virtio_path).or_else(pci).or_else(usb) {
        Some((p, d)) => (format!("devices/{}/net/{}", p, NETS[n as usize]), d + 3),
        None => (format!("devices/virtual/net/{}", NETS[n as usize]), 4),
    }
}

/// 入力の装置 n (inputN) の /dev/input/eventN の N (Linux と同じく、外した装置の番号はつぎの装置が使う)
fn inp_ev(n: u8) -> usize {
    crate::input::ev(n as usize).unwrap_or(n as usize)
}

/// 入力の装置 n の virtio の番号
fn inp_virtio(n: u8) -> Option<u8> {
    crate::input::virtio_index(n as usize).map(|k| k as u8)
}

/// 入力の装置 n が ACPI の電源ボタンなら、その platform の装置の番号 (PLAT_ACPI から)
fn inp_plat(n: u8) -> Option<u8> {
    let node = crate::ged::button_of(n as usize)?;
    plat_devs().find(|&k| (PLAT_ACPI..PLAT_FB).contains(&k) && crate::sysacpi::plat_dev(k - PLAT_ACPI).is_some_and(|d| d.2 == node))
}

/// /sys に見せる入力の装置 (virtio-input と、USB の HID の装置の下のもの、ACPI の電源ボタン)
fn inps() -> impl Iterator<Item = u8> {
    (0..crate::input::count() as u8).filter(|&n| inp_virtio(n).is_some() || crate::sysusb::input_hid(n as usize).is_some() || inp_plat(n).is_some() || inp_virt(n))
}

/// バスの装置のない入力の装置 (uhid.rs) か: /sys/devices/virtual/input の下
fn inp_virt(n: u8) -> bool {
    crate::input::phys(n as usize).is_some()
}

/// 入力の装置 n のディレクトリの道 (/sys から) と段の数: devices/.../virtioN/input/inputN か、USB の
/// devices/.../N-P:C.I/BBBB:VVVV:PPPP.NNNN/input/inputN、電源ボタンの devices/platform/PNP0C0C:NN/input/inputN
fn inp_path(n: u8) -> Option<(String, usize)> {
    let (p, d) = match (crate::sysusb::input_hid(n as usize), inp_plat(n)) {
        (Some(h), _) => (h.path.clone(), h.path.split('/').count()),
        (None, Some(k)) => (format!("platform/{}", plat_dev(k)?.0), 2),
        (None, None) if inp_virt(n) => ("virtual".into(), 1),
        (None, None) => virtio_path(inp_virtio(n)?)?,
    };
    Some((format!("devices/{}/input/input{}", p, n), d + 3))
}

fn inp_sys(n: u8) -> Result<crate::input::Sys, i64> {
    let mut s = crate::input::sys(n as usize).ok_or(-ENOENT)?;
    if let Some(h) = crate::sysusb::input_hid(n as usize) {
        s.uniq = Some(h.uniq);
    }
    Ok(s)
}

/// 入力の装置 n の phys と uniq (input.rs の EVIOCGPHYS と EVIOCGUNIQ)
pub fn input_strs(n: usize) -> (String, Option<String>) {
    let n = n as u8;
    (inp_phys(n), inp_sys(n).ok().and_then(|s| s.uniq))
}

/// 入力の装置の phys (virtio は virtioN/input0、USB の HID は HID の装置のもの: usb-PCI-PORT/inputI、電源ボタンは
/// HID/button/input0: Linux の acpi_button_probe)
fn inp_phys(n: u8) -> String {
    if let Some(p) = crate::input::phys(n as usize) {
        return p.into();
    }
    if let Some(h) = crate::sysusb::input_hid(n as usize) {
        return h.phys;
    }
    if let Some(d) = inp_plat(n).and_then(|k| crate::sysacpi::plat_dev(k - PLAT_ACPI)) {
        return format!("{}/button/input0", d.1);
    }
    format!("virtio{}/input0", inp_virtio(n).unwrap_or(0))
}

/// Linux の input_print_bitmap: ビットの数を long にそろえて上から、0 でないはじめの long から空白でつなぐ (みな 0 なら 0)
fn bitmap(b: &[u8], max: usize) -> String {
    let w = |i: usize| (0..8).fold(0u64, |a, k| a | (*b.get(i * 8 + k).unwrap_or(&0) as u64) << (8 * k));
    let l: Vec<String> = (0..max.div_ceil(64)).rev().skip_while(|&i| w(i) == 0).map(|i| format!("{:x}", w(i))).collect();
    if l.is_empty() { "0".into() } else { l.join(" ") }
}

/// Linux の input_print_modalias: id と、種類ごとに立っている番号 (キーは KEY_MIN_INTERESTING から)
fn inp_modalias(s: &crate::input::Sys) -> String {
    let mut m = format!("input:b{:04X}v{:04X}p{:04X}e{:04X}-", s.id[0], s.id[1], s.id[2], s.id[3]);
    for (c, t, min) in [('e', 0, 0), ('k', 1, 0x71), ('r', 2, 0), ('a', 3, 0), ('m', 4, 0), ('l', 0x11, 0), ('s', 0x12, 0), ('f', 0x15, 0), ('w', 5, 0)] {
        m.push(c);
        let b = &s.bits[t];
        for i in (min..crate::input::max(t as u8).unwrap_or(0)).filter(|&i| b.get(i / 8).is_some_and(|v| v & (1 << (i % 8)) != 0)) {
            m += &format!("{:X},", i);
        }
    }
    m
}

/// Linux の input_dev_uevent
fn inp_uevent(s: &crate::input::Sys, phys: &str) -> String {
    let i = s.id;
    let mut u = format!("PRODUCT={:x}/{:x}/{:x}/{:x}\nNAME=\"{}\"\n", i[0], i[1], i[2], i[3], s.name);
    u += &format!("PHYS=\"{}\"\n", phys);
    if let Some(q) = &s.uniq {
        u += &format!("UNIQ=\"{}\"\n", q);
    }
    u += &format!("PROP={}\nEV={}\n", bitmap(&s.prop, 0x1f), bitmap(&s.bits[0], 0x1f));
    for (v, t) in [("KEY", 1), ("REL", 2), ("ABS", 3), ("MSC", 4), ("LED", 0x11), ("SND", 0x12), ("FF", 0x15), ("SW", 5)] {
        if s.bits[0].get(t / 8).is_some_and(|b| b & (1 << (t % 8)) != 0) {
            u += &format!("{}={}\n", v, bitmap(&s.bits[t], crate::input::max(t as u8).unwrap_or(0)));
        }
    }
    u + &format!("MODALIAS={}\n", inp_modalias(s))
}

/// ディスクのファイル f を置くか (cache_type と serial は virtio-blk だけ)
fn disk_file(f: usize) -> bool {
    !matches!(DISK_FILES[f].0, "cache_type" | "serial") || disk_virtio().is_some()
}

/// ディスク全体の名前 (vda か mmcblk0)
fn disk_name() -> String {
    crate::block::part_name(&crate::block::Part { start: 0, len: 0, num: 0, disk: 0 }).trim_start_matches("/dev/").to_string()
}

fn part(num: u16) -> Option<crate::block::Part> {
    crate::block::parts().into_iter().find(|p| p.num == num as usize)
}

/// 区画の名前 (vda1、mmcblk0p1)
fn part_name(num: u16) -> String {
    crate::block::part_name(&crate::block::Part { start: 0, len: 0, num: num as usize, disk: 0 }).trim_start_matches("/dev/").to_string()
}

/// /sys/block/*/stat の 17 列 (block.rs の stat_text)
fn stat(num: usize) -> String {
    crate::block::stat_text(&crate::block::io_stats(num))
}

impl SysInode {
    fn child(&self, node: Node) -> InodeRef {
        Rc::new(SysInode { fs: self.fs, node })
    }

    fn ino(&self) -> u64 {
        match self.node {
            Node::Root => 1,
            Node::Block => 2,
            Node::Disk => 3,
            Node::Queue => 4,
            Node::Class => 5,
            Node::ClassNet => 6,
            Node::Devices => 7,
            Node::System => 8,
            Node::Cpu => 9,
            Node::Kernel => 10,
            Node::Security => 11,
            Node::Fs => 32,
            Node::FsCgroup => 33,
            Node::FsFuse => 0xb_0000,
            Node::FsFuseConns => 0xb_0001,
            Node::KernelCgroup => 34,
            Node::KernelCgroupFile(k) => 35 + k as u64,
            Node::Module => 12,
            Node::ModAa => 13,
            Node::ModAaParams => 14,
            Node::ModAaEnabled => 15,
            Node::Mod(i) => 0xb_1000 + i as u64 * 2,
            Node::ModInit(i) => 0xb_1001 + i as u64 * 2,
            Node::Firmware => 16,
            Node::Efi => 17,
            Node::EfiVars => 18,
            Node::Acpi => 25,
            Node::AcpiTables => 26,
            Node::AcpiTable(i) => 0x700 + i as u64,
            Node::AcpiSub(i) => 27 + i as u64,
            Node::AcpiPmProfile => 29,
            Node::AcpiHotplug => 30,
            Node::AcpiForceRemove => 31,
            Node::AcpiHp(i) => 0x780 + 2 * i as u64,
            Node::AcpiHpEnabled(i) => 0x781 + 2 * i as u64,
            Node::EfiFile(i) => 0x400 + i as u64,
            Node::DiskFile(i) => 0x100 + i as u64,
            Node::DiskSub(i) => 0x180 + i as u64,
            Node::DiskLink(i) => 0x190 + i as u64,
            Node::BlockLink => 0x1a0,
            Node::ClassBlock => 0x1a1,
            Node::DevBlock => 0x1a2,
            Node::Virtual => 0x1a3,
            Node::VirtualInput => 0x1a9,
            Node::VirtualNet => 0x1a4,
            Node::VirtualBdi => 1 << 54,
            Node::ClassBdi => 1 << 54 | 1,
            Node::Bdi(d) => 1 << 54 | 2 << 16 | (d as u64) << 8,
            Node::BdiLink(d) => 1 << 54 | 3 << 16 | (d as u64) << 8,
            Node::ClassBdiLink(d) => 1 << 54 | 4 << 16 | (d as u64) << 8,
            Node::BdiFile(d, f) => 1 << 54 | 5 << 16 | (d as u64) << 8 | f as u64,
            Node::ClassBlockLink(n) => 0x4_0000 + n as u64,
            Node::DevBlockLink(n) => 0x4_8000 + n as u64,
            Node::PartSubsys(n) => 0x1_0000 + ((n as u64) << 8) + 0x80,
            Node::NetLink(n, i) => 0x2_0000 + ((n as u64) << 8) + 0x60 + i as u64,
            Node::ClassNetLink(n) => 0x2_0000 + ((n as u64) << 8) + 0x70,
            Node::VDir(k, c) => 0xe_0000 + ((k as u64) << 8) + 0x30 + c as u64,
            Node::Inp(n) => 0x7_0000 + ((n as u64) << 8),
            Node::InpFile(n, f) => 0x7_0000 + ((n as u64) << 8) + 0x10 + f as u64,
            Node::InpLink(n, l) => 0x7_0000 + ((n as u64) << 8) + 0x20 + l as u64,
            Node::InpSub(n, d) => 0x7_0000 + ((n as u64) << 8) + 0x30 + d as u64,
            Node::InpSubFile(n, d, f) => 0x7_0000 + ((n as u64) << 8) + 0x40 + ((d as u64) << 4) + f as u64,
            Node::ClassInput => 0x7_8000,
            Node::ClassInputLink(n, e) => 0x7_8100 + ((n as u64) << 1) + e as u64,
            Node::DevCharInput(n) => 0x7_8200 + n as u64,
            Node::NvmeDir => 0x5_0000,
            Node::NvmeCtl => 0x5_0001,
            Node::ClassNvme => 0x5_0002,
            Node::ClassNvmeLink => 0x5_0003,
            Node::PciNet => 0x5_0004,
            Node::UsbNet => 0x5_0009,
            Node::NvmeFile(f) => 0x5_0100 + f as u64,
            Node::NvmeLink(l) => 0x5_0200 + l as u64,
            Node::NvmeDiag(w) => 0x5_0300 + w as u64,
            Node::NvmeDiagFile(w, f) => 0x5_0400 + ((w as u64) << 4) + f as u64,
            Node::NsFile(f) => 0x5_0500 + f as u64,
            Node::Usb(u) => crate::sysusb::ino(u),
            Node::Scsi(n) => crate::sysscsi::ino(n),
            Node::AcpiNs(a) => crate::sysacpi::ino(a),
            Node::Tty(t) => crate::systty::ino(t),
            Node::Hwmon(t) => crate::hwmon::ino(t),
            Node::Misc(m) => crate::sysmisc::ino(m),
            Node::Mm(m) => crate::sysmm::ino(m),
            Node::Freq(t) => crate::syscpufreq::ino(t),
            Node::QueueFile(i) => 0x200 + i as u64,
            Node::Iosched => 0x240,
            Node::IoschedFile(i) => 0x241 + i as u64,
            Node::CpuFile(i) => 0x300 + i as u64,
            Node::Part(n) => 0x1_0000 + ((n as u64) << 8),
            Node::PartFile(n, i) => 0x1_0000 + ((n as u64) << 8) + 1 + i as u64,
            Node::Net(n) => 0x2_0000 + ((n as u64) << 8),
            Node::NetFile(n, i) => 0x2_0000 + ((n as u64) << 8) + 1 + i as u64,
            Node::NetStats(n) => 0x2_0000 + ((n as u64) << 8) + 0x40,
            Node::NetStat(n, i) => 0x2_0000 + ((n as u64) << 8) + 0x41 + i as u64,
            Node::CpuN(n) => 0x3_0000 + ((n as u64) << 4),
            Node::CpuOnline(n) => 0x3_0000 + ((n as u64) << 4) + 1,
            Node::CpuTopo(n) => 0x3_0000 + ((n as u64) << 4) + 2,
            Node::CpuTopoFile(n, i) => 0x3_8000 + ((n as u64) << 5) + i as u64,
            Node::Vulns => 19,
            Node::Vuln(i) => 0x500 + i as u64,
            Node::Dev => 20,
            Node::DevChar => 21,
            Node::Bus => 22,
            Node::BusPlatform => 23,
            Node::EvBus => 0xa_0000,
            Node::EvBusDevs => 0xa_0001,
            Node::EvBusDrivers => 0xa_0002,
            Node::EvBusFile(k) => 0xa_0004 + k as u64,
            Node::EvBusLink(k) => 0xa_0010 + k as u64,
            Node::EvDev(k) => 0xa_0100 + ((k as u64) << 4),
            Node::EvDevFile(k, f) => 0xa_0100 + ((k as u64) << 4) + 1 + f as u64,
            Node::EvPmuCpus => 0xa_0f00,
            Node::EvPmuDir(d) => 0xa_0f10 + d as u64,
            Node::EvPmuEnt(d, i) => 0xa_1000 + ((d as u64) << 8) + i as u64,
            Node::Platform => 24,
            Node::PlatUevent => 35,
            Node::DevCharLink(i) => 0x6_0000 + ((i as u64) << 5),
            Node::VPlat(k) => 0xe_0000 + ((k as u64) << 8),
            Node::VPlatFile(k, f) => 0xe_0000 + ((k as u64) << 8) + 3 + f as u64,
            Node::PlatDriver(k) => 0xe_0000 + ((k as u64) << 8) + 8,
            Node::VPlatInput(k) => 0xe_0000 + ((k as u64) << 8) + 9,
            Node::BusPlatDevs => 0xf_0001,
            Node::BusPlatDrivers => 0xf_0002,
            Node::BusPlatFile(f) => 0xf_0004 + f as u64,
            Node::BusPlatLink(k) => 0xf_0100 + k as u64,
            Node::PlatDrv(d) => 0xf_1000 + ((d as u64) << 9),
            Node::PlatDrvFile(d, f) => 0xf_1000 + ((d as u64) << 9) + 1 + f as u64,
            Node::PlatDrvLink(d, k) => 0xf_1000 + ((d as u64) << 9) + 0x100 + k as u64,
            Node::VPlatSubsys(k) => 0xe_0000 + ((k as u64) << 8) + 2,
            Node::Virtio(k) => 0xe_0000 + ((k as u64) << 8) + 0x10,
            Node::VirtioFile(k, f) => 0xe_0000 + ((k as u64) << 8) + 0x11 + f as u64,
            Node::VirtioLink(k, l) => 0xe_0000 + ((k as u64) << 8) + 0x20 + l as u64,
            Node::BusVirtio => 0xd_0000,
            Node::BusVirtioDevs => 0xd_0001,
            Node::BusVirtioDrivers => 0xd_0002,
            Node::BusVirtioFile(f) => 0xd_0004 + f as u64,
            Node::BusVirtioLink(k) => 0xd_0100 + k as u64,
            Node::VirtioDrv(d) => 0xd_1000 + ((d as u64) << 8),
            Node::VirtioDrvFile(d, f) => 0xd_1000 + ((d as u64) << 8) + 1 + f as u64,
            Node::VirtioDrvLink(d, k) => 0xd_1000 + ((d as u64) << 8) + 0x10 + k as u64,
            Node::BusPciDrv(d) => 0xc_0000 + ((d as u64) << 12),
            Node::BusPciDrvFile(d, f) => 0xc_0000 + ((d as u64) << 12) + 1 + f as u64,
            Node::BusPciDrvLink(d, i) => 0xc_0000 + ((d as u64) << 12) + 0x100 + i as u64,
            Node::PciDriver(i) => 0x9_0000 + ((i as u64) << 8) + 7,
            Node::PlatClass(i) => 0x6_0000 + ((i as u64) << 5) + 4,
            Node::Chr(i) => 0x6_0000 + ((i as u64) << 5) + 5,
            Node::ChrUevent(i) => 0x6_0000 + ((i as u64) << 5) + 6,
            Node::ChrDev(i) => 0x6_0000 + ((i as u64) << 5) + 7,
            Node::ChrDevice(i) => 0x6_0000 + ((i as u64) << 5) + 8,
            Node::ChrSubsys(i) => 0x6_0000 + ((i as u64) << 5) + 9,
            Node::ClassOf(i) => 0x6_0000 + ((i as u64) << 5) + 10,
            Node::ClassLink(i) => 0x6_0000 + ((i as u64) << 5) + 11,
            Node::BusPci => 0x8_0000,
            Node::BusPciDevs => 0x8_0001,
            Node::BusPciSub(k) => 0x8_0002 + k as u64,
            Node::BusPciFile(k) => 0x8_0004 + k as u64,
            Node::PciHost => 0x8_0010,
            Node::PciHostFile(k) => 0x8_0011 + k as u64,
            Node::PciHostSubsys => 0x8_001a,
            Node::PciRoot => 0x8_0020,
            Node::PciRootFile(k) => 0x8_0021 + k as u64,
            Node::ClassPciBus => 0x8_0030,
            Node::PciDev(i) => 0x9_0000 + ((i as u64) << 8),
            Node::PciSubsys(i) => 0x9_0000 + ((i as u64) << 8) + 1,
            Node::PciLinkDir(i) => 0x9_0000 + ((i as u64) << 8) + 2,
            Node::BusPciLink(i) => 0x9_0000 + ((i as u64) << 8) + 3,
            Node::PciBusDir(i) => 0x9_0000 + ((i as u64) << 8) + 4,
            Node::PciBus(i) => 0x9_0000 + ((i as u64) << 8) + 5,
            Node::ClassPciBusLink(i) => 0x9_0000 + ((i as u64) << 8) + 6,
            Node::PciBusLink(i, k) => 0x9_0000 + ((i as u64) << 8) + 8 + k as u64,
            Node::PciBusFile(i, k) => 0x9_0000 + ((i as u64) << 8) + 0x10 + k as u64,
            Node::PciFile(i, k) => 0x9_0000 + ((i as u64) << 8) + 0x40 + k as u64,
            Node::PciBar(i, k) => 0x9_0000 + ((i as u64) << 8) + 0x80 + k as u64,
            Node::PciAspm(i, k) => 0x9_0000 + ((i as u64) << 8) + 0xa0 + k as u64,
            Node::PciMsi(i) => 0x9_0000 + ((i as u64) << 8) + 0xbf,
            Node::PciMsiFile(i, k) => 0x9_0000 + ((i as u64) << 8) + 0xc0 + k as u64,
        }
    }

    fn is_dir(&self) -> bool {
        matches!(
            self.node,
            Node::Root | Node::Block | Node::Disk | Node::Queue | Node::Part(_) | Node::Class | Node::ClassNet | Node::Net(_) | Node::NetStats(_) | Node::Devices | Node::System | Node::Cpu | Node::Vulns | Node::CpuN(_) | Node::CpuTopo(_) | Node::Kernel | Node::Security | Node::Fs | Node::FsCgroup | Node::FsFuse | Node::FsFuseConns | Node::KernelCgroup | Node::Module | Node::ModAa | Node::ModAaParams | Node::Mod(_) | Node::Firmware | Node::Efi | Node::EfiVars | Node::Acpi | Node::AcpiTables | Node::AcpiSub(_) | Node::AcpiHotplug | Node::AcpiHp(_)
                | Node::Dev | Node::DevChar | Node::Bus | Node::BusPlatform | Node::Platform | Node::VPlat(_) | Node::Virtio(_) | Node::PlatClass(_) | Node::Chr(_) | Node::ClassOf(_)
                | Node::BusVirtio | Node::BusVirtioDevs | Node::BusVirtioDrivers | Node::VirtioDrv(_) | Node::BusPlatDevs | Node::BusPlatDrivers | Node::PlatDrv(_)
                | Node::DiskSub(_) | Node::ClassBlock | Node::DevBlock | Node::VDir(..) | Node::Virtual | Node::VirtualInput | Node::VirtualNet | Node::VPlatInput(_)
                | Node::VirtualBdi | Node::Bdi(_) | Node::ClassBdi | Node::Iosched
                | Node::Inp(_) | Node::InpSub(..) | Node::ClassInput | Node::NvmeDir | Node::NvmeCtl | Node::NvmeDiag(_) | Node::ClassNvme | Node::PciNet | Node::UsbNet
                | Node::BusPci | Node::BusPciDevs | Node::BusPciSub(_) | Node::BusPciDrv(_) | Node::PciHost | Node::PciRoot | Node::PciDev(_) | Node::PciLinkDir(_) | Node::PciMsi(_) | Node::PciBusDir(_) | Node::PciBus(_) | Node::ClassPciBus
                | Node::EvBus | Node::EvBusDevs | Node::EvBusDrivers | Node::EvDev(_) | Node::EvPmuDir(_)
        ) || matches!(self.node, Node::Usb(u) if crate::sysusb::is_dir(u))
            || matches!(self.node, Node::Scsi(n) if crate::sysscsi::is_dir(n))
            || matches!(self.node, Node::AcpiNs(a) if crate::sysacpi::is_dir(a))
            || matches!(self.node, Node::Tty(t) if crate::systty::is_dir(t))
            || matches!(self.node, Node::Hwmon(t) if crate::hwmon::is_dir(t))
            || matches!(self.node, Node::Misc(m) if crate::sysmisc::is_dir(m))
            || matches!(self.node, Node::Mm(m) if crate::sysmm::is_dir(m))
            || matches!(self.node, Node::Freq(t) if crate::syscpufreq::is_dir(t))
    }

    /// 親のディレクトリ (/sys は /sys)
    fn parent(&self) -> Node {
        let l = || chrdevs();
        match self.node {
            Node::Root | Node::Block | Node::Class | Node::Devices | Node::Kernel | Node::Module | Node::Firmware | Node::Dev | Node::Bus | Node::Fs => Node::Root,
            Node::FsCgroup | Node::FsFuse => Node::Fs,
            Node::FsFuseConns => Node::FsFuse,
            Node::KernelCgroup => Node::Kernel,
            Node::KernelCgroupFile(_) => Node::KernelCgroup,
            Node::Disk if disk_nvme().is_some() => Node::NvmeCtl,
            Node::Disk => match disk_virtio() {
                Some(k) => Node::VDir(k, 0),
                None => Node::Block,
            },
            Node::BlockLink => Node::Block,
            Node::DiskFile(_) | Node::Queue | Node::Part(_) | Node::DiskLink(_) | Node::DiskSub(_) => Node::Disk,
            Node::PartSubsys(n) => Node::Part(n),
            Node::ClassBlock => Node::Class,
            Node::ClassBlockLink(_) => Node::ClassBlock,
            Node::DevBlock => Node::Dev,
            Node::DevBlockLink(_) => Node::DevBlock,
            Node::VDir(k, _) => Node::Virtio(k),
            Node::Inp(n) => match (crate::sysusb::input_dir(n as usize), inp_plat(n)) {
                (Some(u), _) => Node::Usb(u),
                (None, Some(k)) => Node::VPlatInput(k),
                (None, None) if inp_virt(n) => Node::VirtualInput,
                (None, None) => Node::VDir(inp_virtio(n).unwrap_or(0), 2),
            },
            Node::InpFile(n, _) | Node::InpLink(n, 0 | 1) | Node::InpSub(n, _) => Node::Inp(n),
            Node::InpLink(n, _) => Node::InpSub(n, 2),
            Node::InpSubFile(n, d, _) => Node::InpSub(n, d),
            Node::ClassInput => Node::Class,
            Node::ClassInputLink(..) => Node::ClassInput,
            Node::DevCharInput(_) => Node::DevChar,
            Node::NvmeDir => Node::PciDev(disk_nvme().map_or(0, |d| d.pci as u8)),
            Node::PciNet => Node::PciDev(net_pci(0).unwrap_or(0)),
            Node::UsbNet => net_usb(0).map_or(Node::Devices, |x| Node::Usb(x.0)),
            Node::NvmeCtl => Node::NvmeDir,
            Node::NvmeFile(_) | Node::NvmeLink(_) | Node::NvmeDiag(0) => Node::NvmeCtl,
            Node::NvmeDiag(_) | Node::NsFile(_) => Node::Disk,
            Node::NvmeDiagFile(w, _) => Node::NvmeDiag(w),
            Node::ClassNvme => Node::Class,
            Node::ClassNvmeLink => Node::ClassNvme,
            Node::Usb(u) => match crate::sysusb::parent(u) {
                crate::sysusb::Up::U(p) => Node::Usb(p),
                crate::sysusb::Up::Bus => Node::Bus,
                crate::sysusb::Up::Pci(i) => Node::PciDev(i as u8),
                crate::sysusb::Up::DevChar => Node::DevChar,
            },
            Node::Scsi(n) => match crate::sysscsi::parent(n) {
                crate::sysscsi::Up::S(p) => Node::Scsi(p),
                crate::sysscsi::Up::Usb(u) => Node::Usb(u),
                crate::sysscsi::Up::Pci(i) => Node::PciDev(i),
                crate::sysscsi::Up::Bus => Node::Bus,
                crate::sysscsi::Up::Class => Node::Class,
                crate::sysscsi::Up::Block => Node::Block,
                crate::sysscsi::Up::ClassBlock => Node::ClassBlock,
                crate::sysscsi::Up::DevBlock => Node::DevBlock,
                crate::sysscsi::Up::DevChar => Node::DevChar,
            },
            Node::AcpiNs(a) => match crate::sysacpi::parent(a) {
                crate::sysacpi::Up::A(p) => Node::AcpiNs(p),
                crate::sysacpi::Up::Devices => Node::Devices,
                crate::sysacpi::Up::Bus => Node::Bus,
                crate::sysacpi::Up::Cpu(n) => Node::CpuN(n),
                crate::sysacpi::Up::PciRoot => Node::PciRoot,
                crate::sysacpi::Up::Plat(k) => Node::VPlat(k),
            },
            Node::Tty(t) => match crate::systty::parent(t) {
                crate::systty::Up::T(p) => Node::Tty(p),
                crate::systty::Up::Class => Node::Class,
                crate::systty::Up::Virtual => Node::Virtual,
                crate::systty::Up::Bus => Node::Bus,
                crate::systty::Up::DevChar => Node::DevChar,
                crate::systty::Up::Platform => Node::Platform,
                crate::systty::Up::Plat => uart_plat().map_or(Node::Platform, Node::VPlat),
            },
            Node::Hwmon(t) => match crate::hwmon::parent(t) {
                crate::hwmon::Up::T(p) => Node::Hwmon(p),
                crate::hwmon::Up::Class => Node::Class,
                crate::hwmon::Up::Plat(name) => plat_devs().find(|&k| plat_dev(k).is_some_and(|d| d.0 == name)).map_or(Node::Platform, Node::VPlat),
            },
            Node::Freq(t) => match crate::syscpufreq::parent(t) {
                crate::syscpufreq::Up::T(p) => Node::Freq(p),
                crate::syscpufreq::Up::Cpu => Node::Cpu,
                crate::syscpufreq::Up::CpuN(n) => Node::CpuN(n),
            },
            Node::Mm(m) => crate::sysmm::parent(m).map_or(Node::Kernel, Node::Mm),
            Node::Misc(m) => match crate::sysmisc::parent(m) {
                crate::sysmisc::Up::T(p) => Node::Misc(p),
                crate::sysmisc::Up::Class => Node::Class,
                crate::sysmisc::Up::Virtual => Node::Virtual,
                crate::sysmisc::Up::DevChar => Node::DevChar,
            },
            Node::Virtual => Node::Devices,
            Node::VirtualNet | Node::VirtualBdi | Node::VirtualInput => Node::Virtual,
            Node::Bdi(_) => Node::VirtualBdi,
            Node::BdiFile(d, _) | Node::BdiLink(d) => Node::Bdi(d),
            Node::ClassBdi => Node::Class,
            Node::ClassBdiLink(_) => Node::ClassBdi,
            Node::ClassNetLink(_) => Node::ClassNet,
            Node::NetLink(n, _) => Node::Net(n),
            Node::QueueFile(_) | Node::Iosched => Node::Queue,
            Node::IoschedFile(_) => Node::Iosched,
            Node::PartFile(n, _) => Node::Part(n),
            Node::ClassNet | Node::ClassOf(_) => Node::Class,
            Node::Net(n) => match net_virtio(n) {
                Some(k) => Node::VDir(k, 1),
                None if net_pci(n).is_some() => Node::PciNet,
                None if net_usb(n).is_some() => Node::UsbNet,
                None => Node::VirtualNet,
            },
            Node::NetFile(n, _) | Node::NetStats(n) => Node::Net(n),
            Node::NetStat(n, _) => Node::NetStats(n),
            Node::System | Node::Platform => Node::Devices,
            Node::PlatUevent => Node::Platform,
            Node::Cpu => Node::System,
            Node::CpuFile(_) | Node::CpuN(_) | Node::Vulns => Node::Cpu,
            Node::CpuOnline(n) | Node::CpuTopo(n) => Node::CpuN(n),
            Node::CpuTopoFile(n, _) => Node::CpuTopo(n),
            Node::Vuln(_) => Node::Vulns,
            Node::Security => Node::Kernel,
            Node::ModAa | Node::Mod(_) => Node::Module,
            Node::ModInit(i) => Node::Mod(i),
            Node::ModAaParams => Node::ModAa,
            Node::ModAaEnabled => Node::ModAaParams,
            Node::Efi | Node::Acpi => Node::Firmware,
            Node::AcpiTables | Node::AcpiPmProfile | Node::AcpiHotplug => Node::Acpi,
            Node::AcpiForceRemove | Node::AcpiHp(_) => Node::AcpiHotplug,
            Node::AcpiHpEnabled(i) => Node::AcpiHp(i),
            Node::AcpiTable(_) | Node::AcpiSub(_) => Node::AcpiTables,
            Node::EfiFile(_) | Node::EfiVars => Node::Efi,
            Node::DevChar => Node::Dev,
            Node::DevCharLink(_) => Node::DevChar,
            Node::BusPlatform | Node::EvBus => Node::Bus,
            Node::EvBusDevs | Node::EvBusDrivers | Node::EvBusFile(_) => Node::EvBus,
            Node::EvBusLink(_) => Node::EvBusDevs,
            Node::EvDev(_) => Node::Devices,
            Node::EvDevFile(k, _) => Node::EvDev(k),
            // PMU は種類の一覧のはじめ (perf::sources)
            Node::EvPmuCpus | Node::EvPmuDir(_) => Node::EvDev(0),
            Node::EvPmuEnt(d, _) => Node::EvPmuDir(d),
            Node::VPlat(PLAT_FB) => fb_pci().map_or(Node::Platform, Node::PciDev),
            Node::VPlat(_) => Node::Platform,
            Node::VPlatFile(k, _) | Node::VPlatSubsys(k) | Node::VPlatInput(k) => Node::VPlat(k),
            Node::PlatDriver(PLAT_HOST) => Node::PciHost,
            Node::PlatDriver(k) => Node::VPlat(k),
            Node::BusPlatDevs | Node::BusPlatDrivers | Node::BusPlatFile(_) => Node::BusPlatform,
            Node::BusPlatLink(_) => Node::BusPlatDevs,
            Node::PlatDrv(_) => Node::BusPlatDrivers,
            Node::PlatDrvFile(d, _) | Node::PlatDrvLink(d, _) => Node::PlatDrv(d),
            Node::Virtio(k) => match vdev(k).map(|d| d.at) {
                Ok(crate::virtio::At::Pci(i)) => Node::PciDev(i as u8),
                _ => Node::VPlat(k),
            },
            Node::VirtioFile(k, _) | Node::VirtioLink(k, _) => Node::Virtio(k),
            Node::BusVirtio => Node::Bus,
            Node::BusVirtioDevs | Node::BusVirtioDrivers | Node::BusVirtioFile(_) => Node::BusVirtio,
            Node::BusVirtioLink(_) => Node::BusVirtioDevs,
            Node::VirtioDrv(_) => Node::BusVirtioDrivers,
            Node::VirtioDrvFile(d, _) | Node::VirtioDrvLink(d, _) => Node::VirtioDrv(d),
            Node::BusPciDrv(_) => Node::BusPciSub(0),
            Node::BusPciDrvFile(d, _) | Node::BusPciDrvLink(d, _) => Node::BusPciDrv(d),
            Node::PciDriver(i) => Node::PciDev(i),
            Node::PlatClass(i) => l().get(i as usize).map_or(Node::Virtio(0), |d| d.parent.node()),
            Node::Chr(i) => {
                let l = l();
                let c = l.get(i as usize).map(|d| (d.parent, d.class));
                Node::PlatClass((0..l.len()).find(|&j| first_class_in(&l, j) && Some((l[j].parent, l[j].class)) == c).unwrap_or(0) as u8)
            }
            Node::ChrUevent(i) | Node::ChrDev(i) | Node::ChrDevice(i) | Node::ChrSubsys(i) => Node::Chr(i),
            Node::BusPci => Node::Bus,
            Node::BusPciDevs | Node::BusPciSub(_) | Node::BusPciFile(_) => Node::BusPci,
            Node::BusPciLink(_) => Node::BusPciDevs,
            Node::PciHost => Node::Platform,
            Node::PciHostFile(_) | Node::PciHostSubsys => Node::PciHost,
            Node::PciRoot => if crate::pci::host().is_some() { Node::PciHost } else { Node::Devices },
            Node::PciRootFile(_) => Node::PciRoot,
            Node::PciDev(i) => match pci_dev(i).ok().and_then(|d| d.up) {
                Some(u) => Node::PciDev(u as u8),
                None => Node::PciRoot,
            },
            Node::PciFile(i, _) | Node::PciSubsys(i) | Node::PciLinkDir(i) | Node::PciBar(i, _) => Node::PciDev(i),
            Node::PciAspm(i, _) => Node::PciLinkDir(i),
            Node::PciMsi(i) => Node::PciDev(i),
            Node::PciMsiFile(i, _) => Node::PciMsi(i),
            Node::PciBusDir(b) => if b == ROOT_BUS { Node::PciRoot } else { Node::PciDev(b) },
            Node::PciBus(b) => Node::PciBusDir(b),
            Node::PciBusFile(b, _) | Node::PciBusLink(b, _) => Node::PciBus(b),
            Node::ClassPciBus => Node::Class,
            Node::ClassPciBusLink(_) => Node::ClassPciBus,
            Node::ClassLink(i) => {
                let l = l();
                let c = l.get(i as usize).map(|d| d.class);
                Node::ClassOf((0..l.len()).find(|&j| first_class(&l, j) && Some(l[j].class) == c).unwrap_or(0) as u8)
            }
        }
    }

    /// シンボリックリンクの先 (リンクでなければ None)
    fn link(&self) -> Option<String> {
        let up = |n: usize| "../".repeat(n);
        if let Node::Usb(u) = self.node {
            return crate::sysusb::link(u);
        }
        if let Node::Scsi(n) = self.node {
            return crate::sysscsi::link(n);
        }
        if let Node::AcpiNs(a) = self.node {
            return crate::sysacpi::link(a);
        }
        if let Node::Tty(t) = self.node {
            return crate::systty::link(t);
        }
        if let Node::Hwmon(t) = self.node {
            return crate::hwmon::link(t);
        }
        if let Node::Misc(m) = self.node {
            return crate::sysmisc::link(m);
        }
        if let Node::Freq(t) = self.node {
            return crate::syscpufreq::link(t);
        }
        match self.node {
            Node::BusPciLink(i) => return Some(format!("../../../devices/{}", crate::pci::path(i as usize))),
            Node::EvBusLink(k) => return Some(format!("../../../devices/{}", crate::perf::sources()[k as usize].0)),
            Node::EvDevFile(_, 1) => return Some("../../bus/event_source".into()),
            Node::VPlatSubsys(k) => return Some(format!("{}bus/platform", plat_up(k)?)),
            Node::PciHostSubsys => return Some("../../../bus/platform".into()),
            Node::BusVirtioLink(k) => return Some(format!("../../../devices/{}", virtio_path(k)?.0)),
            Node::BusPlatLink(k) => return Some(format!("../../../devices/{}", plat_path(k)?)),
            // /sys/block/NAME、/sys/class/block/NAME、/sys/dev/block/MA:MI、/sys/class/net/NAME
            Node::BlockLink => return Some(format!("../{}", disk_path().0)),
            Node::ClassBlockLink(n) | Node::DevBlockLink(n) => return Some(format!("../../{}", blk_path(n))),
            Node::ClassNetLink(n) => return Some(format!("../../{}", net_path(n).0)),
            // /sys/class/input/{inputN,eventN} と /sys/dev/char/13:N、inputN と eventN の device と subsystem
            Node::ClassInputLink(n, 0) => return Some(format!("../../{}", inp_path(n)?.0)),
            Node::ClassInputLink(n, _) | Node::DevCharInput(n) => return Some(format!("../../{}/event{}", inp_path(n)?.0, inp_ev(n))),
            Node::InpLink(n, 0) => match (crate::sysusb::input_hid(n as usize), inp_plat(n)) {
                (Some(h), _) => return Some(format!("../../../{}", h.name)),
                (None, Some(k)) => return Some(format!("../../../{}", plat_dev(k)?.0)),
                (None, None) if inp_virt(n) => return None,
                (None, None) => return Some(format!("../../../virtio{}", inp_virtio(n)?)),
            },
            Node::InpLink(n, 1) => return Some(format!("{}class/input", up(inp_path(n)?.1))),
            Node::InpLink(n, 2) => return Some(format!("../../input{}", n)),
            Node::InpLink(n, _) => return Some(format!("{}class/input", up(inp_path(n)?.1 + 1))),
            // NVMe の controller の device (PCI の装置) と subsystem、/sys/class/nvme/nvme0
            Node::NvmeLink(0) => return Some(format!("../../../{}", crate::pci::devs()[disk_nvme()?.pci].name())),
            Node::NvmeLink(_) => return Some(format!("{}class/nvme", up(nvme_ctl_path()?.1))),
            Node::ClassNvmeLink => return Some(format!("../../{}", nvme_ctl_path()?.0)),
            // ディスクと区画とインターフェースの device (virtioN。NVMe は controller) と subsystem
            Node::DiskLink(2) => return Some(rel(&disk_path().0, &format!("devices/virtual/bdi/{}", bdi_name(0)?))),
            Node::BdiLink(_) => return Some("../../../../class/bdi".into()),
            Node::ClassBdiLink(d) => return Some(format!("../../devices/virtual/bdi/{}", bdi_name(d)?)),
            Node::DiskLink(0) if disk_nvme().is_some() => return Some("../../nvme0".into()),
            Node::DiskLink(0) => return Some(format!("../../../virtio{}", disk_virtio()?)),
            Node::DiskLink(_) => return Some(format!("{}class/block", up(disk_path().1))),
            Node::PartSubsys(_) => return Some(format!("{}class/block", up(disk_path().1 + 1))),
            Node::NetLink(n, 0) if let Some(i) = net_pci(n) => return Some(format!("../../../{}", crate::pci::devs()[i as usize].name())),
            Node::NetLink(n, 0) if let Some((_, p)) = net_usb(n) => return Some(format!("../../../{}", p.rsplit('/').next()?)),
            Node::NetLink(n, 0) => return Some(format!("../../../virtio{}", net_virtio(n)?)),
            Node::NetLink(n, _) => return Some(format!("{}class/net", up(net_path(n).1))),
            Node::PlatDrvLink(_, k) => return Some(format!("../../../../devices/{}", plat_path(k)?)),
            Node::PlatDriver(k) => return Some(format!("{}bus/platform/drivers/{}", plat_up(k)?, PLAT_DRIVERS[plat_dev(k)?.1?])),
            Node::VirtioDrvLink(_, k) => return Some(format!("../../../../devices/{}", virtio_path(k)?.0)),
            // /sys/devices/道/virtioN/driver と subsystem
            Node::VirtioLink(k, 0) => return Some(format!("{}bus/virtio/drivers/{}", up(1 + virtio_path(k)?.1), vdev(k).ok()?.driver?)),
            Node::VirtioLink(k, _) => return Some(format!("{}bus/virtio", up(1 + virtio_path(k)?.1))),
            Node::BusPciDrvLink(_, i) => return Some(format!("../../../../devices/{}", crate::pci::path(i as usize))),
            Node::PciDriver(i) => {
                let d = crate::pci::driver(i as usize)?;
                return Some(format!("{}bus/pci/drivers/{}", up(1 + pci_root_path().1 + crate::pci::depth(i as usize) + 1), crate::pci::DRIVERS[d]));
            }
            // /sys/devices/ROOT/装置.../subsystem
            Node::PciSubsys(i) => return Some(format!("{}bus/pci", up(1 + pci_root_path().1 + crate::pci::depth(i as usize) + 1))),
            Node::PciBusLink(b, 0) => {
                return Some(if b == ROOT_BUS { format!("../../../pci0000:{:02x}", crate::pci::root_bus()?) } else { format!("../../../{}", pci_dev(b).ok()?.name()) });
            }
            Node::PciBusLink(b, _) => return Some(format!("{}class/pci_bus", up(pci_bus_path(b)?.1))),
            Node::ClassPciBusLink(b) => return Some(format!("../../devices/{}", pci_bus_path(b)?.0)),
            _ => {}
        }
        let d = match self.node {
            Node::DevCharLink(i) | Node::ChrDevice(i) | Node::ChrSubsys(i) | Node::ClassLink(i) => chrdev(i).ok()?,
            _ => return None,
        };
        let (p, n) = d.parent.path()?;
        Some(match self.node {
            // .../virtioN/CLASS/NAME/device は virtioN へ
            Node::ChrDevice(_) => format!("../../../{}", p.rsplit('/').next()?),
            Node::ChrSubsys(_) => format!("{}class/{}", up(1 + n + 2), d.class),
            _ => format!("../../devices/{}/{}/{}", p, d.class, d.name),
        })
    }

    fn content(&self) -> Result<String, i64> {
        let ncpu = crate::smp::online().max(1);
        let dev = |num: usize| {
            let (ma, mi) = crate::block::dev_of_part(&crate::block::Part { start: 0, len: 0, num, disk: 0 });
            format!("{}:{}\n", ma, mi)
        };
        Ok(match self.node {
            Node::BdiFile(d, f) => bdi_file(d, f),
            Node::EvBusFile(0) | Node::BusVirtioFile(0) | Node::BusPlatFile(0) => "1\n".into(),
            Node::BusVirtioFile(_) | Node::BusPlatFile(_) => String::new(),
            // 書くだけのもの (Linux は読むために開くと EACCES)
            Node::VirtioDrvFile(..) | Node::BusPciDrvFile(..) | Node::PlatDrvFile(..) => return Err(-EACCES),
            // virtio-mmio と ACPI の platform の装置 (Linux の driver_override_show、modalias_show、of_device_uevent。
            // ACPI で起こしたなら acpi_device_modalias と acpi_device_uevent_modalias。waiting_for_supplier は
            // 待っている装置がないので 0)
            Node::VPlatFile(_, 0) => "(null)\n".into(),
            Node::PlatUevent => String::new(),
            Node::VPlatFile(_, PLAT_WAIT) => "0\n".into(),
            Node::VPlatFile(PLAT_FB, 1) => "platform:simple-framebuffer\n".into(),
            Node::VPlatFile(PLAT_FB, _) => "DRIVER=simple-framebuffer\nMODALIAS=platform:simple-framebuffer\n".into(),
            Node::VPlatFile(k, f) if crate::acpi::present() => {
                let (name, drv) = plat_dev(k).ok_or(-ENOENT)?;
                let m = crate::sysacpi::modalias_of(&name).unwrap_or_default();
                match (f, drv) {
                    (1, _) => format!("{}\n", m),
                    (_, Some(d)) => format!("DRIVER={}\nMODALIAS={}\n", PLAT_DRIVERS[d], m),
                    _ => format!("MODALIAS={}\n", m),
                }
            }
            Node::VPlatFile(_, 1) => "of:Nvirtio_mmioT(null)Cvirtio,mmio\n".into(),
            Node::VPlatFile(k, _) => match vdev(k)?.at {
                crate::virtio::At::Mmio(pa) => format!(
                    "DRIVER=virtio-mmio\nOF_NAME=virtio_mmio\nOF_FULLNAME=/virtio_mmio@{:x}\nOF_COMPATIBLE_0=virtio,mmio\nOF_COMPATIBLE_N=1\nMODALIAS=of:Nvirtio_mmioT(null)Cvirtio,mmio\n",
                    pa
                ),
                _ => String::new(),
            },
            // virtioN (Linux の drivers/virtio/virtio.c の device_show ほか)
            Node::VirtioFile(k, f) => {
                let d = vdev(k)?;
                let alias = format!("virtio:d{:08X}v{:08X}", d.id, d.vendor);
                match VIRTIO_FILES[f as usize].0 {
                    "device" => format!("0x{:04x}\n", d.id),
                    "vendor" => format!("0x{:04x}\n", d.vendor),
                    "status" => format!("0x{:08x}\n", crate::virtio::status(k as usize)),
                    "modalias" => format!("{}\n", alias),
                    // 機能のビットを 0 から (Linux の VIRTIO_FEATURES_MAX: 128)
                    "features" => {
                        let mut t: String = (0..128).map(|b| if b < 64 && d.features >> b & 1 != 0 { '1' } else { '0' }).collect();
                        t.push('\n');
                        t
                    }
                    _ => match d.driver {
                        Some(n) => format!("DRIVER={}\nMODALIAS={}\n", n, alias),
                        None => format!("MODALIAS={}\n", alias),
                    },
                }
            }
            Node::EvBusFile(_) | Node::EvDevFile(_, 3) => String::new(),
            Node::EvDevFile(_, 0) => format!("{}\n", crate::perf::mux_interval_ms()),
            Node::EvDevFile(k, _) => format!("{}\n", crate::perf::sources()[k as usize].1),
            Node::EvPmuCpus => format!("{}\n", crate::pmu::cpus()),
            Node::EvPmuEnt(0, i) => format!("{}\n", crate::pmu::cap(i as usize)),
            Node::EvPmuEnt(1, i) => format!("event=0x{:04x}\n", crate::pmu::events().get(i as usize).ok_or(-ENOENT)?.1),
            Node::EvPmuEnt(_, i) => format!("{}\n", crate::pmu::FORMAT[i as usize].1),
            // Linux の disk_attrs と virtblk_attrs (diskseq はディスクを足した順: aios のディスクは 1 つ)
            Node::DiskFile(i) => match DISK_FILES[i as usize].0 {
                "size" => format!("{}\n", part(0).map_or(0, |p| p.len)),
                "stat" => stat(0),
                "dev" => dev(0),
                "cache_type" => if crate::virtio_blk::writeback(0) == Some(true) { "write back\n" } else { "write through\n" }.into(),
                "diskseq" => "1\n".into(),
                "alignment_offset" => format!("{}\n", crate::block::alignment_offset(&crate::block::root_disk())),
                "discard_alignment" => format!("{}\n", crate::block::discard_alignment(&crate::block::root_disk())),
                "events" | "events_async" | "serial" => String::new(),
                "events_poll_msecs" => "-1\n".into(),
                "ext_range" => "256\n".into(),
                "inflight" => format!("{:8} {:8}\n", 0, 0),
                "partscan" => "1\n".into(),
                "range" => format!("{}\n", crate::block::minors()),
                "ro" => format!("{}\n", crate::block::read_only(&crate::block::root_disk()) as u8),
                "uevent" => {
                    let (ma, mi) = crate::block::dev_of_part(&crate::block::Part { start: 0, len: 0, num: 0, disk: 0 });
                    format!("MAJOR={}\nMINOR={}\nDEVNAME={}\nDEVTYPE=disk\nDISKSEQ=1\n", ma, mi, disk_name())
                }
                _ => "0\n".into(),
            },
            // NVMe の controller (Linux の nvme_dev_attrs: 文字の欄は NUL まで。I/O のキューは 1 つ) と namespace
            // (nvme_ns_attrs。nuse は起こしたときのもの)、diag の数
            Node::NvmeFile(f) => {
                let d = disk_nvme().ok_or(-ENOENT)?;
                let s = |b: &[u8]| format!("{}\n", String::from_utf8_lossy(&b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())]));
                match NVME_FILES[f as usize].0 {
                    "address" => format!("{}\n", crate::pci::devs()[d.pci].name()),
                    "cntlid" => format!("{}\n", d.cntlid),
                    "cntrltype" => format!("{}\n", ["reserved", "io", "discovery", "admin"].get(d.cntrltype as usize).unwrap_or(&"reserved")),
                    "dctype" => format!("{}\n", ["none", "ddc", "cdc"].get(d.dctype as usize).unwrap_or(&"reserved")),
                    "firmware_rev" => s(&d.fr),
                    "model" => s(&d.mn),
                    "serial" => s(&d.sn),
                    "numa_node" => "-1\n".into(),
                    "passthru_err_log_enabled" => nvme_err_log(0),
                    "queue_count" => "2\n".into(),
                    "quirks" => if d.bogus_nid { "bogus_nid\n" } else { "none\n" }.into(),
                    "rescan_controller" => return Err(-EACCES),
                    "sqsize" => format!("{}\n", d.sqsize),
                    "state" => "live\n".into(),
                    "subsysnqn" => format!("{}\n", d.subnqn),
                    "transport" => "pcie\n".into(),
                    "uevent" => "NVME_TRTYPE=pcie\n".into(),
                    _ => "0\n".into(),
                }
            }
            Node::NsFile(f) => {
                let d = disk_nvme().ok_or(-ENOENT)?;
                match NS_FILES[f as usize].0 {
                    "eui" => format!("{}\n", d.eui64.iter().map(|c| format!("{:02x}", c)).collect::<Vec<_>>().join(" ")),
                    "nguid" => format!("{}\n", pu(&d.nguid)),
                    "nsid" => format!("{}\n", d.nsid),
                    "nuse" => format!("{}\n", d.nuse),
                    "passthru_err_log_enabled" => nvme_err_log(1),
                    // UUID がなければ NGUID (Linux の uuid_show: 前からのものとあわせて)
                    "uuid" => format!("{}\n", pu(if d.uuid == [0; 16] { &d.nguid } else { &d.uuid })),
                    "wwid" => nvme_wwid(d),
                    // csi (NVM の 0) と metadata_bytes (aios はメタデータのある形を使わない)
                    _ => "0\n".into(),
                }
            }
            Node::NvmeDiagFile(w, f) => format!("{}\n", nvme_diag(w, f).load(core::sync::atomic::Ordering::Relaxed)),
            Node::QueueFile(i) => queue_file(QUEUE_FILES[i as usize].0),
            Node::IoschedFile(f) => crate::blkqueue::iosched_show(1, &crate::block::queue_hw(0), f as usize)?,
            Node::PartFile(n, i) => {
                let p = part(n).ok_or(-ENOENT)?;
                match PART_FILES[i as usize] {
                    "size" => format!("{}\n", p.len),
                    "start" => format!("{}\n", p.start),
                    "stat" => stat(p.num),
                    "dev" => dev(p.num),
                    "partition" => format!("{}\n", p.num),
                    "ro" => format!("{}\n", crate::block::read_only(&p) as u8),
                    "alignment_offset" => format!("{}\n", crate::block::alignment_offset(&p)),
                    "discard_alignment" => format!("{}\n", crate::block::discard_alignment(&p)),
                    "inflight" => format!("{:8} {:8}\n", 0, 0),
                    "uevent" => {
                        let (ma, mi) = crate::block::dev_of_part(&p);
                        format!("MAJOR={}\nMINOR={}\nDEVNAME={}\nDEVTYPE=partition\nDISKSEQ=1\nPARTN={}\n{}", ma, mi, part_name(n), p.num, crate::block::uevent_info(&p))
                    }
                    _ => "0\n".into(),
                }
            }
            Node::InpFile(n, f) => {
                let s = inp_sys(n)?;
                match INP_FILES[f as usize].0 {
                    "inhibited" => format!("{}\n", s.inhibited as u8),
                    "modalias" => format!("{}\n", inp_modalias(&s)),
                    "name" => format!("{}\n", s.name),
                    "phys" => format!("{}\n", inp_phys(n)),
                    "properties" => format!("{}\n", bitmap(&s.prop, 0x1f)),
                    "uevent" => inp_uevent(&s, &inp_phys(n)),
                    _ => format!("{}\n", s.uniq.unwrap_or_default()),
                }
            }
            Node::InpSubFile(n, 0, f) => {
                let t = INP_CAPS[f as usize].1;
                format!("{}\n", bitmap(&inp_sys(n)?.bits[t as usize], crate::input::max(t).unwrap_or(0)))
            }
            Node::InpSubFile(n, 1, f) => format!("{:04x}\n", inp_sys(n)?.id[INP_IDS[f as usize].1]),
            Node::InpSubFile(n, _, 0) => format!("13:{}\n", 64 + inp_ev(n)),
            Node::InpSubFile(n, _, _) => format!("MAJOR=13\nMINOR={}\nDEVNAME=input/event{}\n", 64 + inp_ev(n), inp_ev(n)),
            Node::NetFile(n, i) => {
                let lo = NETS[n as usize] == "lo";
                match NET_FILES[i as usize] {
                    "address" => {
                        let m = if lo { [0; 6] } else { crate::net::mac().unwrap_or([0; 6]) };
                        format!("{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}\n", m[0], m[1], m[2], m[3], m[4], m[5])
                    }
                    "mtu" => if lo { "65536\n".into() } else { "1500\n".into() },
                    // eth0 は virtio-net の status のリンク (下がっていれば IF_OPER_DOWN と carrier 0)
                    "operstate" if lo => "unknown\n".into(),
                    "operstate" => if eth_carrier() { "up\n".into() } else { "down\n".into() },
                    "carrier" => if lo || eth_carrier() { "1\n".into() } else { "0\n".into() },
                    "ifindex" => format!("{}\n", if lo { crate::netlink::LO_INDEX } else { crate::netlink::ETH_INDEX }),
                    // ARPHRD_LOOPBACK と ARPHRD_ETHER
                    "type" => if lo { "772\n".into() } else { "1\n".into() },
                    "uevent" => format!("INTERFACE={}\nIFINDEX={}\n", NETS[n as usize], if lo { crate::netlink::LO_INDEX } else { crate::netlink::ETH_INDEX }),
                    // dev->flags (Linux は IFF_RUNNING を入れない): IFF_UP | IFF_LOOPBACK と IFF_UP | IFF_BROADCAST | IFF_MULTICAST
                    _ => if lo { "0x9\n".into() } else { "0x1003\n".into() },
                }
            }
            Node::NetStat(n, i) => {
                let s = crate::net::stats(NETS[n as usize] == "lo");
                let v = match NET_STATS[i as usize] {
                    "rx_bytes" => s[0],
                    "rx_packets" => s[1],
                    "tx_bytes" => s[2],
                    "tx_packets" => s[3],
                    _ => 0,
                };
                format!("{}\n", v)
            }
            Node::ChrUevent(i) => {
                let d = chrdev(i)?;
                format!("MAJOR={}\nMINOR={}\nDEVNAME={}\nDEVTYPE={}\n", d.major, d.minor, d.devname, d.devtype)
            }
            Node::ChrDev(i) => {
                let d = chrdev(i)?;
                format!("{}:{}\n", d.major, d.minor)
            }
            Node::CpuFile(_) => if ncpu == 1 { "0\n".into() } else { format!("0-{}\n", ncpu - 1) },
            Node::CpuOnline(_) => "1\n".into(),
            Node::CpuTopoFile(n, i) => crate::cputopo::show(n as usize, i),
            Node::BusPciFile(k) => crate::pci::bus_file(k as usize),
            Node::PciFile(i, f) => pci_dev(i)?.file(f as usize),
            Node::PciMsiFile(i, _) => if crate::pci::msi_irqs(i as usize).is_none_or(|m| m.2) { "msix\n" } else { "msi\n" }.into(),
            Node::PciAspm(i, k) => crate::pci::aspm_file(i as usize, k as usize).ok_or(-ENOENT)?,
            Node::PciRootFile(k) => if k == 0 { String::new() } else { "0\n".into() },
            Node::PciBusFile(b, k) => match PCI_BUS_FILES[k as usize].0 {
                "cpuaffinity" => crate::pci::cpus(false),
                "cpulistaffinity" => crate::pci::cpus(true),
                "waiting_for_supplier" => "0\n".into(),
                // DTB のルートのバスは、ホストブリッジのノード (Linux の of_device_uevent)
                "uevent" => match crate::pci::host().filter(|_| b == ROOT_BUS) {
                    Some(h) => of_uevent(h),
                    None => String::new(),
                },
                _ => String::new(),
            },
            Node::PciHostFile(k) => {
                let h = crate::pci::host().ok_or(-ENOENT)?;
                match HOST_FILES[k as usize].0 {
                    "driver_override" => "(null)\n".into(),
                    "modalias" => format!("{}\n", of_modalias(h)),
                    _ => format!("DRIVER=pci-host-generic\n{}MODALIAS={}\n", of_uevent(h), of_modalias(h)),
                }
            }
            Node::Vuln(i) => crate::cpuvuln::show(VULN_FILES[i as usize]),
            Node::KernelCgroupFile(0) => crate::cgroup::delegate_text().into(),
            Node::KernelCgroupFile(_) => crate::cgroup::features_text().into(),
            Node::ModInit(_) => "live\n".into(),
            Node::ModAaEnabled => if crate::parts::off(crate::parts::Part::Apparmor) { "N\n".into() } else { "Y\n".into() },
            Node::EfiFile(0) => "64\n".into(),
            // FADT の Preferred_PM_Profile (Linux の acpi_show_profile)
            Node::AcpiPmProfile => format!("{}\n", crate::acpi::pm_profile()),
            Node::AcpiForceRemove => "0\n".into(),
            Node::AcpiHpEnabled(i) => format!("{}\n", HOTPLUG_ON[i as usize].load(core::sync::atomic::Ordering::Relaxed) as u8),
            // 設定テーブルの ACPI と SMBIOS (Linux の systab_show の順)
            Node::EfiFile(_) => {
                if !crate::cred::current().capable(crate::cred::CAP_DAC_READ_SEARCH) {
                    return Err(-EACCES);
                }
                let rt = crate::efi::runtime();
                let mut t = String::new();
                for (k, v) in [("ACPI20", rt.acpi20), ("ACPI", rt.acpi), ("SMBIOS3", rt.smbios3), ("SMBIOS", rt.smbios)] {
                    if v != 0 {
                        t.push_str(&format!("{}={:#x}\n", k, v));
                    }
                }
                t
            }
            _ => return Err(-EISDIR),
        })
    }
}

impl Inode for SysInode {
    fn reveals(&self) -> bool {
        true
    }

    fn id(&self) -> (usize, u64) {
        (self.fs, self.ino())
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn meta(&self) -> Meta {
        let link = self.link();
        let mode = match self.node {
            // マウントするための空のディレクトリは 0555 (Linux の sysfs_create_mount_point)
            Node::FsCgroup | Node::FsFuseConns | Node::Security | Node::EfiVars => S_IFDIR | 0o555,
            // Linux の /sys のディレクトリは 0755 (kobject のディレクトリ。/proc は 0555)
            _ if self.is_dir() => S_IFDIR | 0o755,
            _ if link.is_some() => S_IFLNK | 0o777,
            Node::EfiFile(1) | Node::AcpiTable(_) => S_IFREG | 0o400,
            // uevent は root が書ける (Linux と同じ形。書いても何もしない)
            Node::ChrUevent(_) | Node::VirtioFile(_, 4) | Node::AcpiForceRemove | Node::AcpiHpEnabled(_) | Node::PciRootFile(0) => S_IFREG | 0o644,
            Node::VPlatFile(_, PLAT_WAIT) => S_IFREG | 0o444,
            Node::PlatUevent => S_IFREG | 0o644,
            Node::VPlatFile(_, f) => S_IFREG | HOST_FILES[f as usize].1,
            Node::DiskFile(1) if crate::virtio_blk::wce_writable() => S_IFREG | 0o644,
            Node::DiskFile(f) => S_IFREG | DISK_FILES[f as usize].1,
            Node::QueueFile(i) => S_IFREG | QUEUE_FILES[i as usize].1,
            Node::IoschedFile(_) => S_IFREG | 0o644,
            Node::PartFile(_, 9) | Node::NetFile(_, 7) | Node::InpSubFile(_, 2, 1) => S_IFREG | 0o644,
            Node::InpFile(_, f) => S_IFREG | INP_FILES[f as usize].1,
            Node::NvmeFile(f) => S_IFREG | NVME_FILES[f as usize].1,
            Node::NsFile(f) => S_IFREG | NS_FILES[f as usize].1,
            Node::NvmeDiagFile(..) => S_IFREG | 0o644,
            Node::Usb(u) => S_IFREG | crate::sysusb::mode(u),
            Node::BdiFile(_, f) => S_IFREG | BDI_FILES[f as usize].1,
            Node::Scsi(n) => S_IFREG | crate::sysscsi::mode(n),
            Node::AcpiNs(a) => S_IFREG | crate::sysacpi::mode(a),
            Node::Tty(t) => S_IFREG | crate::systty::mode(t),
            Node::Misc(m) => S_IFREG | crate::sysmisc::mode(m),
            Node::Mm(m) => S_IFREG | crate::sysmm::mode(m),
            Node::Freq(t) => S_IFREG | crate::syscpufreq::mode(t),
            Node::BusVirtioFile(k) | Node::BusPlatFile(k) => S_IFREG | EV_BUS_FILES[k as usize].1,
            Node::VirtioDrvFile(..) | Node::BusPciDrvFile(..) | Node::PlatDrvFile(..) => S_IFREG | 0o200,
            Node::BusPciFile(k) => S_IFREG | crate::pci::BUS_FILES[k as usize].1,
            Node::PciFile(_, f) => S_IFREG | crate::pci::DEV_FILES[f as usize].1,
            Node::PciBar(..) => S_IFREG | 0o600,
            Node::PciAspm(..) => S_IFREG | 0o644,
            Node::PciHostFile(k) => S_IFREG | HOST_FILES[k as usize].1,
            Node::PciBusFile(_, k) => S_IFREG | PCI_BUS_FILES[k as usize].1,
            Node::EvBusFile(k) => S_IFREG | EV_BUS_FILES[k as usize].1,
            Node::EvDevFile(_, f) => S_IFREG | EV_DEV_FILES[f as usize].1,
            _ => S_IFREG | 0o444,
        };
        let size = match &link {
            _ if self.is_dir() => 0,
            Some(l) => l.len() as u64,
            // BAR のファイルは BAR の大きさ
            None if matches!(self.node, Node::PciBar(..)) => {
                let Node::PciBar(i, k) = self.node else { unreachable!() };
                pci_dev(i).ok().and_then(|d| crate::pci::bar_file(d, k as usize)).map_or(0, |b| b.1)
            }
            // config は設定空間の大きさ (Linux の pci_dev_config_attr_bin_size)
            None if matches!(self.node, Node::PciFile(_, f) if crate::pci::DEV_FILES[f as usize].0 == "config") => {
                let Node::PciFile(i, _) = self.node else { unreachable!() };
                pci_dev(i).map_or(0, |d| d.cfg_size as u64)
            }
            None if matches!(self.node, Node::Usb(_)) => {
                let Node::Usb(u) = self.node else { unreachable!() };
                crate::sysusb::size(u)
            }
            None if matches!(self.node, Node::Scsi(_)) => {
                let Node::Scsi(n) = self.node else { unreachable!() };
                crate::sysscsi::size(n)
            }
            None if matches!(self.node, Node::AcpiTable(_)) => {
                let Node::AcpiTable(i) = self.node else { unreachable!() };
                crate::acpi::sysfs_tables().get(i as usize).map_or(0, |t| t.1.len() as u64)
            }
            None => 4096,
        };
        let now = crate::timer::epoch_ns();
        Meta { ino: self.ino(), mode, nlink: 1, uid: 0, gid: 0, size, rdev: 0, blocks: 0, mtime: now, ctime: now, atime: now, btime: None }
    }

    fn read_at(&self, off: usize, buf: &mut [u8]) -> Result<usize, i64> {
        if let Node::PciBar(i, k) = self.node {
            return crate::pci::bar_rw(pci_dev(i)?, k as usize, off, buf, false);
        }
        // PCI の設定空間 (Linux の pci_read_config: CAP_SYS_ADMIN がなければ頭の 64 バイト、CardBus は 128)
        if let Node::PciFile(i, f) = self.node
            && crate::pci::DEV_FILES[f as usize].0 == "config"
        {
            let d = pci_dev(i)?;
            let size = if crate::cred::current().capable(crate::cred::CAP_SYS_ADMIN) {
                d.cfg_size
            } else if d.hdr == 2 {
                128
            } else {
                64
            };
            if off >= size {
                return Ok(0);
            }
            let n = buf.len().min(size - off);
            return Ok(d.read_config(off, &mut buf[..n]));
        }
        // ACPI の表はそのままのバイト (Linux の acpi_table_show。root だけ)。USB の descriptors と SCSI の inquiry も
        // バイトのまま
        let (s, v);
        let b = if let Node::Usb(u) = self.node {
            v = crate::sysusb::read(u)?;
            &v[..]
        } else if let Node::Scsi(n) = self.node {
            v = crate::sysscsi::read(n)?;
            &v[..]
        } else if let Node::AcpiNs(a) = self.node {
            v = crate::sysacpi::read(a)?;
            &v[..]
        } else if let Node::Tty(t) = self.node {
            v = crate::systty::read(t)?;
            &v[..]
        } else if let Node::Hwmon(t) = self.node {
            v = crate::hwmon::read(t)?;
            &v[..]
        } else if let Node::Mm(m) = self.node {
            v = crate::sysmm::read(m)?;
            &v[..]
        } else if let Node::Misc(m) = self.node {
            v = crate::sysmisc::read(m)?;
            &v[..]
        } else if let Node::Freq(t) = self.node {
            v = crate::syscpufreq::read(t)?;
            &v[..]
        } else if let Node::AcpiTable(i) = self.node {
            if !crate::cred::current().capable(crate::cred::CAP_DAC_READ_SEARCH) {
                return Err(-EACCES);
            }
            crate::acpi::sysfs_tables().get(i as usize).map(|t| t.1).ok_or(-ENOENT)?
        } else {
            s = self.content()?;
            s.as_bytes()
        };
        if off >= b.len() {
            return Ok(0);
        }
        let n = buf.len().min(b.len() - off);
        buf[..n].copy_from_slice(&b[off..off + n]);
        Ok(n)
    }

    fn gathers(&self) -> bool {
        true
    }

    fn write_at(&self, off: usize, b: &[u8]) -> Result<usize, i64> {
        match self.node {
            // uevent に書くと Linux はその装置のできごとをもう一度出す (udev の trigger)。aios には udev がないので受けとるだけ
            Node::VPlatFile(_, 2) | Node::PlatUevent | Node::ChrUevent(_) | Node::VirtioFile(_, 4) => Ok(b.len()),
            Node::DiskFile(19) | Node::PartFile(_, 9) | Node::NetFile(_, 7) | Node::InpFile(_, 5) | Node::InpSubFile(_, 2, 1) => Ok(b.len()),
            // bdi の uevent は受けとるだけ。先読みは queue/read_ahead_kb と同じもの (blkqueue.rs)。書き出しの上限を変えるのは、まだ
            Node::BdiFile(_, f) if BDI_FILES[f as usize].0 == "uevent" => Ok(b.len()),
            Node::BdiFile(d, f) if BDI_FILES[f as usize].0 == "read_ahead_kb" => {
                crate::blkqueue::bdi_ra_store(crate::blkqueue::key(d), &crate::block::queue_hw(d), b)
            }
            Node::BdiFile(..) => Err(-EOPNOTSUPP),
            // Linux の inhibited_store: kstrtobool (はじめの文字で決まる)
            Node::InpFile(n, 0) => {
                crate::input::inhibit(n as usize, kstrtobool(b)?);
                Ok(b.len())
            }
            // NVMe の rescan_controller (namespace を探しなおす。aios の namespace は 1 つで変わらない: 受けとるだけ) と
            // uevent、passthru_err_log_enabled (kstrtobool) と diag の数 (kstrtoul。しくじりは EINVAL)
            Node::NvmeFile(11 | 17) => Ok(b.len()),
            Node::NvmeFile(8) | Node::NsFile(6) => {
                NVME_ERR_LOG[matches!(self.node, Node::NsFile(_)) as usize].store(kstrtobool(b)?, core::sync::atomic::Ordering::Relaxed);
                Ok(b.len())
            }
            Node::NvmeDiagFile(w, f) => {
                nvme_diag(w, f).store(kstrtoul(b).ok_or(-EINVAL)?, core::sync::atomic::Ordering::Relaxed);
                Ok(b.len())
            }
            Node::Usb(u) => crate::sysusb::write(u, b),
            Node::Scsi(n) => crate::sysscsi::write(n, b),
            Node::AcpiNs(a) => crate::sysacpi::write(a, b),
            Node::Tty(t) => crate::systty::write(t, b),
            Node::Misc(m) => crate::sysmisc::write(m, b),
            Node::Mm(m) => crate::sysmm::write(m, b),
            Node::Freq(t) => crate::syscpufreq::write(t, b),
            // ディスクの変わったかを見に行く間 (aios は見に行かない: 受けとるだけ)
            Node::DiskFile(8) => Ok(b.len()),
            // queue/ のつまみと、エレベーターのつまみ (blkqueue.rs)
            Node::QueueFile(i) if QUEUE_FILES[i as usize].1 & 0o200 != 0 => {
                crate::blkqueue::store(1, &crate::block::queue_hw(0), QUEUE_FILES[i as usize].0, b).unwrap_or(Err(-EOPNOTSUPP))
            }
            Node::IoschedFile(f) => crate::blkqueue::iosched_store(1, &crate::block::queue_hw(0), f as usize, b),
            // virtio-blk の書きこみのキャッシュ (Linux の cache_type_store: sysfs_match_string。書けるのは
            // CONFIG_WCE のとき: mode が 0444 なら root でも EACCES)
            Node::DiskFile(1) => {
                let s = core::str::from_utf8(b).map_err(|_| -EINVAL)?;
                let s = s.strip_suffix('\n').unwrap_or(s);
                let on = ["write through", "write back"].iter().position(|&t| t == s).ok_or(-EINVAL)?;
                crate::virtio_blk::set_writeback(on == 1)?;
                crate::blkqueue::commit(1, &crate::block::queue_hw(0));
                Ok(b.len())
            }
            Node::PciRootFile(0) | Node::PciHostFile(2) | Node::PciBusFile(_, 3) => Ok(b.len()),
            // /sys/bus/virtio と /sys/bus/platform の drivers_autoprobe、drivers_probe、uevent と、ドライバの uevent:
            // 受けとるだけ
            Node::BusVirtioFile(_) | Node::BusPlatFile(_) | Node::VirtioDrvFile(_, 1) | Node::PlatDrvFile(_, 1) | Node::BusPciDrvFile(_, 3) => Ok(b.len()),
            // virtio のドライバをはなす・つかむ (Linux の unbind_store と bind_store: 名前は virtioN。そのドライバの
            // 装置でなければ ENODEV、ドライバのつかんでいる装置への bind は EBUSY)。できるのは virtio_rng と
            // virtio_input
            Node::VirtioDrvFile(d, f @ (0 | 2)) => {
                let (name, unbind) = (VIRTIO_DRIVERS[d as usize].0, f == 2);
                let k = virtio_arg(b).ok_or(-ENODEV)?;
                let v = crate::virtio::devices().get(k).copied().ok_or(-ENODEV)?;
                let ours = if unbind { v.driver } else { crate::virtio::driver_name(v.id) };
                if ours != Some(name) {
                    return Err(-ENODEV);
                }
                if !unbind && v.driver.is_some() {
                    return Err(-EBUSY);
                }
                match (name, unbind) {
                    ("virtio_rng", true) => crate::virtio_rng::unbind(k)?,
                    ("virtio_rng", false) => crate::virtio_rng::bind(k)?,
                    ("virtio_input", true) => crate::input::unbind(k)?,
                    ("virtio_input", false) => crate::input::bind(k)?,
                    _ => return Err(-EOPNOTSUPP),
                }
                Ok(b.len())
            }
            // ドライバをつけかえる (bind、unbind、new_id、remove_id) のは、まだできない
            Node::VirtioDrvFile(..) | Node::BusPciDrvFile(..) | Node::PlatDrvFile(..) => Err(-EOPNOTSUPP),
            // /sys/bus/pci の uevent と rescan、pci_bus と装置の rescan (たどりなおしても同じものしかない: 受けとるだけ)
            Node::BusPciFile(2 | 4) | Node::PciBusFile(_, 2) => Ok(b.len()),
            // /sys/bus/event_source の drivers_autoprobe、drivers_probe、uevent と装置の uevent: 受けとるだけ
            Node::EvBusFile(_) | Node::EvDevFile(_, 3) => Ok(b.len()),
            // perf_event_mux_interval_ms (Linux の perf_event_mux_interval_ms_store: 1 より小さいと EINVAL。まわす
            // ものがないので覚えない)
            Node::EvDevFile(_, 0) => match core::str::from_utf8(b).ok().and_then(|s| s.trim().parse::<i32>().ok()) {
                Some(v) if v >= 1 => Ok(b.len()),
                _ => Err(-EINVAL),
            },
            Node::PciBar(i, k) => {
                let mut v = b.to_vec();
                crate::pci::bar_rw(pci_dev(i)?, k as usize, off, &mut v, true)
            }
            Node::PciAspm(i, k) => crate::pci::aspm_write(i as usize, k as usize, b).map(|_| b.len()).map_err(|_| -EINVAL),
            Node::PciFile(i, f) => match crate::pci::DEV_FILES[f as usize].0 {
                "uevent" | "rescan" => Ok(b.len()),
                // 設定空間に書く (Linux の pci_write_config: CAP_SYS_ADMIN。mode 0644 で root だけが開ける)
                "config" => {
                    if !crate::cred::current().capable(crate::cred::CAP_SYS_ADMIN) {
                        return Err(-EPERM);
                    }
                    Ok(pci_dev(i)?.write_config(off, b))
                }
                _ => Err(-EOPNOTSUPP),
            },
            // Linux の force_remove_store: 0 (false) だけ受けとる
            // Linux の hotplug_enabled_store: kstrtouint (10 進。終わりの改行はよい)、0 でなければ有効
            Node::AcpiHpEnabled(i) => match core::str::from_utf8(b).ok().map(|s| s.strip_suffix('\n').unwrap_or(s)).map(|s| s.strip_prefix('+').unwrap_or(s)).and_then(|s| s.parse::<u32>().ok()) {
                Some(v) => {
                    HOTPLUG_ON[i as usize].store(v != 0, core::sync::atomic::Ordering::Relaxed);
                    Ok(b.len())
                }
                None => Err(-EINVAL),
            },
            Node::AcpiForceRemove => match core::str::from_utf8(b).map(|s| s.trim()) {
                Ok("0" | "n" | "N" | "no" | "off" | "false") => Ok(b.len()),
                _ => Err(-EINVAL),
            },
            _ => Err(-EACCES),
        }
    }

    fn truncate(&self, _: usize) -> Result<(), i64> {
        // 書けるファイルは O_TRUNC で開いてよい (echo 1 > .../inhibited。Linux の kernfs は大きさを変えない)。書けない
        // ものは Linux の kernfs_fop_open と同じ EACCES
        if self.meta().mode & 0o200 != 0 { Ok(()) } else { Err(-EACCES) }
    }

    fn readlink(&self) -> Result<String, i64> {
        self.link().ok_or_else(crate::why::inval)
    }

    fn lookup(&self, name: &str) -> Result<InodeRef, i64> {
        let pos = |list: &[&str]| list.iter().position(|x| *x == name).map(|i| i as u8).ok_or(-ENOENT);
        let node = match self.node {
            // リンク (/sys/dev/char/MA:MI など) の .. を、たどるところで引く
            _ if self.is_dir() && name == "." => self.node,
            _ if self.is_dir() && name == ".." => self.parent(),
            Node::Root => match name {
                "block" => Node::Block,
                "bus" => Node::Bus,
                "class" => Node::Class,
                "dev" => Node::Dev,
                "devices" => Node::Devices,
                "kernel" => Node::Kernel,
                "module" => Node::Module,
                "firmware" => Node::Firmware,
                "fs" => Node::Fs,
                _ => return Err(-ENOENT),
            },
            Node::Fs if name == "cgroup" => Node::FsCgroup,
            Node::Fs if name == "fuse" => Node::FsFuse,
            Node::FsFuse if name == "connections" => Node::FsFuseConns,
            Node::Kernel if name == "cgroup" => Node::KernelCgroup,
            Node::KernelCgroup => Node::KernelCgroupFile(pos(&CG_FILES)?),
            Node::Dev if name == "char" => Node::DevChar,
            Node::DevChar => match inps().find(|&n| name == format!("13:{}", 64 + inp_ev(n))) {
                Some(n) => Node::DevCharInput(n),
                None if name.starts_with("189:") => Node::Usb(crate::sysusb::dev_chars().into_iter().find(|c| c.0 == name).ok_or(-ENOENT)?.1),
                None if let Some(c) = crate::sysscsi::dev_chars().into_iter().find(|c| c.0 == name) => Node::Scsi(c.1),
                None if let Some(c) = crate::systty::dev_chars().into_iter().find(|c| c.0 == name) => Node::Tty(c.1),
                None if let Some(c) = crate::sysmisc::dev_chars().into_iter().find(|c| c.0 == name) => Node::Misc(c.1),
                None => {
                    let l = chrdevs();
                    let i = l.iter().position(|d| format!("{}:{}", d.major, d.minor) == name).ok_or(-ENOENT)?;
                    Node::DevCharLink(i as u8)
                }
            },
            Node::Bus if name == "platform" => Node::BusPlatform,
            Node::BusPlatform => match name {
                "devices" => Node::BusPlatDevs,
                "drivers" => Node::BusPlatDrivers,
                _ => Node::BusPlatFile(EV_BUS_FILES.iter().position(|f| f.0 == name).ok_or(-ENOENT)? as u8),
            },
            Node::BusPlatDevs => Node::BusPlatLink(plat_devs().find(|&k| plat_dev(k).is_some_and(|d| d.0 == name)).ok_or(-ENOENT)?),
            Node::BusPlatDrivers => {
                let d = PLAT_DRIVERS
                    .iter()
                    .position(|d| *d == name)
                    .filter(|&d| plat_devs().any(|k| plat_dev(k).is_some_and(|p| p.1 == Some(d))))
                    .ok_or(-ENOENT)?;
                Node::PlatDrv(d as u8)
            }
            Node::PlatDrv(d) => match DRV_FILES.iter().position(|f| *f == name) {
                Some(f) => Node::PlatDrvFile(d, f as u8),
                None => Node::PlatDrvLink(d, plat_devs().find(|&k| plat_dev(k).is_some_and(|p| p.0 == name && p.1 == Some(d as usize))).ok_or(-ENOENT)?),
            },
            Node::Bus if name == "event_source" => Node::EvBus,
            Node::Bus if name == "usb" => Node::Usb(crate::sysusb::U::Bus),
            Node::Bus if name == "hid" => Node::Usb(crate::sysusb::U::HBus),
            Node::Bus if name == "scsi" && crate::sysscsi::present() => Node::Scsi(crate::sysscsi::S::Bus),
            Node::Scsi(n) => Node::Scsi(crate::sysscsi::lookup(n, name)?),
            Node::Tty(t) => Node::Tty(crate::systty::lookup(t, name)?),
            Node::Hwmon(t) => Node::Hwmon(crate::hwmon::lookup(t, name)?),
            Node::Misc(m) => Node::Misc(crate::sysmisc::lookup(m, name)?),
            Node::Kernel if name == "mm" => Node::Mm(crate::sysmm::T::Mm),
            Node::Mm(m) => Node::Mm(crate::sysmm::children(m).into_iter().find(|c| c.0 == name).ok_or(-ENOENT)?.1),
            Node::Freq(t) => Node::Freq(crate::syscpufreq::lookup(t, name)?),
            Node::Cpu if let Some(c) = crate::syscpufreq::under_cpu().into_iter().find(|c| c.0 == name) => Node::Freq(c.1),
            Node::CpuN(n) if let Some(c) = crate::syscpufreq::under_cpun(n).filter(|c| c.0 == name) => Node::Freq(c.1),
            Node::Bus if let Some(c) = crate::systty::buses().into_iter().find(|c| c.0 == name) => Node::Tty(c.1),
            Node::Bus if name == "acpi" && crate::sysacpi::present() => Node::AcpiNs(crate::sysacpi::A::Bus),
            Node::AcpiNs(a) => Node::AcpiNs(crate::sysacpi::lookup(a, name)?),
            // USB のストレージの口の下の SCSI のホスト (hostN)
            Node::Usb(u) if let Some(c) = scsi_under(u).into_iter().find(|c| c.0 == name) => Node::Scsi(c.1),
            Node::Usb(u) if name == "net" && net_under(u) => Node::UsbNet,
            // HID の装置の input/ の中は入力の装置 (inputN)
            Node::Usb(u) if crate::sysusb::hid_input(u).is_some() => {
                let n = crate::sysusb::hid_input(u).unwrap_or(0);
                if name != format!("input{}", n) {
                    return Err(-ENOENT);
                }
                Node::Inp(n as u8)
            }
            Node::Usb(u) => Node::Usb(crate::sysusb::lookup(u, name)?),
            Node::EvBus => match name {
                "devices" => Node::EvBusDevs,
                "drivers" => Node::EvBusDrivers,
                _ => Node::EvBusFile(EV_BUS_FILES.iter().position(|f| f.0 == name).ok_or(-ENOENT)? as u8),
            },
            Node::EvBusDevs => Node::EvBusLink(crate::perf::sources().iter().position(|s| s.0 == name).ok_or(-ENOENT)? as u8),
            Node::Devices if crate::perf::sources().iter().any(|s| s.0 == name) => Node::EvDev(crate::perf::sources().iter().position(|s| s.0 == name).unwrap() as u8),
            Node::EvDev(k) => match name {
                "cpus" if is_pmu(k) => Node::EvPmuCpus,
                "caps" if is_pmu(k) => Node::EvPmuDir(0),
                "events" if is_pmu(k) => Node::EvPmuDir(1),
                "format" if is_pmu(k) => Node::EvPmuDir(2),
                _ => Node::EvDevFile(k, EV_DEV_FILES.iter().position(|f| f.0 == name).ok_or(-ENOENT)? as u8),
            },
            Node::EvPmuDir(0) => Node::EvPmuEnt(0, crate::pmu::CAPS.iter().position(|c| *c == name).ok_or(-ENOENT)? as u8),
            Node::EvPmuDir(1) => Node::EvPmuEnt(1, crate::pmu::events().iter().position(|e| e.0 == name).ok_or(-ENOENT)? as u8),
            Node::EvPmuDir(_) => Node::EvPmuEnt(2, crate::pmu::FORMAT.iter().position(|f| f.0 == name).ok_or(-ENOENT)? as u8),
            Node::Bus if name == "pci" => Node::BusPci,
            Node::BusPci => match name {
                "devices" => Node::BusPciDevs,
                "drivers" => Node::BusPciSub(0),
                "slots" => Node::BusPciSub(1),
                _ => Node::BusPciFile(crate::pci::BUS_FILES.iter().position(|f| f.0 == name).ok_or(-ENOENT)? as u8),
            },
            Node::BusPciDevs => Node::BusPciLink(crate::pci::devs().iter().position(|d| d.name() == name).ok_or(-ENOENT)? as u8),
            Node::Devices if name == "LNXSYSTM:00" && crate::sysacpi::present() => Node::AcpiNs(crate::sysacpi::A::Dev(0)),
            Node::Devices if name == "platform" && has_platform() => Node::Platform,
            Node::Devices if crate::pci::host().is_none() && crate::pci::root_bus().is_some_and(|b| name == format!("pci0000:{:02x}", b)) => Node::PciRoot,
            Node::Platform if crate::pci::host().is_some_and(|h| h.dir == name) => Node::PciHost,
            Node::PciHost => match name {
                "driver" => Node::PlatDriver(PLAT_HOST),
                "subsystem" => Node::PciHostSubsys,
                _ if crate::pci::root_bus().is_some_and(|b| name == format!("pci0000:{:02x}", b)) => Node::PciRoot,
                _ => Node::PciHostFile(HOST_FILES.iter().position(|f| f.0 == name).ok_or(-ENOENT)? as u8),
            },
            Node::PciRoot if name == "firmware_node" && crate::sysacpi::pci_fw() => Node::AcpiNs(crate::sysacpi::A::FwPci),
            Node::PciRoot | Node::PciDev(_) => {
                let (up, bus) = match self.node {
                    Node::PciDev(i) => (Some(i as usize), i),
                    _ => (None, ROOT_BUS),
                };
                let usb = up.map_or(Vec::new(), crate::sysusb::pci_children);
                if let Some(j) = pci_children(up).find(|&j| crate::pci::devs()[j].name() == name) {
                    Node::PciDev(j as u8)
                } else if let Some(c) = usb.into_iter().find(|c| c.0 == name) {
                    Node::Usb(c.1)
                } else if name == "pci_bus" && (up.is_none() || pci_dev(bus)?.below.is_some()) {
                    Node::PciBusDir(bus)
                } else if let Node::PciDev(i) = self.node {
                    let d = pci_dev(i)?;
                    match name {
                        "subsystem" => Node::PciSubsys(i),
                        "link" => Node::PciLinkDir(i),
                        "msi_irqs" if crate::pci::msi_irqs(i as usize).is_some() => Node::PciMsi(i),
                        "driver" if crate::pci::driver(i as usize).is_some() => Node::PciDriver(i),
                        "nvme" if disk_nvme().is_some_and(|d| d.pci == i as usize) => Node::NvmeDir,
                        "net" if net_pci(0) == Some(i) => Node::PciNet,
                        "simple-framebuffer.0" if fb_pci() == Some(i) => Node::VPlat(PLAT_FB),
                        _ if let Some(c) = crate::sysscsi::pci_children(i as usize).into_iter().find(|c| c.0 == name) => Node::Scsi(c.1),
                        _ if let l = chrdevs()
                            && let Some(j) = Parent::Pci(i as usize).classes(&l).find(|&j| l[j].class == name) =>
                        {
                            Node::PlatClass(j as u8)
                        }
                        _ if pci_virtio(i).is_some_and(|k| name == format!("virtio{}", k)) => Node::Virtio(pci_virtio(i).unwrap_or(0)),
                        _ if (0..13).any(|k| crate::pci::bar_file(d, k).is_some_and(|b| b.0 == name)) => {
                            Node::PciBar(i, (0..13).find(|&k| crate::pci::bar_file(d, k).is_some_and(|b| b.0 == name)).unwrap_or(0) as u8)
                        }
                        _ => Node::PciFile(i, (0..crate::pci::DEV_FILES.len()).find(|&f| crate::pci::DEV_FILES[f].0 == name && crate::pci::visible(i as usize, f)).ok_or(-ENOENT)? as u8),
                    }
                } else {
                    Node::PciRootFile(pci_root_files().find(|f| f.1 == name).ok_or(-ENOENT)?.0 as u8)
                }
            }
            Node::PciMsi(i) => {
                let (first, n, _) = crate::pci::msi_irqs(i as usize).ok_or(-ENOENT)?;
                let k = (0..n).find(|k| name == format!("{}", first + k)).ok_or(-ENOENT)?;
                Node::PciMsiFile(i, k as u8)
            }
            Node::PciLinkDir(i) => {
                let k = crate::pci::ASPM_FILES.iter().position(|f| f.0 == name).ok_or(-ENOENT)?;
                crate::pci::aspm_file(i as usize, k).ok_or(-ENOENT)?;
                Node::PciAspm(i, k as u8)
            }
            Node::PciBusDir(b) if pci_bus_path(b).is_some_and(|p| p.0.ends_with(&format!("/{}", name))) => Node::PciBus(b),
            Node::PciBus(b) => match name {
                "device" => Node::PciBusLink(b, 0),
                "subsystem" => Node::PciBusLink(b, 1),
                _ => Node::PciBusFile(b, pci_bus_files(b).find(|&k| PCI_BUS_FILES[k].0 == name).ok_or(-ENOENT)? as u8),
            },
            Node::Class if name == "pci_bus" && crate::pci::root_bus().is_some() => Node::ClassPciBus,
            Node::ClassPciBus => {
                let b = if crate::pci::root_bus().is_some_and(|r| name == format!("0000:{:02x}", r)) {
                    ROOT_BUS
                } else {
                    crate::pci::devs().iter().position(|d| d.below.is_some_and(|(sec, _)| name == format!("0000:{:02x}", sec))).ok_or(-ENOENT)? as u8
                };
                Node::ClassPciBusLink(b)
            }
            Node::Platform if name == "uevent" => Node::PlatUevent,
            Node::Platform if let Some(c) = crate::systty::platform().into_iter().find(|c| c.0 == name) => Node::Tty(c.1),
            Node::Platform => Node::VPlat(plat_devs().find(|&k| k != PLAT_HOST && (k != PLAT_FB || fb_pci().is_none()) && plat_dev(k).is_some_and(|d| d.0 == name)).ok_or(-ENOENT)?),
            Node::VPlat(k) if let Some(c) = plat_dev(k).and_then(|d| crate::systty::under_plat(&d.0)).filter(|c| c.0 == name) => Node::Tty(c.1),
            Node::VPlat(k) if let Some(c) = plat_dev(k).and_then(|d| crate::hwmon::under_plat(&d.0)).filter(|c| c.0 == name) => Node::Hwmon(c.1),
            Node::VPlat(k) => match name {
                "driver" if plat_dev(k).is_some_and(|d| d.1.is_some()) => Node::PlatDriver(k),
                "firmware_node" if plat_dev(k).is_some_and(|d| crate::sysacpi::plat_fw(&d.0)) => Node::AcpiNs(crate::sysacpi::A::FwPlat(k)),
                "subsystem" => Node::VPlatSubsys(k),
                "waiting_for_supplier" if k >= PLAT_ACPI && plat_dev(k).is_some_and(|d| d.1.is_none()) => Node::VPlatFile(k, PLAT_WAIT),
                "input" if inps().any(|n| inp_plat(n) == Some(k)) => Node::VPlatInput(k),
                _ if k < PLAT_ACPI && name == format!("virtio{}", k) => Node::Virtio(k),
                _ if k == PLAT_FB
                    && let l = chrdevs()
                    && let Some(j) = Parent::Fb.classes(&l).find(|&j| l[j].class == name) =>
                {
                    Node::PlatClass(j as u8)
                }
                _ => Node::VPlatFile(k, HOST_FILES.iter().position(|f| f.0 == name).ok_or(-ENOENT)? as u8),
            },
            Node::Virtio(k) => match name {
                "driver" if vdev(k)?.driver.is_some() => Node::VirtioLink(k, 0),
                "subsystem" => Node::VirtioLink(k, 1),
                "block" if disk_virtio() == Some(k) => Node::VDir(k, 0),
                "net" if net_virtio(0) == Some(k) => Node::VDir(k, 1),
                "input" if inps().any(|n| inp_virtio(n) == Some(k)) => Node::VDir(k, 2),
                _ => match VIRTIO_FILES.iter().position(|f| f.0 == name) {
                    Some(f) => Node::VirtioFile(k, f as u8),
                    None => {
                        let l = chrdevs();
                        let j = Parent::Virtio(k as usize).classes(&l).find(|&j| l[j].class == name).ok_or(-ENOENT)?;
                        Node::PlatClass(j as u8)
                    }
                },
            },
            Node::PlatClass(i) => {
                let l = chrdevs();
                let c = l.get(i as usize).ok_or(-ENOENT)?;
                let j = l.iter().position(|d| d.parent == c.parent && d.class == c.class && d.name == name).ok_or(-ENOENT)?;
                Node::Chr(j as u8)
            }
            Node::Bus if name == "virtio" => Node::BusVirtio,
            Node::BusVirtio => match name {
                "devices" => Node::BusVirtioDevs,
                "drivers" => Node::BusVirtioDrivers,
                _ => Node::BusVirtioFile(EV_BUS_FILES.iter().position(|f| f.0 == name).ok_or(-ENOENT)? as u8),
            },
            Node::BusVirtioDevs => Node::BusVirtioLink(virtio_num(name).ok_or(-ENOENT)?),
            Node::BusVirtioDrivers => Node::VirtioDrv(virtio_drivers().find(|&d| VIRTIO_DRIVERS[d].0 == name).ok_or(-ENOENT)? as u8),
            Node::VirtioDrv(d) => match DRV_FILES.iter().position(|f| *f == name) {
                Some(f) => Node::VirtioDrvFile(d, f as u8),
                None => {
                    let k = virtio_num(name).filter(|&k| vdev(k).is_ok_and(|v| v.driver == Some(VIRTIO_DRIVERS[d as usize].0))).ok_or(-ENOENT)?;
                    Node::VirtioDrvLink(d, k)
                }
            },
            Node::BusPciSub(0) => Node::BusPciDrv(crate::pci::DRIVERS.iter().position(|d| *d == name).ok_or(-ENOENT)? as u8),
            Node::BusPciDrv(d) => match crate::pci::DRIVER_FILES.iter().position(|f| *f == name) {
                Some(f) => Node::BusPciDrvFile(d, f as u8),
                None => {
                    let i = crate::pci::devs().iter().position(|v| v.name() == name).filter(|&i| crate::pci::driver(i) == Some(d as usize)).ok_or(-ENOENT)?;
                    Node::BusPciDrvLink(d, i as u8)
                }
            },
            Node::Chr(i) => match name {
                "uevent" => Node::ChrUevent(i),
                "dev" => Node::ChrDev(i),
                "device" => Node::ChrDevice(i),
                "subsystem" => Node::ChrSubsys(i),
                _ => return Err(-ENOENT),
            },
            Node::ClassOf(i) => {
                let l = chrdevs();
                let c = l.get(i as usize).ok_or(-ENOENT)?.class;
                let j = l.iter().position(|d| d.class == c && d.name == name).ok_or(-ENOENT)?;
                Node::ClassLink(j as u8)
            }
            Node::Firmware if name == "efi" && crate::efirt::available() => Node::Efi,
            Node::Efi if name == "efivars" => Node::EfiVars,
            Node::Efi => Node::EfiFile(pos(&EFI_FILES)?),
            Node::Firmware if name == "acpi" && crate::acpi::present() => Node::Acpi,
            Node::Acpi if name == "tables" => Node::AcpiTables,
            Node::Acpi if name == "pm_profile" => Node::AcpiPmProfile,
            Node::Acpi if name == "hotplug" => Node::AcpiHotplug,
            Node::AcpiHotplug if name == "force_remove" => Node::AcpiForceRemove,
            Node::AcpiHotplug => Node::AcpiHp(pos(&ACPI_HOTPLUG)?),
            Node::AcpiHp(i) if name == "enabled" => Node::AcpiHpEnabled(i),
            Node::AcpiTables if name == "data" => Node::AcpiSub(0),
            Node::AcpiTables if name == "dynamic" => Node::AcpiSub(1),
            Node::AcpiTables => Node::AcpiTable(crate::acpi::sysfs_tables().iter().position(|(n, _)| n == name).ok_or(-ENOENT)? as u8),
            Node::Kernel if name == "security" => Node::Security,
            Node::Module if name == "apparmor" => Node::ModAa,
            Node::Module => Node::Mod(MODULES.lock().iter().position(|m| *m == name).ok_or(-ENOENT)? as u8),
            Node::Mod(i) if name == "initstate" => Node::ModInit(i),
            Node::ModAa if name == "parameters" => Node::ModAaParams,
            Node::ModAaParams if name == "enabled" => Node::ModAaEnabled,
            Node::Block if let Some(c) = crate::sysscsi::blocks().into_iter().find(|c| c.0 == name) => Node::Scsi(c.1),
            Node::ClassBlock | Node::DevBlock if let Some(c) = crate::sysscsi::class_blocks(self.node == Node::DevBlock).into_iter().find(|c| c.0 == name) => {
                Node::Scsi(c.1)
            }
            Node::Class if let Some(c) = scsi_classes().into_iter().find(|c| c.0 == name) => Node::Scsi(c.1),
            Node::Block if name == disk_name() && has_disk() && disk_dev() => Node::BlockLink,
            Node::Block if name == disk_name() && has_disk() => Node::Disk,
            Node::VDir(k, 0) if disk_virtio() == Some(k) && name == disk_name() => Node::Disk,
            Node::VDir(k, 1) if net_virtio(0) == Some(k) && name == NETS[0] => Node::Net(0),
            Node::PciNet | Node::UsbNet if name == NETS[0] => Node::Net(0),
            Node::VDir(k, 2) => Node::Inp(inps().find(|&n| inp_virtio(n) == Some(k) && name == format!("input{}", n)).ok_or(-ENOENT)?),
            Node::VPlatInput(k) => Node::Inp(inps().find(|&n| inp_plat(n) == Some(k) && name == format!("input{}", n)).ok_or(-ENOENT)?),
            Node::Inp(n) => match name {
                "capabilities" => Node::InpSub(n, 0),
                "id" => Node::InpSub(n, 1),
                "device" if !inp_virt(n) => Node::InpLink(n, 0),
                "subsystem" => Node::InpLink(n, 1),
                _ if name == format!("event{}", inp_ev(n)) => Node::InpSub(n, 2),
                _ => Node::InpFile(n, INP_FILES.iter().position(|f| f.0 == name).ok_or(-ENOENT)? as u8),
            },
            Node::InpSub(n, 0) => Node::InpSubFile(n, 0, INP_CAPS.iter().position(|f| f.0 == name).ok_or(-ENOENT)? as u8),
            Node::InpSub(n, 1) => Node::InpSubFile(n, 1, INP_IDS.iter().position(|f| f.0 == name).ok_or(-ENOENT)? as u8),
            Node::InpSub(n, _) if name == "device" => Node::InpLink(n, 2),
            Node::InpSub(n, _) if name == "subsystem" => Node::InpLink(n, 3),
            Node::InpSub(n, _) => Node::InpSubFile(n, 2, pos(&EVDEV_FILES)?),
            Node::Class if name == "input" && inps().next().is_some() => Node::ClassInput,
            Node::ClassInput => {
                let n = inps().find(|&n| name == format!("input{}", n) || name == format!("event{}", inp_ev(n))).ok_or(-ENOENT)?;
                Node::ClassInputLink(n, name.starts_with('e') as u8)
            }
            Node::NvmeDir if name == "nvme0" => Node::NvmeCtl,
            Node::NvmeCtl => match name {
                "device" => Node::NvmeLink(0),
                "subsystem" => Node::NvmeLink(1),
                "diag" => Node::NvmeDiag(0),
                _ if name == disk_name() && has_disk() => Node::Disk,
                _ => Node::NvmeFile(NVME_FILES.iter().position(|f| f.0 == name).ok_or(-ENOENT)? as u8),
            },
            Node::NvmeDiag(w) => Node::NvmeDiagFile(w, NVME_DIAG[w as usize].iter().position(|&f| f == name).ok_or(-ENOENT)? as u8),
            Node::Class if name == "nvme" && disk_nvme().is_some() => Node::ClassNvme,
            Node::ClassNvme if name == "nvme0" => Node::ClassNvmeLink,
            Node::Disk if name == "queue" => Node::Queue,
            Node::Disk if name == "device" && disk_dev() => Node::DiskLink(0),
            Node::Disk if name == "diag" && disk_nvme().is_some() => Node::NvmeDiag(1),
            Node::Disk if ns_find(name).is_some() => Node::NsFile(ns_find(name).unwrap_or(0)),
            Node::Disk if name == "subsystem" => Node::DiskLink(1),
            Node::Disk if name == "bdi" && bdi_name(0).is_some() => Node::DiskLink(2),
            Node::Disk if DISK_DIRS.contains(&name) => Node::DiskSub(pos(&DISK_DIRS)?),
            Node::Disk => match (0..DISK_FILES.len()).find(|&f| DISK_FILES[f].0 == name && disk_file(f)) {
                Some(i) => Node::DiskFile(i as u8),
                None => {
                    let p = crate::block::parts().into_iter().find(|p| p.num != 0 && part_name(p.num as u16) == name).ok_or(-ENOENT)?;
                    Node::Part(p.num as u16)
                }
            },
            Node::Queue if name == "iosched" => {
                if crate::blkqueue::iosched_files(1, &crate::block::queue_hw(0)).is_empty() {
                    return Err(-ENOENT);
                }
                Node::Iosched
            }
            Node::Queue => Node::QueueFile(QUEUE_FILES.iter().position(|f| f.0 == name && f.1 != 0 && queue_has(name)).ok_or(-ENOENT)? as u8),
            Node::Iosched => {
                if !crate::blkqueue::iosched_files(1, &crate::block::queue_hw(0)).contains(&name) {
                    return Err(-ENOENT);
                }
                Node::IoschedFile(crate::blkqueue::IOSCHED.iter().position(|&f| f == name).ok_or(-ENOENT)? as u8)
            }
            Node::Part(n) if name == "subsystem" => Node::PartSubsys(n),
            Node::Part(n) => Node::PartFile(n, pos(&PART_FILES)?),
            Node::Class if name == "net" => Node::ClassNet,
            Node::Class if name == "block" => Node::ClassBlock,
            Node::ClassBlock => Node::ClassBlockLink(blk_names().into_iter().find(|b| b.0 == name).ok_or(-ENOENT)?.1),
            Node::Dev if name == "block" => Node::DevBlock,
            Node::DevBlock => Node::DevBlockLink(blk_names().into_iter().map(|b| b.1).find(|&n| dev_name(n) == name).ok_or(-ENOENT)?),
            Node::Devices if name == "virtual" => Node::Virtual,
            Node::Virtual if name == "net" => Node::VirtualNet,
            Node::Virtual if name == "bdi" => Node::VirtualBdi,
            Node::Virtual if name == "input" && inps().any(inp_virt) => Node::VirtualInput,
            Node::VirtualInput => Node::Inp(inps().find(|&n| inp_virt(n) && name == format!("input{}", n)).ok_or(-ENOENT)?),
            Node::Virtual if name == "tty" => Node::Tty(crate::systty::T::Virt),
            Node::Virtual if name == "misc" => Node::Misc(crate::sysmisc::T::Virt),
            Node::Class if name == "bdi" => Node::ClassBdi,
            Node::Class if name == "tty" => Node::Tty(crate::systty::T::Class),
            Node::Class if let Some(c) = crate::hwmon::class().filter(|c| c.0 == name) => Node::Hwmon(c.1),
            Node::Class if name == "misc" => Node::Misc(crate::sysmisc::T::Class),
            Node::VirtualBdi => Node::Bdi(bdis().into_iter().find(|b| b.0 == name).ok_or(-ENOENT)?.1),
            Node::ClassBdi => Node::ClassBdiLink(bdis().into_iter().find(|b| b.0 == name).ok_or(-ENOENT)?.1),
            Node::Bdi(d) if name == "subsystem" => Node::BdiLink(d),
            Node::Bdi(d) => Node::BdiFile(d, BDI_FILES.iter().position(|f| f.0 == name).ok_or(-ENOENT)? as u8),
            Node::VirtualNet => Node::Net(nets().find(|&n| NETS[n as usize] == name && net_virtual(n)).ok_or(-ENOENT)?),
            Node::Class => {
                let l = chrdevs();
                let i = (0..l.len()).find(|&i| first_class(&l, i) && l[i].class == name).ok_or(-ENOENT)?;
                Node::ClassOf(i as u8)
            }
            Node::ClassNet => Node::ClassNetLink(nets().find(|&n| NETS[n as usize] == name).ok_or(-ENOENT)?),
            Node::Net(n) if name == "statistics" => Node::NetStats(n),
            Node::Net(n) if name == "device" && !net_virtual(n) => Node::NetLink(n, 0),
            Node::Net(n) if name == "subsystem" => Node::NetLink(n, 1),
            Node::Net(n) => Node::NetFile(n, pos(&NET_FILES)?),
            Node::NetStats(n) => Node::NetStat(n, pos(&NET_STATS)?),
            Node::Devices if name == "system" => Node::System,
            Node::System if name == "cpu" => Node::Cpu,
            Node::Cpu if name == "vulnerabilities" => Node::Vulns,
            Node::Vulns => Node::Vuln(pos(&VULN_FILES)?),
            Node::Cpu => match pos(&CPU_FILES) {
                Ok(i) => Node::CpuFile(i),
                Err(_) => {
                    let n: usize = name.strip_prefix("cpu").and_then(|n| n.parse().ok()).ok_or(-ENOENT)?;
                    if n >= crate::smp::online().max(1) {
                        return Err(-ENOENT);
                    }
                    Node::CpuN(n as u16)
                }
            },
            Node::CpuN(n) if name == "online" => Node::CpuOnline(n),
            Node::CpuN(n) if name == "topology" => Node::CpuTopo(n),
            Node::CpuTopo(n) => Node::CpuTopoFile(n, crate::cputopo::files().find(|f| f.1 == name).ok_or(-ENOENT)?.0),
            Node::CpuN(n) if name == "firmware_node" && crate::sysacpi::cpu_fw(n) => Node::AcpiNs(crate::sysacpi::A::FwCpu(n)),
            _ if !self.is_dir() => return Err(-ENOTDIR),
            _ => return Err(-ENOENT),
        };
        Ok(self.child(node))
    }

    fn readdir(&self) -> Result<Vec<DirEntry>, i64> {
        let mut v = Vec::new();
        let mut add = |name: String, node: Node| {
            let c = SysInode { fs: self.fs, node };
            v.push(DirEntry { name, ino: c.ino(), mode: c.meta().mode });
        };
        match self.node {
            Node::Root => {
                add("block".into(), Node::Block);
                add("bus".into(), Node::Bus);
                add("class".into(), Node::Class);
                add("dev".into(), Node::Dev);
                add("devices".into(), Node::Devices);
                add("kernel".into(), Node::Kernel);
                add("module".into(), Node::Module);
                add("firmware".into(), Node::Firmware);
                add("fs".into(), Node::Fs);
            }
            Node::Fs => {
                add("cgroup".into(), Node::FsCgroup);
                add("fuse".into(), Node::FsFuse);
            }
            Node::FsFuse => add("connections".into(), Node::FsFuseConns),
            Node::FsCgroup | Node::FsFuseConns => {}
            Node::KernelCgroup => {
                for (k, n) in CG_FILES.iter().enumerate() {
                    add((*n).into(), Node::KernelCgroupFile(k as u8));
                }
            }
            Node::Firmware => {
                if crate::acpi::present() {
                    add("acpi".into(), Node::Acpi);
                }
                if crate::efirt::available() {
                    add("efi".into(), Node::Efi);
                }
            }
            Node::Acpi => {
                add("hotplug".into(), Node::AcpiHotplug);
                add("pm_profile".into(), Node::AcpiPmProfile);
                add("tables".into(), Node::AcpiTables);
            }
            Node::AcpiHotplug => {
                for (i, n) in ACPI_HOTPLUG.iter().enumerate() {
                    add((*n).into(), Node::AcpiHp(i as u8));
                }
                add("force_remove".into(), Node::AcpiForceRemove);
            }
            Node::AcpiHp(i) => add("enabled".into(), Node::AcpiHpEnabled(i)),
            Node::AcpiSub(_) => {}
            Node::AcpiTables => {
                add("data".into(), Node::AcpiSub(0));
                add("dynamic".into(), Node::AcpiSub(1));
                for (i, (n, _)) in crate::acpi::sysfs_tables().into_iter().enumerate() {
                    add(n, Node::AcpiTable(i as u8));
                }
            }
            Node::Efi => {
                for (i, f) in EFI_FILES.iter().enumerate() {
                    add((*f).into(), Node::EfiFile(i as u8));
                }
                add("efivars".into(), Node::EfiVars);
            }
            Node::EfiVars => {}
            Node::Kernel => {
                add("security".into(), Node::Security);
                add("cgroup".into(), Node::KernelCgroup);
                add("mm".into(), Node::Mm(crate::sysmm::T::Mm));
            }
            Node::Security => {}
            Node::Module => {
                add("apparmor".into(), Node::ModAa);
                for (i, m) in MODULES.lock().iter().enumerate() {
                    add((*m).into(), Node::Mod(i as u8));
                }
            }
            Node::Mod(i) => add("initstate".into(), Node::ModInit(i)),
            Node::ModAa => add("parameters".into(), Node::ModAaParams),
            Node::ModAaParams => add("enabled".into(), Node::ModAaEnabled),
            Node::Block => {
                if !crate::block::parts().is_empty() {
                    add(disk_name(), if disk_dev() { Node::BlockLink } else { Node::Disk });
                }
                for (name, n) in crate::sysscsi::blocks() {
                    add(name, Node::Scsi(n));
                }
            }
            Node::VDir(k, 0) => {
                if disk_virtio() == Some(k) {
                    add(disk_name(), Node::Disk);
                }
            }
            Node::VDir(k, 2) => {
                for n in inps().filter(|&n| inp_virtio(n) == Some(k)) {
                    add(format!("input{}", n), Node::Inp(n));
                }
            }
            Node::Inp(n) => {
                for (f, e) in INP_FILES.iter().enumerate() {
                    add(e.0.into(), Node::InpFile(n, f as u8));
                }
                add("capabilities".into(), Node::InpSub(n, 0));
                add("id".into(), Node::InpSub(n, 1));
                add(format!("event{}", inp_ev(n)), Node::InpSub(n, 2));
                if !inp_virt(n) {
                    add("device".into(), Node::InpLink(n, 0));
                }
                add("subsystem".into(), Node::InpLink(n, 1));
            }
            Node::InpSub(n, 0) => {
                for (f, e) in INP_CAPS.iter().enumerate() {
                    add(e.0.into(), Node::InpSubFile(n, 0, f as u8));
                }
            }
            Node::InpSub(n, 1) => {
                for (f, e) in INP_IDS.iter().enumerate() {
                    add(e.0.into(), Node::InpSubFile(n, 1, f as u8));
                }
            }
            Node::InpSub(n, _) => {
                for (f, e) in EVDEV_FILES.iter().enumerate() {
                    add((*e).into(), Node::InpSubFile(n, 2, f as u8));
                }
                add("device".into(), Node::InpLink(n, 2));
                add("subsystem".into(), Node::InpLink(n, 3));
            }
            Node::ClassInput => {
                for n in inps() {
                    add(format!("input{}", n), Node::ClassInputLink(n, 0));
                    add(format!("event{}", inp_ev(n)), Node::ClassInputLink(n, 1));
                }
            }
            Node::VDir(k, _) => {
                if net_virtio(0) == Some(k) {
                    add(NETS[0].into(), Node::Net(0));
                }
            }
            Node::ClassBlock => {
                for (name, n) in blk_names() {
                    add(name, Node::ClassBlockLink(n));
                }
                for (name, n) in crate::sysscsi::class_blocks(false) {
                    add(name, Node::Scsi(n));
                }
            }
            Node::DevBlock => {
                for (_, n) in blk_names() {
                    add(dev_name(n), Node::DevBlockLink(n));
                }
                for (name, n) in crate::sysscsi::class_blocks(true) {
                    add(name, Node::Scsi(n));
                }
            }
            Node::Virtual => {
                add("bdi".into(), Node::VirtualBdi);
                add("net".into(), Node::VirtualNet);
                add("tty".into(), Node::Tty(crate::systty::T::Virt));
                add("misc".into(), Node::Misc(crate::sysmisc::T::Virt));
                if inps().any(inp_virt) {
                    add("input".into(), Node::VirtualInput);
                }
            }
            Node::VirtualInput => {
                for n in inps().filter(|&n| inp_virt(n)) {
                    add(format!("input{}", n), Node::Inp(n));
                }
            }
            Node::VirtualBdi => {
                for (name, d) in bdis() {
                    add(name, Node::Bdi(d));
                }
            }
            Node::ClassBdi => {
                for (name, d) in bdis() {
                    add(name, Node::ClassBdiLink(d));
                }
            }
            Node::Bdi(d) => {
                for (i, f) in BDI_FILES.iter().enumerate() {
                    add(f.0.into(), Node::BdiFile(d, i as u8));
                }
                add("subsystem".into(), Node::BdiLink(d));
            }
            Node::VirtualNet => {
                for n in nets().filter(|&n| net_virtual(n)) {
                    add(NETS[n as usize].into(), Node::Net(n));
                }
            }
            Node::DiskSub(_) => {}
            Node::NvmeDir => add("nvme0".into(), Node::NvmeCtl),
            Node::PciNet | Node::UsbNet => add(NETS[0].into(), Node::Net(0)),
            Node::NvmeCtl => {
                for (i, f) in NVME_FILES.iter().enumerate() {
                    add(f.0.into(), Node::NvmeFile(i as u8));
                }
                add("device".into(), Node::NvmeLink(0));
                add("subsystem".into(), Node::NvmeLink(1));
                add("diag".into(), Node::NvmeDiag(0));
                if has_disk() {
                    add(disk_name(), Node::Disk);
                }
            }
            Node::NvmeDiag(w) => {
                for (i, f) in NVME_DIAG[w as usize].iter().enumerate() {
                    add((*f).into(), Node::NvmeDiagFile(w, i as u8));
                }
            }
            Node::ClassNvme => add("nvme0".into(), Node::ClassNvmeLink),
            Node::Disk => {
                for (i, f) in DISK_FILES.iter().enumerate().filter(|&(i, _)| disk_file(i)) {
                    add(f.0.into(), Node::DiskFile(i as u8));
                }
                for (i, d) in DISK_DIRS.iter().enumerate() {
                    add((*d).into(), Node::DiskSub(i as u8));
                }
                if disk_dev() {
                    add("device".into(), Node::DiskLink(0));
                }
                if let Some(d) = disk_nvme() {
                    for f in (0..NS_FILES.len()).filter(|&f| ns_file(d, f)) {
                        add(NS_FILES[f].0.into(), Node::NsFile(f as u8));
                    }
                    add("diag".into(), Node::NvmeDiag(1));
                }
                add("subsystem".into(), Node::DiskLink(1));
                if bdi_name(0).is_some() {
                    add("bdi".into(), Node::DiskLink(2));
                }
                add("queue".into(), Node::Queue);
                for p in crate::block::parts().into_iter().filter(|p| p.num != 0) {
                    add(part_name(p.num as u16), Node::Part(p.num as u16));
                }
            }
            Node::Queue => {
                let elv = !crate::blkqueue::iosched_files(1, &crate::block::queue_hw(0)).is_empty();
                for (i, f) in QUEUE_FILES.iter().enumerate().filter(|(_, f)| queue_has(f.0) && (f.1 != 0 || elv)) {
                    add(f.0.into(), if f.1 == 0 { Node::Iosched } else { Node::QueueFile(i as u8) });
                }
            }
            Node::Iosched => {
                for &f in crate::blkqueue::iosched_files(1, &crate::block::queue_hw(0)) {
                    add(f.into(), Node::IoschedFile(crate::blkqueue::IOSCHED.iter().position(|&x| x == f).unwrap_or(0) as u8));
                }
            }
            Node::Part(n) => {
                for (i, f) in PART_FILES.iter().enumerate() {
                    add((*f).into(), Node::PartFile(n, i as u8));
                }
                add("subsystem".into(), Node::PartSubsys(n));
            }
            Node::Class => {
                let l = chrdevs();
                for i in (0..l.len()).filter(|&i| first_class(&l, i)) {
                    add(l[i].class.into(), Node::ClassOf(i as u8));
                }
                add("net".into(), Node::ClassNet);
                add("bdi".into(), Node::ClassBdi);
                add("tty".into(), Node::Tty(crate::systty::T::Class));
                if let Some((name, t)) = crate::hwmon::class() {
                    add(name, Node::Hwmon(t));
                }
                add("misc".into(), Node::Misc(crate::sysmisc::T::Class));
                if inps().next().is_some() {
                    add("input".into(), Node::ClassInput);
                }
                // (ディスクがなくても、SATA や USB だけでも、いつもある: Linux の block_class)
                add("block".into(), Node::ClassBlock);
                for (name, n) in scsi_classes() {
                    add(name, Node::Scsi(n));
                }
                if disk_nvme().is_some() {
                    add("nvme".into(), Node::ClassNvme);
                }
                if crate::pci::root_bus().is_some() {
                    add("pci_bus".into(), Node::ClassPciBus);
                }
            }
            Node::ClassOf(i) => {
                let l = chrdevs();
                let c = l.get(i as usize).map(|d| d.class);
                for (j, d) in l.iter().enumerate().filter(|(_, d)| Some(d.class) == c) {
                    add(d.name.clone(), Node::ClassLink(j as u8));
                }
            }
            Node::Dev => {
                add("char".into(), Node::DevChar);
                add("block".into(), Node::DevBlock);
            }
            Node::DevChar => {
                for (i, d) in chrdevs().iter().enumerate() {
                    add(format!("{}:{}", d.major, d.minor), Node::DevCharLink(i as u8));
                }
                for n in inps() {
                    add(format!("13:{}", 64 + inp_ev(n)), Node::DevCharInput(n));
                }
                for (name, u) in crate::sysusb::dev_chars() {
                    add(name, Node::Usb(u));
                }
                for (name, n) in crate::sysscsi::dev_chars() {
                    add(name, Node::Scsi(n));
                }
                for (name, t) in crate::systty::dev_chars() {
                    add(name, Node::Tty(t));
                }
                for (name, m) in crate::sysmisc::dev_chars() {
                    add(name, Node::Misc(m));
                }
            }
            Node::Bus => {
                if crate::sysacpi::present() {
                    add("acpi".into(), Node::AcpiNs(crate::sysacpi::A::Bus));
                }
                add("event_source".into(), Node::EvBus);
                add("pci".into(), Node::BusPci);
                add("hid".into(), Node::Usb(crate::sysusb::U::HBus));
                add("platform".into(), Node::BusPlatform);
                if crate::sysscsi::present() {
                    add("scsi".into(), Node::Scsi(crate::sysscsi::S::Bus));
                }
                add("usb".into(), Node::Usb(crate::sysusb::U::Bus));
                add("virtio".into(), Node::BusVirtio);
                for (name, t) in crate::systty::buses() {
                    add(name, Node::Tty(t));
                }
            }
            Node::Tty(t) => {
                for (name, c) in crate::systty::children(t) {
                    add(name, Node::Tty(c));
                }
            }
            Node::Hwmon(t) => {
                for (name, c) in crate::hwmon::children(t) {
                    add(name, Node::Hwmon(c));
                }
            }
            Node::Freq(t) => {
                for (name, c) in crate::syscpufreq::children(t) {
                    add(name, Node::Freq(c));
                }
            }
            Node::Mm(m) => {
                for (name, c) in crate::sysmm::children(m) {
                    add(name, Node::Mm(c));
                }
            }
            Node::Misc(m) => {
                for (name, c) in crate::sysmisc::children(m) {
                    add(name, Node::Misc(c));
                }
            }
            Node::Scsi(n) => {
                for (name, c) in crate::sysscsi::children(n) {
                    add(name, Node::Scsi(c));
                }
            }
            Node::AcpiNs(a) => {
                for (name, c) in crate::sysacpi::children(a) {
                    add(name, Node::AcpiNs(c));
                }
            }
            Node::Usb(u) => {
                for (n, c) in crate::sysusb::children(u) {
                    add(n, Node::Usb(c));
                }
                for (n, c) in scsi_under(u) {
                    add(n, Node::Scsi(c));
                }
                if net_under(u) {
                    add("net".into(), Node::UsbNet);
                }
                if let Some(n) = crate::sysusb::hid_input(u) {
                    add(format!("input{}", n), Node::Inp(n as u8));
                }
            }
            Node::EvBus => {
                add("devices".into(), Node::EvBusDevs);
                add("drivers".into(), Node::EvBusDrivers);
                for (k, f) in EV_BUS_FILES.iter().enumerate() {
                    add(f.0.into(), Node::EvBusFile(k as u8));
                }
            }
            Node::EvBusDrivers => {}
            Node::EvBusDevs => {
                for (k, s) in crate::perf::sources().iter().enumerate() {
                    add(s.0.into(), Node::EvBusLink(k as u8));
                }
            }
            Node::EvDev(k) => {
                if is_pmu(k) {
                    add("caps".into(), Node::EvPmuDir(0));
                    add("cpus".into(), Node::EvPmuCpus);
                    add("events".into(), Node::EvPmuDir(1));
                    add("format".into(), Node::EvPmuDir(2));
                }
                for (f, e) in EV_DEV_FILES.iter().enumerate() {
                    add(e.0.into(), Node::EvDevFile(k, f as u8));
                }
            }
            Node::EvPmuDir(0) => {
                for (i, c) in crate::pmu::CAPS.iter().enumerate() {
                    add((*c).into(), Node::EvPmuEnt(0, i as u8));
                }
            }
            Node::EvPmuDir(1) => {
                for (i, e) in crate::pmu::events().iter().enumerate() {
                    add(e.0.into(), Node::EvPmuEnt(1, i as u8));
                }
            }
            Node::EvPmuDir(_) => {
                for (i, f) in crate::pmu::FORMAT.iter().enumerate() {
                    add(f.0.into(), Node::EvPmuEnt(2, i as u8));
                }
            }
            Node::BusPciSub(1..) => {}
            Node::BusPlatform => {
                add("devices".into(), Node::BusPlatDevs);
                add("drivers".into(), Node::BusPlatDrivers);
                for (k, f) in EV_BUS_FILES.iter().enumerate() {
                    add(f.0.into(), Node::BusPlatFile(k as u8));
                }
            }
            Node::BusPlatDevs => {
                for k in plat_devs() {
                    add(plat_dev(k).map_or(String::new(), |d| d.0), Node::BusPlatLink(k));
                }
            }
            Node::BusPlatDrivers => {
                for (d, n) in PLAT_DRIVERS.iter().enumerate() {
                    if plat_devs().any(|k| plat_dev(k).is_some_and(|p| p.1 == Some(d))) {
                        add((*n).into(), Node::PlatDrv(d as u8));
                    }
                }
            }
            Node::PlatDrv(d) => {
                for (f, n) in DRV_FILES.iter().enumerate() {
                    add((*n).into(), Node::PlatDrvFile(d, f as u8));
                }
                for k in plat_devs() {
                    if let Some((n, _)) = plat_dev(k).filter(|p| p.1 == Some(d as usize)) {
                        add(n, Node::PlatDrvLink(d, k));
                    }
                }
            }
            Node::PciMsi(i) => {
                if let Some((first, n, _)) = crate::pci::msi_irqs(i as usize) {
                    for k in 0..n {
                        add(format!("{}", first + k), Node::PciMsiFile(i, k as u8));
                    }
                }
            }
            Node::PciLinkDir(i) => {
                for (k, f) in crate::pci::ASPM_FILES.iter().enumerate() {
                    if crate::pci::aspm_file(i as usize, k).is_some() {
                        add(f.0.into(), Node::PciAspm(i, k as u8));
                    }
                }
            }
            Node::BusPci => {
                add("devices".into(), Node::BusPciDevs);
                add("drivers".into(), Node::BusPciSub(0));
                add("slots".into(), Node::BusPciSub(1));
                for (k, f) in crate::pci::BUS_FILES.iter().enumerate() {
                    add(f.0.into(), Node::BusPciFile(k as u8));
                }
            }
            Node::BusPciDevs => {
                for (i, d) in crate::pci::devs().iter().enumerate() {
                    add(d.name(), Node::BusPciLink(i as u8));
                }
            }
            Node::PciHost => {
                add("driver".into(), Node::PlatDriver(PLAT_HOST));
                for (k, f) in HOST_FILES.iter().enumerate() {
                    add(f.0.into(), Node::PciHostFile(k as u8));
                }
                add("subsystem".into(), Node::PciHostSubsys);
                if let Some(b) = crate::pci::root_bus() {
                    add(format!("pci0000:{:02x}", b), Node::PciRoot);
                }
            }
            Node::PciRoot | Node::PciDev(_) => {
                let up = match self.node {
                    Node::PciDev(i) => Some(i as usize),
                    _ => None,
                };
                for j in pci_children(up) {
                    add(crate::pci::devs()[j].name(), Node::PciDev(j as u8));
                }
                match self.node {
                    Node::PciDev(i) => {
                        let d = pci_dev(i)?;
                        for f in (0..crate::pci::DEV_FILES.len()).filter(|&f| crate::pci::visible(i as usize, f)) {
                            add(crate::pci::DEV_FILES[f].0.into(), Node::PciFile(i, f as u8));
                        }
                        for k in 0..13 {
                            if let Some((n, _)) = crate::pci::bar_file(d, k) {
                                add(n, Node::PciBar(i, k as u8));
                            }
                        }
                        add("subsystem".into(), Node::PciSubsys(i));
                        add("link".into(), Node::PciLinkDir(i));
                        if crate::pci::msi_irqs(i as usize).is_some() {
                            add("msi_irqs".into(), Node::PciMsi(i));
                        }
                        if crate::pci::driver(i as usize).is_some() {
                            add("driver".into(), Node::PciDriver(i));
                        }
                        if let Some(k) = pci_virtio(i) {
                            add(format!("virtio{}", k), Node::Virtio(k));
                        }
                        if disk_nvme().is_some_and(|d| d.pci == i as usize) {
                            add("nvme".into(), Node::NvmeDir);
                        }
                        if net_pci(0) == Some(i) {
                            add("net".into(), Node::PciNet);
                        }
                        if fb_pci() == Some(i) {
                            add("simple-framebuffer.0".into(), Node::VPlat(PLAT_FB));
                        }
                        for (n, c) in crate::sysusb::pci_children(i as usize) {
                            add(n, Node::Usb(c));
                        }
                        for (n, c) in crate::sysscsi::pci_children(i as usize) {
                            add(n, Node::Scsi(c));
                        }
                        let l = chrdevs();
                        for j in Parent::Pci(i as usize).classes(&l) {
                            add(l[j].class.into(), Node::PlatClass(j as u8));
                        }
                        if d.below.is_some() {
                            add("pci_bus".into(), Node::PciBusDir(i));
                        }
                    }
                    _ => {
                        for (k, f) in pci_root_files() {
                            add(f.into(), Node::PciRootFile(k as u8));
                        }
                        add("pci_bus".into(), Node::PciBusDir(ROOT_BUS));
                        if crate::sysacpi::pci_fw() {
                            add("firmware_node".into(), Node::AcpiNs(crate::sysacpi::A::FwPci));
                        }
                    }
                }
            }
            Node::PciBusDir(b) => {
                if let Some((p, _)) = pci_bus_path(b) {
                    add(p.rsplit('/').next().unwrap_or("").into(), Node::PciBus(b));
                }
            }
            Node::PciBus(b) => {
                for k in pci_bus_files(b) {
                    add(PCI_BUS_FILES[k].0.into(), Node::PciBusFile(b, k as u8));
                }
                add("device".into(), Node::PciBusLink(b, 0));
                add("subsystem".into(), Node::PciBusLink(b, 1));
            }
            Node::ClassPciBus => {
                if let Some(r) = crate::pci::root_bus() {
                    add(format!("0000:{:02x}", r), Node::ClassPciBusLink(ROOT_BUS));
                }
                for (i, d) in crate::pci::devs().iter().enumerate() {
                    if let Some((sec, _)) = d.below {
                        add(format!("0000:{:02x}", sec), Node::ClassPciBusLink(i as u8));
                    }
                }
            }
            Node::Platform => {
                add("uevent".into(), Node::PlatUevent);
                for k in plat_devs().filter(|&k| k != PLAT_HOST && (k != PLAT_FB || fb_pci().is_none())) {
                    add(plat_dev(k).map_or(String::new(), |d| d.0), Node::VPlat(k));
                }
                if let Some(h) = crate::pci::host() {
                    add(h.dir.clone(), Node::PciHost);
                }
                for (name, t) in crate::systty::platform() {
                    add(name, Node::Tty(t));
                }
            }
            Node::VPlat(k) => {
                let (name, drv) = plat_dev(k).ok_or(-ENOENT)?;
                if let Some((n, t)) = crate::systty::under_plat(&name) {
                    add(n, Node::Tty(t));
                }
                if let Some((n, t)) = crate::hwmon::under_plat(&name) {
                    add(n, Node::Hwmon(t));
                }
                if drv.is_some() {
                    add("driver".into(), Node::PlatDriver(k));
                }
                for (f, e) in HOST_FILES.iter().enumerate() {
                    add(e.0.into(), Node::VPlatFile(k, f as u8));
                }
                add("subsystem".into(), Node::VPlatSubsys(k));
                if crate::sysacpi::plat_fw(&name) {
                    add("firmware_node".into(), Node::AcpiNs(crate::sysacpi::A::FwPlat(k)));
                }
                if k < PLAT_ACPI {
                    add(format!("virtio{}", k), Node::Virtio(k));
                } else if drv.is_none() {
                    add("waiting_for_supplier".into(), Node::VPlatFile(k, PLAT_WAIT));
                }
                if inps().any(|n| inp_plat(n) == Some(k)) {
                    add("input".into(), Node::VPlatInput(k));
                }
                if k == PLAT_FB {
                    let l = chrdevs();
                    for j in Parent::Fb.classes(&l) {
                        add(l[j].class.into(), Node::PlatClass(j as u8));
                    }
                }
            }
            Node::VPlatInput(k) => {
                for n in inps().filter(|&n| inp_plat(n) == Some(k)) {
                    add(format!("input{}", n), Node::Inp(n));
                }
            }
            Node::Virtio(k) => {
                for (f, e) in VIRTIO_FILES.iter().enumerate() {
                    add(e.0.into(), Node::VirtioFile(k, f as u8));
                }
                if vdev(k)?.driver.is_some() {
                    add("driver".into(), Node::VirtioLink(k, 0));
                }
                add("subsystem".into(), Node::VirtioLink(k, 1));
                if disk_virtio() == Some(k) {
                    add("block".into(), Node::VDir(k, 0));
                }
                if net_virtio(0) == Some(k) {
                    add("net".into(), Node::VDir(k, 1));
                }
                if inps().any(|n| inp_virtio(n) == Some(k)) {
                    add("input".into(), Node::VDir(k, 2));
                }
                let l = chrdevs();
                for j in Parent::Virtio(k as usize).classes(&l) {
                    add(l[j].class.into(), Node::PlatClass(j as u8));
                }
            }
            Node::PlatClass(i) => {
                let l = chrdevs();
                if let Some(c) = l.get(i as usize).cloned() {
                    for (j, d) in l.iter().enumerate().filter(|(_, d)| d.parent == c.parent && d.class == c.class) {
                        add(d.name.clone(), Node::Chr(j as u8));
                    }
                }
            }
            Node::BusVirtio => {
                add("devices".into(), Node::BusVirtioDevs);
                add("drivers".into(), Node::BusVirtioDrivers);
                for (k, f) in EV_BUS_FILES.iter().enumerate() {
                    add(f.0.into(), Node::BusVirtioFile(k as u8));
                }
            }
            Node::BusVirtioDevs => {
                for k in 0..crate::virtio::devices().len() {
                    add(format!("virtio{}", k), Node::BusVirtioLink(k as u8));
                }
            }
            Node::BusVirtioDrivers => {
                for d in virtio_drivers() {
                    add(VIRTIO_DRIVERS[d].0.into(), Node::VirtioDrv(d as u8));
                }
            }
            Node::VirtioDrv(d) => {
                for (f, n) in DRV_FILES.iter().enumerate() {
                    add((*n).into(), Node::VirtioDrvFile(d, f as u8));
                }
                for (k, v) in crate::virtio::devices().iter().enumerate() {
                    if v.driver == Some(VIRTIO_DRIVERS[d as usize].0) {
                        add(format!("virtio{}", k), Node::VirtioDrvLink(d, k as u8));
                    }
                }
            }
            Node::BusPciSub(0) => {
                for (d, n) in crate::pci::DRIVERS.iter().enumerate() {
                    add((*n).into(), Node::BusPciDrv(d as u8));
                }
            }
            Node::BusPciDrv(d) => {
                for (f, n) in crate::pci::DRIVER_FILES.iter().enumerate() {
                    add((*n).into(), Node::BusPciDrvFile(d, f as u8));
                }
                for i in (0..crate::pci::devs().len()).filter(|&i| crate::pci::driver(i) == Some(d as usize)) {
                    add(crate::pci::devs()[i].name(), Node::BusPciDrvLink(d, i as u8));
                }
            }
            Node::Chr(i) => {
                add("dev".into(), Node::ChrDev(i));
                add("device".into(), Node::ChrDevice(i));
                add("subsystem".into(), Node::ChrSubsys(i));
                add("uevent".into(), Node::ChrUevent(i));
            }
            Node::ClassNet => {
                for n in nets() {
                    add(NETS[n as usize].into(), Node::ClassNetLink(n));
                }
            }
            Node::Net(n) => {
                for (i, f) in NET_FILES.iter().enumerate() {
                    add((*f).into(), Node::NetFile(n, i as u8));
                }
                if !net_virtual(n) {
                    add("device".into(), Node::NetLink(n, 0));
                }
                add("subsystem".into(), Node::NetLink(n, 1));
                add("statistics".into(), Node::NetStats(n));
            }
            Node::NetStats(n) => {
                for (i, f) in NET_STATS.iter().enumerate() {
                    add((*f).into(), Node::NetStat(n, i as u8));
                }
            }
            Node::Devices => {
                // perf の種類 (Linux の perf_pmu_register が /sys/devices/NAME を作る)
                for (k, s) in crate::perf::sources().iter().enumerate() {
                    add(s.0.into(), Node::EvDev(k as u8));
                }
                if crate::sysacpi::present() {
                    add("LNXSYSTM:00".into(), Node::AcpiNs(crate::sysacpi::A::Dev(0)));
                }
                if has_platform() {
                    add("platform".into(), Node::Platform);
                }
                // ACPI: ルートのバスは /sys/devices のすぐ下
                if let Some(b) = crate::pci::root_bus().filter(|_| crate::pci::host().is_none()) {
                    add(format!("pci0000:{:02x}", b), Node::PciRoot);
                }
                add("system".into(), Node::System);
                add("virtual".into(), Node::Virtual);
            }
            Node::System => add("cpu".into(), Node::Cpu),
            Node::Cpu => {
                for (i, f) in CPU_FILES.iter().enumerate() {
                    add((*f).into(), Node::CpuFile(i as u8));
                }
                for n in 0..crate::smp::online().max(1) {
                    add(format!("cpu{}", n), Node::CpuN(n as u16));
                }
                add("vulnerabilities".into(), Node::Vulns);
                for (name, t) in crate::syscpufreq::under_cpu() {
                    add(name, Node::Freq(t));
                }
            }
            Node::Vulns => {
                for (i, f) in VULN_FILES.iter().enumerate() {
                    add((*f).into(), Node::Vuln(i as u8));
                }
            }
            Node::CpuTopo(n) => {
                for (i, f) in crate::cputopo::files() {
                    add(f.into(), Node::CpuTopoFile(n, i));
                }
            }
            Node::CpuN(n) => {
                add("online".into(), Node::CpuOnline(n));
                add("topology".into(), Node::CpuTopo(n));
                if let Some((name, t)) = crate::syscpufreq::under_cpun(n) {
                    add(name, Node::Freq(t));
                }
                if crate::sysacpi::cpu_fw(n) {
                    add("firmware_node".into(), Node::AcpiNs(crate::sysacpi::A::FwCpu(n)));
                }
            }
            _ => return Err(-ENOTDIR),
        }
        Ok(v)
    }

    fn create(&self, _: &str, _: u32, _: NewNode) -> Result<InodeRef, i64> {
        Err(-EACCES)
    }

    fn link(&self, _: &str, _: &InodeRef) -> Result<(), i64> {
        Err(-EACCES)
    }

    fn unlink(&self, _: &str, _: bool) -> Result<(), i64> {
        Err(-EACCES)
    }

    fn rename(&self, _: &str, _: &InodeRef, _: &str) -> Result<(), i64> {
        Err(-EACCES)
    }

    fn set_mode(&self, _: u32) -> Result<(), i64> {
        Err(-EPERM)
    }

    fn set_owner(&self, _: Option<u32>, _: Option<u32>) -> Result<(), i64> {
        Err(-EPERM)
    }

    fn set_mtime(&self, _: u64) -> Result<(), i64> {
        Err(-EPERM)
    }

    fn statfs(&self) -> [u8; 120] {
        crate::tmpfs::statfs_bytes(SYSFS_MAGIC, 4096, 0, 0, 0, 0)
    }
}

/// /sys/devices/system/cpu/vulnerabilities/ のファイル (Linux 7.3 の drivers/base/cpu.c の順)
const VULN_FILES: [&str; 19] = [
    "meltdown",
    "spectre_v1",
    "spectre_v2",
    "spec_store_bypass",
    "l1tf",
    "mds",
    "tsx_async_abort",
    "itlb_multihit",
    "srbds",
    "mmio_stale_data",
    "retbleed",
    "spec_rstack_overflow",
    "gather_data_sampling",
    "reg_file_data_sampling",
    "ghostwrite",
    "old_microcode",
    "indirect_target_selection",
    "tsa",
    "vmscape",
];
