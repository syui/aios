// /sys の SCSI とそのディスク (Linux の drivers/scsi/scsi_sysfs.c、hosts.c、sd.c、bsg と block/genhd.c、
// partitions/core.c、blk-sysfs.c、blk-mq-sysfs.c): usbstor.rs がつかんだ USB の口の下と、ahci.rs の SATA のポートの下の
// ホストとディスクを sysfs.rs の木に見せる。sysfs.rs は Node::Scsi で入口と親だけをつなぎ、中はここが決める (sysusb.rs と同じ形)
//
//   PCI の装置/ataN                     SATA のポート (その下に hostH)
//   USB の口/hostH                      SCSI のホスト (uevent) と scsi_host/hostH (proc_name usb-storage、
//                                       can_queue など)
//   hostH/targetH:0:0                   target
//   targetH:0:0/H:0:0:0                 LUN 0 の装置 (INQUIRY の vendor、model、rev。ドライバは sd) と、その中の
//                                       scsi_device/H:0:0:0、scsi_disk/H:0:0:0 (cache_type など)、bsg/H:0:0:0 (252:N)
//   H:0:0:0/block/sdX                   ディスク (Linux の disk_attrs、queue/ と iosched/ (mq-deadline)、mq/0、
//                                       holders、slaves) と区画の sdXN (part_attrs)
//   /sys/bus/scsi/{devices,drivers/sd,drivers_autoprobe,drivers_probe,uevent}
//   /sys/class/{scsi_host,scsi_device,scsi_disk,bsg}、/sys/block/sdX、/sys/class/block/sdX(N)、/sys/dev/block/8:N と
//   /sys/dev/char/252:N はそこへのリンク
// SCSI でない足したディスク (2 台めからの virtio-blk と NVMe) は、/sys/block/vdb にじかに (中は sdX と同じ。device はない)
// どれも usb_storage か ahci が起きてから (モジュールか、起動のときに root を探して。Linux は SCSI がカーネルに入っていればいつも)。リンクは Linux の
// sysfs_create_link と同じに、リンクのあるディレクトリと先の親の、いちばん近い共通の祖先から。まだ: ディスクの bdi
// (/sys/devices/virtual/bdi)、/dev/bsg、書いて変えるもの (EOPNOTSUPP)
use crate::usbstor::Lbp;
use crate::vfs::*;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

const EACCES: i64 = 13;
const ENXIO: i64 = 6;
const ENODEV: i64 = 19;
const EOPNOTSUPP: i64 = 95;
/// bsg の major (Linux は空いている文字デバイスの番号から。手本の Linux と同じ 252)
pub const BSG_MAJOR: u32 = 252;

/// k の ATA のもの: 128 + ahci.rs のポートの番号
const ATA: u8 = 128;
/// k の SCSI でないディスク: 192 + block.rs のディスクの番号
const BARE: u8 = 192;

/// SCSI のホストと、LUN 0 の装置 (usbstor.rs の Stor か、ahci.rs の Port から)
struct Dev {
    host: u32,
    /// INQUIRY の答え (装置があれば)
    inquiry: &'static [u8],
    sdev: bool,
    /// block.rs のディスクの番号 (0 は sd なし)
    disk: u8,
    wce: bool,
    fua: bool,
    max_sectors: usize,
    cnt: [u32; 4],
    /// UAS なら、一度に出せるコマンドの数
    uas: Option<usize>,
    /// 捨てられるか (USB のもの)
    thin: crate::usbstor::Thin,
    at: At,
}

#[derive(Clone, Copy)]
enum At {
    /// バス、装置、口
    Usb(u8, u8, u8),
    Ata(&'static crate::ahci::Port),
    /// SCSI でない
    Bare,
}

impl Dev {
    fn usb(s: &'static crate::usbstor::Stor) -> Dev {
        Dev {
            host: s.host,
            inquiry: &s.inquiry,
            sdev: s.sdev,
            disk: s.disk,
            wce: s.wce,
            fua: s.fua,
            max_sectors: s.max_sectors,
            cnt: s.cnt,
            uas: s.uas.as_ref().map(|u| u.depth()),
            thin: s.thin,
            at: At::Usb(s.b, s.d, s.iface),
        }
    }

    fn ata(p: &'static crate::ahci::Port) -> Dev {
        Dev {
            host: p.host,
            inquiry: &p.inquiry,
            sdev: p.disk != 0,
            disk: p.disk,
            wce: p.ident.as_ref().is_some_and(|i| i.wcache),
            fua: false,
            max_sectors: 0,
            cnt: [p.cnt[0], p.cnt[1], p.cnt[2], 0],
            uas: None,
            thin: Default::default(),
            at: At::Ata(p),
        }
    }

    fn bare(disk: u8) -> Option<Dev> {
        crate::block::gendisk(disk).filter(|g| g.major != crate::block::SD_MAJOR && g.hidden.is_none())?;
        Some(Dev { host: 0, inquiry: &[0; 36], sdev: false, disk, wce: false, fua: false, max_sectors: 0, cnt: [0; 4], uas: None, thin: Default::default(), at: At::Bare })
    }

    fn port(&self) -> Option<&'static crate::ahci::Port> {
        match self.at {
            At::Ata(p) => Some(p),
            _ => None,
        }
    }

    fn ident(&self) -> Option<&'static crate::ahci::Ident> {
        self.port().and_then(|p| p.ident.as_ref())
    }
}

/// k はつかんだ口の番号 (usbstor.rs の slots) か、ATA のポート (ATA から)
#[derive(Clone, Copy, PartialEq)]
pub enum S {
    /// /sys/bus/scsi と devices、drivers、ファイル (BUS_FILES)、devices の中のリンク (0 hostH、1 targetH:0:0、
    /// 2 H:0:0:0)
    Bus,
    Devs,
    Drivers,
    BusFile(u8),
    BusLink(u8, u8),
    /// drivers/sd とそのファイル (DRV_FILES)、装置へのリンク
    Drv,
    DrvFile(u8),
    DrvLink(u8),
    /// ataN と uevent (SATA のポート)
    Ata(u8),
    AtaFile(u8),
    /// hostH と uevent、subsystem、scsi_host/ と scsi_host/hostH、そのファイル (SHOST_FILES) とリンク (0 device、
    /// 1 subsystem)
    Host(u8),
    HostFile(u8),
    HostLink(u8),
    HostCls(u8),
    Shost(u8),
    ShostFile(u8, u8),
    ShostLink(u8, u8),
    /// targetH:0:0 と uevent、subsystem
    Target(u8),
    TargetFile(u8),
    TargetLink(u8),
    /// H:0:0:0、そのファイル (SDEV_FILES)、リンク (0 driver、1 subsystem)、中のディレクトリ (SUBS の番号)。bsg、
    /// scsi_device、scsi_disk の下の H:0:0:0 (SUBS の番号)、そのファイルとリンク (0 device、1 subsystem)
    Sdev(u8),
    SdevFile(u8, u8),
    SdevLink(u8, u8),
    SdevSub(u8, u8),
    Cls(u8, u8),
    ClsFile(u8, u8, u8),
    ClsLink(u8, u8, u8),
    /// ディスク sdX、そのファイル (DISK_FILES)、リンク (0 device、1 subsystem)、中のディレクトリ (DISK_DIRS の番号)、
    /// mq/0 とそのファイル (MQ_FILES) と cpuN、queue のファイル (QUEUE_FILES)、queue/iosched とそのファイル
    Disk(u8),
    DiskFile(u8, u8),
    DiskLink(u8, u8),
    DiskSub(u8, u8),
    Mq0(u8),
    Mq0File(u8, u8),
    Mq0Cpu(u8, u8),
    QueueFile(u8, u8),
    Iosched(u8),
    IoschedFile(u8, u8),
    /// 区画 (番号)、そのファイル (PART_FILES)、subsystem、holders
    Part(u8, u8),
    PartFile(u8, u8, u8),
    PartLink(u8, u8),
    PartHolders(u8, u8),
    /// /sys/class の CLASSES とその中のリンク
    Class(u8),
    ClassLink(u8, u8),
    /// /sys/block/sdX、/sys/class/block/sdX(N)、/sys/dev/block/8:N (区画の番号: 0 はディスク)、/sys/dev/char/252:N
    BlockLink(u8),
    ClassBlockLink(u8, u8),
    DevBlockLink(u8, u8),
    DevCharLink(u8),
}

/// 親 (sysfs.rs の木のどこか)
pub enum Up {
    S(S),
    /// USB の口のディレクトリと、PCI の装置
    Usb(crate::sysusb::U),
    Pci(u8),
    /// /sys/bus、/sys/class、/sys/block、/sys/class/block、/sys/dev/block、/sys/dev/char
    Bus,
    Class,
    Block,
    ClassBlock,
    DevBlock,
    DevChar,
}

const BUS_FILES: [(&str, u32); 3] = [("drivers_autoprobe", 0o644), ("drivers_probe", 0o200), ("uevent", 0o200)];
/// sd のドライバのファイル (Linux の scsi のバスのドライバは new_id がない)
const DRV_FILES: [&str; 3] = ["bind", "uevent", "unbind"];
/// /sys/class の SCSI のもの (bsg、scsi_device、scsi_disk は H:0:0:0 の中の SUBS と同じ名前)
pub const CLASSES: [&str; 4] = ["scsi_host", "scsi_device", "scsi_disk", "bsg"];
const SUBS: [&str; 4] = ["block", "bsg", "scsi_device", "scsi_disk"];
/// scsi_host/hostH のファイル (Linux の scsi_sysfs_shost_attrs と uevent)
const SHOST_FILES: [(&str, u32); 22] = [
    ("active_mode", 0o444),
    ("ahci_host_cap2", 0o444),
    ("ahci_host_caps", 0o444),
    ("ahci_host_version", 0o444),
    ("ahci_port_cmd", 0o444),
    ("can_queue", 0o444),
    ("cmd_per_lun", 0o444),
    ("eh_deadline", 0o644),
    ("host_busy", 0o444),
    ("host_reset", 0o200),
    ("nr_hw_queues", 0o444),
    ("proc_name", 0o444),
    ("prot_capabilities", 0o444),
    ("prot_guard_type", 0o444),
    ("scan", 0o200),
    ("sg_prot_tablesize", 0o444),
    ("sg_tablesize", 0o444),
    ("state", 0o644),
    ("supported_mode", 0o444),
    ("uevent", 0o644),
    ("unique_id", 0o444),
    ("use_blk_mq", 0o444),
];
/// H:0:0:0 のファイル (Linux の scsi_sdev_attrs、scsi_sdev_bin_attrs と uevent。VPD のないものは出さない)
const SDEV_FILES: [(&str, u32); 42] = [
    ("blacklist", 0o444),
    ("cdl_enable", 0o644),
    ("cdl_supported", 0o444),
    ("delete", 0o200),
    ("device_blocked", 0o444),
    ("device_busy", 0o444),
    ("eh_timeout", 0o644),
    ("evt_capacity_change_reported", 0o444),
    ("evt_inquiry_change_reported", 0o444),
    ("evt_lun_change_reported", 0o444),
    ("evt_media_change", 0o444),
    ("evt_mode_parameter_change_reported", 0o444),
    ("evt_soft_threshold_reached", 0o444),
    ("inquiry", 0o444),
    ("iocounterbits", 0o444),
    ("iodone_cnt", 0o444),
    ("ioerr_cnt", 0o444),
    ("iorequest_cnt", 0o444),
    ("iotmo_cnt", 0o444),
    ("max_sectors", 0o644),
    ("modalias", 0o444),
    ("model", 0o444),
    ("ncq_prio_enable", 0o644),
    ("ncq_prio_supported", 0o444),
    ("queue_depth", 0o444),
    ("queue_type", 0o644),
    ("rescan", 0o200),
    ("rev", 0o444),
    ("scsi_level", 0o444),
    ("serial", 0o444),
    ("state", 0o644),
    ("timeout", 0o644),
    ("type", 0o444),
    ("uevent", 0o644),
    ("vendor", 0o444),
    ("vpd_pg0", 0o444),
    ("vpd_pg80", 0o444),
    ("vpd_pg83", 0o444),
    ("vpd_pgb0", 0o444),
    ("vpd_pgb1", 0o444),
    ("vpd_pgb2", 0o444),
    ("wwid", 0o444),
];
/// 上のうち、SATA (libata と VPD のある装置) だけのもの
fn ata_only(f: &str) -> bool {
    f.starts_with("ahci_") || f.starts_with("ncq_") || f.starts_with("vpd_")
}
/// scsi_disk/H:0:0:0 のファイル (Linux の sd_disk_attrs と uevent)
const SDISK_FILES: [(&str, u32); 19] = [
    ("FUA", 0o444),
    ("allow_restart", 0o644),
    ("app_tag_own", 0o444),
    ("cache_type", 0o644),
    ("manage_restart", 0o644),
    ("manage_runtime_start_stop", 0o644),
    ("manage_shutdown", 0o644),
    ("manage_start_stop", 0o444),
    ("manage_system_start_stop", 0o644),
    ("max_medium_access_timeouts", 0o644),
    ("max_retries", 0o644),
    ("max_write_same_blocks", 0o644),
    ("protection_mode", 0o444),
    ("protection_type", 0o644),
    ("provisioning_mode", 0o644),
    ("thin_provisioning", 0o444),
    ("uevent", 0o644),
    ("zeroing_mode", 0o644),
    ("zoned_cap", 0o444),
];
/// bsg/H:0:0:0 と scsi_device/H:0:0:0 のファイル
const BSG_FILES: [&str; 2] = ["dev", "uevent"];
/// ディスクのファイル (Linux の disk_attrs と uevent)
const DISK_FILES: [(&str, u32); 18] = [
    ("alignment_offset", 0o444),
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
    ("size", 0o444),
    ("stat", 0o444),
    ("uevent", 0o644),
];
const DISK_DIRS: [&str; 4] = ["holders", "mq", "queue", "slaves"];
const MQ_FILES: [&str; 3] = ["cpu_list", "nr_reserved_tags", "nr_tags"];
/// queue のファイル (Linux の blk-sysfs.c の queue_attrs と blk_mq_queue_attrs。値の決まっているものは値も。空は
/// 下の queue_file で決める)
const QUEUE_FILES: [(&str, u32, &str); 50] = [
    ("add_random", 0o644, "1"),
    ("async_depth", 0o644, "2"),
    ("atomic_write_boundary_bytes", 0o444, "0"),
    ("atomic_write_max_bytes", 0o444, "0"),
    ("atomic_write_unit_max_bytes", 0o444, "0"),
    ("atomic_write_unit_min_bytes", 0o444, "0"),
    ("chunk_sectors", 0o444, "0"),
    ("dax", 0o444, "0"),
    ("discard_granularity", 0o444, "0"),
    ("discard_max_bytes", 0o644, "0"),
    ("discard_max_hw_bytes", 0o444, "0"),
    ("discard_zeroes_data", 0o444, "0"),
    ("dma_alignment", 0o444, "511"),
    ("fua", 0o444, ""),
    ("hw_sector_size", 0o444, "512"),
    ("io_poll", 0o644, "0"),
    ("io_poll_delay", 0o644, "-1"),
    ("io_timeout", 0o644, "30000"),
    ("iostats", 0o644, "1"),
    ("iostats_passthrough", 0o644, "0"),
    ("logical_block_size", 0o444, "512"),
    ("max_discard_segments", 0o444, "1"),
    ("max_hw_sectors_kb", 0o444, ""),
    ("max_integrity_segments", 0o444, "0"),
    ("max_sectors_kb", 0o644, ""),
    ("max_segment_size", 0o444, "65536"),
    ("max_segments", 0o444, "2048"),
    ("max_write_streams", 0o444, "0"),
    ("minimum_io_size", 0o444, "512"),
    ("nomerges", 0o644, "0"),
    ("nr_requests", 0o644, "2"),
    ("nr_zones", 0o444, "0"),
    ("optimal_io_size", 0o444, "0"),
    ("physical_block_size", 0o444, "512"),
    ("read_ahead_kb", 0o644, ""),
    ("rotational", 0o644, "1"),
    ("rq_affinity", 0o644, "1"),
    ("scheduler", 0o644, "none [mq-deadline] kyber "),
    ("stable_writes", 0o644, "0"),
    ("virt_boundary_mask", 0o444, "0"),
    ("write_cache", 0o644, ""),
    ("write_same_max_bytes", 0o444, "0"),
    ("write_stream_granularity", 0o444, "0"),
    ("write_zeroes_max_bytes", 0o444, "0"),
    ("write_zeroes_unmap_max_bytes", 0o644, "0"),
    ("write_zeroes_unmap_max_hw_bytes", 0o444, "0"),
    ("zone_append_max_bytes", 0o444, "0"),
    ("zone_write_granularity", 0o444, "0"),
    ("zoned", 0o444, "none"),
    ("iosched", 0, ""),
];
/// 区画のファイル (Linux の part_attrs と uevent)
const PART_FILES: [(&str, u32); 10] = [
    ("alignment_offset", 0o444),
    ("dev", 0o444),
    ("discard_alignment", 0o444),
    ("inflight", 0o444),
    ("partition", 0o444),
    ("ro", 0o444),
    ("size", 0o444),
    ("start", 0o444),
    ("stat", 0o444),
    ("uevent", 0o644),
];

fn st(k: u8) -> Option<Dev> {
    match k {
        BARE.. => Dev::bare(k - BARE),
        ATA.. => crate::ahci::get((k - ATA) as usize).map(Dev::ata),
        _ => crate::usbstor::stor(k).map(Dev::usb),
    }
}

/// queue/ のつまみの鍵 (diskseq) と、ドライバの決めるもの
fn qhw(k: u8) -> Option<(u64, crate::blkqueue::Hw)> {
    let d = st(k).filter(|s| s.disk != 0)?.disk;
    Some((crate::blkqueue::key(d), crate::block::queue_hw(d)))
}

/// ディスク (sd がついたもの)
fn gd(k: u8) -> Option<&'static crate::block::Gendisk> {
    crate::block::gendisk(st(k).filter(|s| s.disk != 0)?.disk).map(|g| &*g)
}

/// 区画 (番号: 0 はディスク全体)
fn part(k: u8, n: u8) -> Option<crate::block::Part> {
    gd(k)?.parts.iter().find(|p| p.num == n as usize).copied()
}

fn slots() -> impl Iterator<Item = (u8, Dev)> {
    let ata = crate::ahci::ports().take((BARE - ATA) as usize).map(|(k, p)| (ATA + k as u8, Dev::ata(p)));
    ata.chain(crate::usbstor::slots().map(|(k, s)| (k, Dev::usb(s))))
}

/// ディスクのあるもの (SCSI でないものも)
fn disks() -> impl Iterator<Item = u8> {
    slots().filter(|s| s.1.disk != 0).map(|s| s.0).chain((1..=u8::MAX - BARE).filter(|&d| Dev::bare(d).is_some()).map(|d| BARE + d))
}

/// bsg の minor (Linux は装置を見つけた順)
fn bsg_minor(k: u8) -> usize {
    slots().filter(|(_, s)| s.sdev).position(|(j, _)| j == k).unwrap_or(0)
}

/// H:0:0:0 の名前
fn sname(s: &Dev) -> String {
    format!("{}:0:0:0", s.host)
}

fn part_name(k: u8, n: u8) -> Option<String> {
    let p = part(k, n)?;
    Some(crate::block::part_name(&p).trim_start_matches("/dev/").into())
}

/// /sys からの道 (ディレクトリ)
fn path(n: S) -> Option<String> {
    Some(match n {
        S::Bus => "bus/scsi".into(),
        S::Devs => "bus/scsi/devices".into(),
        S::Drivers => "bus/scsi/drivers".into(),
        S::Drv => "bus/scsi/drivers/sd".into(),
        S::Class(c) => format!("class/{}", CLASSES[c as usize]),
        S::Host(k) => {
            let s = st(k)?;
            match s.at {
                At::Usb(b, d, i) => format!("devices/{}/host{}", crate::sysusb::intf_dir(b, d, i)?.1, s.host),
                At::Ata(_) => format!("{}/host{}", path(S::Ata(k))?, s.host),
                At::Bare => return None,
            }
        }
        S::Ata(k) => {
            let p = st(k)?.port()?;
            format!("devices/{}/ata{}", crate::pci::path(crate::ahci::hba(p).pci), p.ata)
        }
        S::HostCls(k) => format!("{}/scsi_host", path(S::Host(k))?),
        S::Shost(k) => format!("{}/host{}", path(S::HostCls(k))?, st(k)?.host),
        S::Target(k) => format!("{}/target{}:0:0", path(S::Host(k))?, st(k)?.host),
        S::Sdev(k) => format!("{}/{}", path(S::Target(k))?, sname(&st(k)?)),
        S::SdevSub(k, c) => format!("{}/{}", path(S::Sdev(k))?, SUBS[c as usize]),
        S::Cls(k, c) => format!("{}/{}", path(S::SdevSub(k, c))?, sname(&st(k)?)),
        S::Disk(k) if k >= BARE => format!("block/{}", gd(k)?.name),
        S::Disk(k) => format!("{}/{}", path(S::SdevSub(k, 0))?, gd(k)?.name),
        S::DiskSub(k, d) => format!("{}/{}", path(S::Disk(k))?, DISK_DIRS[d as usize]),
        S::Mq0(k) => format!("{}/0", path(S::DiskSub(k, 1))?),
        S::Mq0Cpu(k, c) => format!("{}/cpu{}", path(S::Mq0(k))?, c),
        S::Iosched(k) => format!("{}/iosched", path(S::DiskSub(k, 2))?),
        S::Part(k, n) => format!("{}/{}", path(S::Disk(k))?, part_name(k, n)?),
        S::PartHolders(k, n) => format!("{}/holders", path(S::Part(k, n))?),
        _ => return None,
    })
}

use crate::sysfs::rel;

/// usb_storage か ahci がいるか (/sys/bus/scsi や /sys/class/scsi_host を見せるか)。モジュールとして読みこんでいなくても、root が USB の
/// ディスクなら、起動のときに起きている (block.rs の added_root)
pub fn present() -> bool {
    crate::usbstor::active() || crate::ahci::ports().next().is_some()
}

pub fn is_dir(n: S) -> bool {
    matches!(
        n,
        S::Bus
            | S::Devs
            | S::Drivers
            | S::Drv
            | S::Ata(_)
            | S::Host(_)
            | S::HostCls(_)
            | S::Shost(_)
            | S::Target(_)
            | S::Sdev(_)
            | S::SdevSub(..)
            | S::Cls(..)
            | S::Disk(_)
            | S::DiskSub(..)
            | S::Mq0(_)
            | S::Mq0Cpu(..)
            | S::Iosched(_)
            | S::Part(..)
            | S::PartHolders(..)
            | S::Class(_)
    )
}

pub fn ino(n: S) -> u64 {
    let (t, a, b, c): (u64, u8, u8, u8) = match n {
        S::Bus => (0, 0, 0, 0),
        S::Devs => (1, 0, 0, 0),
        S::Drivers => (2, 0, 0, 0),
        S::BusFile(f) => (3, f, 0, 0),
        S::BusLink(k, t) => (4, k, t, 0),
        S::Drv => (5, 0, 0, 0),
        S::DrvFile(f) => (6, f, 0, 0),
        S::DrvLink(k) => (7, k, 0, 0),
        S::Host(k) => (8, k, 0, 0),
        S::HostFile(k) => (9, k, 0, 0),
        S::HostLink(k) => (10, k, 0, 0),
        S::HostCls(k) => (11, k, 0, 0),
        S::Shost(k) => (12, k, 0, 0),
        S::ShostFile(k, f) => (13, k, f, 0),
        S::ShostLink(k, l) => (14, k, l, 0),
        S::Target(k) => (15, k, 0, 0),
        S::TargetFile(k) => (16, k, 0, 0),
        S::TargetLink(k) => (17, k, 0, 0),
        S::Sdev(k) => (18, k, 0, 0),
        S::SdevFile(k, f) => (19, k, f, 0),
        S::SdevLink(k, l) => (20, k, l, 0),
        S::SdevSub(k, c) => (21, k, c, 0),
        S::Cls(k, c) => (22, k, c, 0),
        S::ClsFile(k, c, f) => (23, k, c, f),
        S::ClsLink(k, c, l) => (24, k, c, l),
        S::Disk(k) => (25, k, 0, 0),
        S::DiskFile(k, f) => (26, k, f, 0),
        S::DiskLink(k, l) => (27, k, l, 0),
        S::DiskSub(k, d) => (28, k, d, 0),
        S::Mq0(k) => (29, k, 0, 0),
        S::Mq0File(k, f) => (30, k, f, 0),
        S::Mq0Cpu(k, c) => (31, k, c, 0),
        S::QueueFile(k, f) => (32, k, f, 0),
        S::Iosched(k) => (33, k, 0, 0),
        S::IoschedFile(k, f) => (34, k, f, 0),
        S::Part(k, n) => (35, k, n, 0),
        S::PartFile(k, n, f) => (36, k, n, f),
        S::PartLink(k, n) => (37, k, n, 0),
        S::PartHolders(k, n) => (38, k, n, 0),
        S::Class(c) => (39, c, 0, 0),
        S::ClassLink(c, k) => (40, c, k, 0),
        S::BlockLink(k) => (41, k, 0, 0),
        S::ClassBlockLink(k, n) => (42, k, n, 0),
        S::DevBlockLink(k, n) => (43, k, n, 0),
        S::DevCharLink(k) => (44, k, 0, 0),
        S::Ata(k) => (45, k, 0, 0),
        S::AtaFile(k) => (46, k, 0, 0),
    };
    1 << 53 | t << 40 | (a as u64) << 16 | (b as u64) << 8 | c as u64
}

pub fn parent(n: S) -> Up {
    Up::S(match n {
        S::Bus => return Up::Bus,
        S::Devs | S::Drivers | S::BusFile(_) => S::Bus,
        S::BusLink(..) => S::Devs,
        S::Drv => S::Drivers,
        S::DrvFile(_) | S::DrvLink(_) => S::Drv,
        S::Host(k) => {
            return match st(k).map(|s| s.at) {
                Some(At::Ata(_)) => Up::S(S::Ata(k)),
                Some(At::Usb(b, d, i)) => crate::sysusb::intf_dir(b, d, i).map_or(Up::Bus, |(u, _)| Up::Usb(u)),
                _ => Up::Bus,
            };
        }
        S::Ata(k) => return st(k).and_then(|s| s.port()).map_or(Up::Bus, |p| Up::Pci(crate::ahci::hba(p).pci as u8)),
        S::AtaFile(k) => S::Ata(k),
        S::HostFile(k) | S::HostLink(k) | S::HostCls(k) | S::Target(k) => S::Host(k),
        S::Shost(k) => S::HostCls(k),
        S::ShostFile(k, _) | S::ShostLink(k, _) => S::Shost(k),
        S::TargetFile(k) | S::TargetLink(k) | S::Sdev(k) => S::Target(k),
        S::SdevFile(k, _) | S::SdevLink(k, _) | S::SdevSub(k, _) => S::Sdev(k),
        S::Cls(k, c) => S::SdevSub(k, c),
        S::ClsFile(k, c, _) | S::ClsLink(k, c, _) => S::Cls(k, c),
        S::Disk(k) if k >= BARE => return Up::Block,
        S::Disk(k) => S::SdevSub(k, 0),
        S::DiskFile(k, _) | S::DiskLink(k, _) | S::DiskSub(k, _) | S::Part(k, _) => S::Disk(k),
        S::Mq0(k) => S::DiskSub(k, 1),
        S::Mq0File(k, _) | S::Mq0Cpu(k, _) => S::Mq0(k),
        S::QueueFile(k, _) | S::Iosched(k) => S::DiskSub(k, 2),
        S::IoschedFile(k, _) => S::Iosched(k),
        S::PartFile(k, n, _) | S::PartLink(k, n) | S::PartHolders(k, n) => S::Part(k, n),
        S::Class(_) => return Up::Class,
        S::ClassLink(c, _) => S::Class(c),
        S::BlockLink(_) => return Up::Block,
        S::ClassBlockLink(..) => return Up::ClassBlock,
        S::DevBlockLink(..) => return Up::DevBlock,
        S::DevCharLink(_) => return Up::DevChar,
    })
}

/// ディスクか区画のディレクトリ
fn blk(k: u8, n: u8) -> S {
    if n == 0 { S::Disk(k) } else { S::Part(k, n) }
}

pub fn link(n: S) -> Option<String> {
    let at = |d: S, to: &str| Some(rel(&path(d)?, to));
    let to = |d: S| path(d);
    match n {
        S::BusLink(k, t) => at(S::Devs, &to([S::Host(k), S::Target(k), S::Sdev(k)][t as usize])?),
        S::DrvLink(k) => at(S::Drv, &to(S::Sdev(k))?),
        S::HostLink(k) => at(S::Host(k), "bus/scsi"),
        S::ShostLink(k, 0) => at(S::Shost(k), &to(S::Host(k))?),
        S::ShostLink(k, _) => at(S::Shost(k), "class/scsi_host"),
        S::TargetLink(k) => at(S::Target(k), "bus/scsi"),
        S::SdevLink(k, 0) => at(S::Sdev(k), "bus/scsi/drivers/sd"),
        S::SdevLink(k, _) => at(S::Sdev(k), "bus/scsi"),
        S::ClsLink(k, c, 0) => at(S::Cls(k, c), &to(S::Sdev(k))?),
        S::ClsLink(k, c, _) => at(S::Cls(k, c), &format!("class/{}", SUBS[c as usize])),
        S::DiskLink(k, 0) => at(S::Disk(k), &to(S::Sdev(k))?),
        S::DiskLink(k, 2) => at(S::Disk(k), &format!("devices/virtual/bdi/{}", crate::sysfs::bdi_name(st(k)?.disk)?)),
        S::DiskLink(k, _) => at(S::Disk(k), "class/block"),
        S::PartLink(k, n) => at(S::Part(k, n), "class/block"),
        S::ClassLink(c, k) => at(S::Class(c), &to([S::Shost(k), S::Cls(k, 2), S::Cls(k, 3), S::Cls(k, 1)][c as usize])?),
        S::BlockLink(k) => Some(rel("block", &to(S::Disk(k))?)),
        S::ClassBlockLink(k, n) => Some(rel("class/block", &to(blk(k, n))?)),
        S::DevBlockLink(k, n) => Some(rel("dev/block", &to(blk(k, n))?)),
        S::DevCharLink(k) => Some(rel("dev/char", &to(S::Cls(k, 1))?)),
        _ => None,
    }
}

/// ファイルの mode (ディレクトリとリンクは sysfs.rs が決める)
pub fn mode(n: S) -> u32 {
    match n {
        S::BusFile(f) => BUS_FILES[f as usize].1,
        S::DrvFile(_) => 0o200,
        S::AtaFile(_) | S::HostFile(_) | S::TargetFile(_) => 0o644,
        S::ShostFile(_, f) => SHOST_FILES[f as usize].1,
        S::SdevFile(_, f) => SDEV_FILES[f as usize].1,
        S::ClsFile(_, 3, f) => SDISK_FILES[f as usize].1,
        S::ClsFile(_, 1, 0) => 0o444,
        S::ClsFile(..) => 0o644,
        S::DiskFile(_, f) => DISK_FILES[f as usize].1,
        S::QueueFile(_, f) => QUEUE_FILES[f as usize].1,
        S::IoschedFile(..) => 0o644,
        S::PartFile(_, _, f) => PART_FILES[f as usize].1,
        _ => 0o444,
    }
}

/// ファイルの大きさ (inquiry は bin_attribute で、Linux は INQUIRY の長さ)
pub fn size(n: S) -> u64 {
    match n {
        S::SdevFile(k, f) if SDEV_FILES[f as usize].0 == "inquiry" => st(k).map_or(36, |s| s.inquiry.len() as u64),
        S::SdevFile(k, f) if SDEV_FILES[f as usize].0.starts_with("vpd_") => read(n).map_or(0, |v| v.len() as u64) + (k < ATA) as u64,
        _ => 4096,
    }
}

/// ディレクトリの中
pub fn children(n: S) -> Vec<(String, S)> {
    let mut v: Vec<(String, S)> = Vec::new();
    let named = |files: &[&str], f: fn(u8) -> S| files.iter().enumerate().map(|(i, x)| (String::from(*x), f(i as u8))).collect::<Vec<_>>();
    match n {
        S::Bus => {
            v.push(("devices".into(), S::Devs));
            v.push(("drivers".into(), S::Drivers));
            v.extend(BUS_FILES.iter().enumerate().map(|(f, x)| (x.0.into(), S::BusFile(f as u8))));
        }
        S::Devs => {
            for (k, s) in slots() {
                v.push((format!("host{}", s.host), S::BusLink(k, 0)));
                if s.sdev {
                    v.push((format!("target{}:0:0", s.host), S::BusLink(k, 1)));
                    v.push((sname(&s), S::BusLink(k, 2)));
                }
            }
        }
        S::Drivers => v.push(("sd".into(), S::Drv)),
        S::Drv => {
            v.extend(named(&DRV_FILES, S::DrvFile));
            v.extend(slots().filter(|s| s.1.disk != 0).map(|(k, s)| (sname(&s), S::DrvLink(k))));
        }
        S::Host(k) => {
            let Some(s) = st(k) else { return v };
            v.push(("scsi_host".into(), S::HostCls(k)));
            v.push(("subsystem".into(), S::HostLink(k)));
            if s.sdev {
                v.push((format!("target{}:0:0", s.host), S::Target(k)));
            }
            v.push(("uevent".into(), S::HostFile(k)));
        }
        S::Ata(k) => {
            v.extend(st(k).map(|s| (format!("host{}", s.host), S::Host(k))));
            v.push(("uevent".into(), S::AtaFile(k)));
        }
        S::HostCls(k) => v.extend(st(k).map(|s| (format!("host{}", s.host), S::Shost(k)))),
        S::Shost(k) => {
            v.extend(SHOST_FILES.iter().enumerate().filter(|(_, x)| shown(k, x.0)).map(|(f, x)| (x.0.into(), S::ShostFile(k, f as u8))));
            v.push(("device".into(), S::ShostLink(k, 0)));
            v.push(("subsystem".into(), S::ShostLink(k, 1)));
        }
        S::Target(k) => {
            v.extend(st(k).filter(|s| s.sdev).map(|s| (sname(&s), S::Sdev(k))));
            v.push(("subsystem".into(), S::TargetLink(k)));
            v.push(("uevent".into(), S::TargetFile(k)));
        }
        S::Sdev(k) => {
            let disk = gd(k).is_some();
            v.extend(SDEV_FILES.iter().enumerate().filter(|(_, x)| shown(k, x.0)).map(|(f, x)| (x.0.into(), S::SdevFile(k, f as u8))));
            if disk {
                v.push(("driver".into(), S::SdevLink(k, 0)));
            }
            v.push(("subsystem".into(), S::SdevLink(k, 1)));
            for (c, x) in SUBS.iter().enumerate() {
                if disk || matches!(*x, "bsg" | "scsi_device") {
                    v.push(((*x).into(), S::SdevSub(k, c as u8)));
                }
            }
        }
        S::SdevSub(k, 0) => v.extend(gd(k).map(|g| (g.name.clone(), S::Disk(k)))),
        S::SdevSub(k, c) => v.extend(st(k).map(|s| (sname(&s), S::Cls(k, c)))),
        S::Cls(k, c) => {
            match c {
                1 => v.extend(BSG_FILES.iter().enumerate().map(|(f, x)| ((*x).into(), S::ClsFile(k, c, f as u8)))),
                3 => v.extend(SDISK_FILES.iter().enumerate().map(|(f, x)| (x.0.into(), S::ClsFile(k, c, f as u8)))),
                _ => v.push(("uevent".into(), S::ClsFile(k, c, 1))),
            }
            v.push(("device".into(), S::ClsLink(k, c, 0)));
            v.push(("subsystem".into(), S::ClsLink(k, c, 1)));
        }
        S::Disk(k) => {
            let Some(g) = gd(k) else { return v };
            v.extend(DISK_FILES.iter().enumerate().map(|(f, x)| (x.0.into(), S::DiskFile(k, f as u8))));
            v.push(("bdi".into(), S::DiskLink(k, 2)));
            if k < BARE {
                v.push(("device".into(), S::DiskLink(k, 0)));
            }
            v.push(("subsystem".into(), S::DiskLink(k, 1)));
            v.extend(DISK_DIRS.iter().enumerate().map(|(d, x)| ((*x).into(), S::DiskSub(k, d as u8))));
            for p in g.parts.iter().filter(|p| p.num != 0) {
                v.extend(part_name(k, p.num as u8).map(|m| (m, S::Part(k, p.num as u8))));
            }
        }
        S::DiskSub(k, 1) => v.push(("0".into(), S::Mq0(k))),
        S::DiskSub(k, 2) => {
            // iosched/ はエレベーターが none のときない
            let elv = qhw(k).is_some_and(|(key, hw)| !crate::blkqueue::iosched_files(key, &hw).is_empty());
            for (f, x) in QUEUE_FILES.iter().enumerate().filter(|(_, x)| x.1 != 0 || elv) {
                v.push((x.0.into(), if x.1 == 0 { S::Iosched(k) } else { S::QueueFile(k, f as u8) }));
            }
        }
        S::Mq0(k) => {
            v.extend(MQ_FILES.iter().enumerate().map(|(f, x)| ((*x).into(), S::Mq0File(k, f as u8))));
            v.extend((0..crate::smp::online().max(1).min(256)).map(|c| (format!("cpu{}", c), S::Mq0Cpu(k, c as u8))));
        }
        S::Iosched(k) => {
            if let Some((key, hw)) = qhw(k) {
                for &f in crate::blkqueue::iosched_files(key, &hw) {
                    let i = crate::blkqueue::IOSCHED.iter().position(|&x| x == f).unwrap_or(0);
                    v.push((f.into(), S::IoschedFile(k, i as u8)));
                }
            }
        }
        S::Part(k, n) => {
            v.extend(PART_FILES.iter().enumerate().map(|(f, x)| (x.0.into(), S::PartFile(k, n, f as u8))));
            v.push(("holders".into(), S::PartHolders(k, n)));
            v.push(("subsystem".into(), S::PartLink(k, n)));
        }
        S::Class(c) => {
            for (k, s) in slots() {
                let has = match c {
                    0 => true,
                    2 => s.disk != 0,
                    _ => s.sdev,
                };
                if has {
                    v.push((if c == 0 { format!("host{}", s.host) } else { sname(&s) }, S::ClassLink(c, k)));
                }
            }
        }
        _ => {}
    }
    v
}

/// SATA だけのファイルは、SATA のものにだけ (TRIM のない装置に VPD の B2 はない。ahci_port_cmd は実装されたポートだけ)
fn shown(k: u8, f: &str) -> bool {
    // max_sectors は usb-storage のもの (sysfs_device_attr_list。uas にはない)
    if f == "max_sectors" && (k >= ATA || st(k).is_some_and(|s| s.uas.is_some())) {
        return false;
    }
    !ata_only(f) || k >= ATA && (f != "ahci_port_cmd" || st(k).and_then(|s| s.port()).and_then(crate::ahci::port_cmd).is_some())
}

pub fn lookup(n: S, name: &str) -> Result<S, i64> {
    children(n).into_iter().find(|c| c.0 == name).map(|c| c.1).ok_or(-ENOENT)
}

// ---- sysfs.rs の入口から ----

/// /sys/block の sdX (SCSI でないものは、ここにじかに)
pub fn blocks() -> Vec<(String, S)> {
    disks().filter_map(|k| Some((gd(k)?.name.clone(), if k >= BARE { S::Disk(k) } else { S::BlockLink(k) }))).collect()
}

/// /sys/class/block の sdX と sdXN、/sys/dev/block の 8:N (dev が true)
pub fn class_blocks(dev: bool) -> Vec<(String, S)> {
    let mut v = Vec::new();
    for k in disks() {
        let Some(g) = gd(k) else { continue };
        for p in &g.parts {
            let n = p.num as u8;
            if dev {
                let (ma, mi) = crate::block::dev_of_part(p);
                v.push((format!("{}:{}", ma, mi), S::DevBlockLink(k, n)));
            } else if let Some(m) = part_name(k, n) {
                v.push((m, S::ClassBlockLink(k, n)));
            }
        }
    }
    v
}

/// /sys/dev/char の 252:N (bsg)
pub fn dev_chars() -> Vec<(String, S)> {
    slots().filter(|s| s.1.sdev).enumerate().map(|(n, (k, _))| (format!("{}:{}", BSG_MAJOR, n), S::DevCharLink(k))).collect()
}

/// USB の口 (バス、装置、bInterfaceNumber) の下の hostH
pub fn usb_children(b: u8, d: u8, ifnum: u8) -> Vec<(String, S)> {
    slots().filter(|s| matches!(s.1.at, At::Usb(x, y, z) if (x, y, z) == (b, d, ifnum))).map(|(k, s)| (format!("host{}", s.host), S::Host(k))).collect()
}

/// PCI の装置 i の下の ataN
pub fn pci_children(i: usize) -> Vec<(String, S)> {
    crate::ahci::ports().take((BARE - ATA) as usize).filter(|(_, p)| crate::ahci::hba(p).pci == i).map(|(k, p)| (format!("ata{}", p.ata), S::Ata(ATA + k as u8))).collect()
}

/// ファイルの中身 (inquiry と VPD はバイトのまま)
pub fn read(n: S) -> Result<Vec<u8>, i64> {
    let s: String = match n {
        S::BusFile(0) => "1\n".into(),
        // 書くだけのもの (Linux は読むために開くと EACCES)
        S::BusFile(_) | S::DrvFile(_) => return Err(-EACCES),
        S::AtaFile(_) => String::new(),
        S::HostFile(_) => "DEVTYPE=scsi_host\n".into(),
        S::TargetFile(_) => "DEVTYPE=scsi_target\n".into(),
        S::ShostFile(k, f) => shost_file(&st(k).ok_or(-ENOENT)?, SHOST_FILES[f as usize].0)?,
        S::SdevFile(k, f) => return sdev_file(&st(k).ok_or(-ENOENT)?, SDEV_FILES[f as usize].0),
        S::ClsFile(k, 1, 0) => format!("{}:{}\n", BSG_MAJOR, bsg_minor(k)),
        S::ClsFile(k, 1, _) => format!("MAJOR={}\nMINOR={}\nDEVNAME=bsg/{}\n", BSG_MAJOR, bsg_minor(k), sname(&st(k).ok_or(-ENOENT)?)),
        S::ClsFile(k, 3, f) => sdisk_file(&st(k).ok_or(-ENOENT)?, SDISK_FILES[f as usize].0)?,
        S::ClsFile(..) => String::new(),
        S::DiskFile(k, f) => disk_file(k, 0, DISK_FILES[f as usize].0)?,
        S::PartFile(k, n, f) => disk_file(k, n, PART_FILES[f as usize].0)?,
        S::Mq0File(_, 0) => (0..crate::smp::online().max(1)).map(|c| format!("{}", c)).collect::<Vec<_>>().join(", ") + "\n",
        S::Mq0File(_, 1) => "0\n".into(),
        // タグはホストの can_queue (USB は 1、AHCI は 32)
        S::Mq0File(k, _) => format!("{}\n", qhw(k).ok_or(-ENOENT)?.1.depth),
        // 書けるつまみと、それで変わるもの (fua、max_hw_sectors_kb、write_cache なども) は blkqueue.rs
        S::QueueFile(k, f) => {
            let (key, hw) = qhw(k).ok_or(-ENOENT)?;
            let (name, _, v) = QUEUE_FILES[f as usize];
            // Linux の AHCI_MAX_SG と、TRIM の範囲は 1 つ (WRITE SAME から)
            let v = if (ATA..BARE).contains(&k) && name == "max_segments" { "168" } else { v };
            crate::blkqueue::show(key, &hw, name).unwrap_or_else(|| format!("{}\n", v))
        }
        S::IoschedFile(k, f) => {
            let (key, hw) = qhw(k).ok_or(-ENOENT)?;
            crate::blkqueue::iosched_show(key, &hw, f as usize)?
        }
        _ => return Err(-EINVAL),
    };
    Ok(s.into_bytes())
}

/// scsi_host/hostH (Linux の scsi_sysfs.c の shost_attrs。usb-storage の usb_stor_host_template の値)
fn shost_file(s: &Dev, f: &str) -> Result<String, i64> {
    // SATA のもの (ahci_sht と ahci_shost_attrs)
    if let Some(p) = s.port() {
        let h = crate::ahci::hba(p);
        match f {
            "ahci_host_cap2" => return Ok(format!("{:x}\n", h.cap2)),
            "ahci_host_caps" => return Ok(format!("{:x}\n", h.cap)),
            "ahci_host_version" => return Ok(format!("{:x}\n", h.vs)),
            "ahci_port_cmd" => return Ok(format!("{:x}\n", crate::ahci::port_cmd(p).ok_or(-EINVAL)?)),
            "can_queue" => return Ok("32\n".into()),
            "proc_name" => return Ok("ahci\n".into()),
            "sg_tablesize" => return Ok("168\n".into()),
            "unique_id" => return Ok(format!("{}\n", p.ata)),
            _ => {}
        }
    }
    // UAS のもの (uas_host_template)
    if let Some(n) = s.uas {
        match f {
            "can_queue" => return Ok(format!("{}\n", n)),
            "proc_name" => return Ok("uas\n".into()),
            _ => {}
        }
    }
    Ok(match f {
        "active_mode" | "supported_mode" => "Initiator\n".into(),
        "can_queue" | "nr_hw_queues" | "use_blk_mq" => "1\n".into(),
        "eh_deadline" => "off\n".into(),
        "host_reset" | "scan" => return Err(-EACCES),
        "proc_name" => "usb-storage\n".into(),
        "sg_tablesize" => "65535\n".into(),
        "state" => "running\n".into(),
        "uevent" => String::new(),
        _ => "0\n".into(),
    })
}

/// H:0:0:0 (Linux の scsi_sysfs.c の sdev_attrs: INQUIRY から。usb-storage は SKIP_IO_HINTS をつけ、VPD を読まない)
fn sdev_file(s: &Dev, f: &str) -> Result<Vec<u8>, i64> {
    if let Some(i) = s.ident()
        && let Some(v) = ata_file(i, f)
    {
        return Ok(v);
    }
    let q = s.inquiry;
    let text = |r: core::ops::Range<usize>| format!("{}\n", String::from_utf8_lossy(&q[r]));
    let st = match f {
        "blacklist" if s.uas.is_some() => "\n".into(),
        "blacklist" => "SKIP_IO_HINTS\n".into(),
        "delete" | "rescan" => return Err(-EACCES),
        "eh_timeout" => "10\n".into(),
        "inquiry" => return Ok(q.to_vec()),
        "iocounterbits" => "32\n".into(),
        "iorequest_cnt" => format!("0x{:x}\n", s.cnt[0]),
        "iodone_cnt" => format!("0x{:x}\n", s.cnt[1]),
        "ioerr_cnt" => format!("0x{:x}\n", s.cnt[2]),
        "iotmo_cnt" => format!("0x{:x}\n", s.cnt[3]),
        "max_sectors" => format!("{}\n", s.max_sectors),
        "modalias" => format!("scsi:t-0x{:02x}\n", q[0] & 0x1f),
        "model" => text(16..32),
        "queue_depth" => format!("{}\n", s.uas.unwrap_or(1)),
        // (INQUIRY の CmdQue)
        "queue_type" => if s.uas.is_some() && q[7] & 2 != 0 { "simple\n" } else { "none\n" }.into(),
        "rev" => text(32..36),
        // Linux の scsi_add_lun: 版が 2 から (と CCS の 1) は 1 足す
        "scsi_level" => format!("{}\n", (q[2] & 7) + ((q[2] & 7) >= 2 || ((q[2] & 7) == 1 && q[3] & 0xf == 1)) as u8),
        "serial" | "wwid" => return Err(-ENXIO),
        "state" => "running\n".into(),
        // sd の要求の時間切れ (秒。queue/io_timeout と同じもの)
        "timeout" => format!("{}\n", if s.disk != 0 { crate::block::timeout_ms(s.disk) / 1000 } else { 30 }),
        "type" => format!("{}\n", q[0] & 0x1f),
        "uevent" => format!("DEVTYPE=scsi_device\n{}MODALIAS=scsi:t-0x{:02x}\n", if s.disk != 0 { "DRIVER=sd\n" } else { "" }, q[0] & 0x1f),
        "vendor" => text(8..16),
        _ => "0\n".into(),
    };
    Ok(st.into_bytes())
}

/// SATA の H:0:0:0 の、USB のストレージとちがうもの (Linux の libata-scsi.c の ata_scsiop_inq_00、80、83、b0、b1、b2)
fn ata_file(i: &crate::ahci::Ident, f: &str) -> Option<Vec<u8>> {
    // 通し番号は右に、モデルは左によせる (IDENTIFY の字のならび)
    let (serial, model) = (format!("{:>20.20}", i.serial), format!("{:<40.40}", i.model));
    let page = |p: u8, b: &[u8]| {
        let mut v = alloc::vec![0, p, (b.len() >> 8) as u8, b.len() as u8];
        v.extend_from_slice(b);
        v
    };
    let long = |p: u8, set: &[(usize, &[u8])]| {
        let mut b = [0u8; 60];
        for (at, x) in set {
            b[at - 4..at - 4 + x.len()].copy_from_slice(x);
        }
        page(p, &b)
    };
    Some(match f {
        "blacklist" => b"\n".to_vec(),
        // NCQ の深さ (NCQ なしなら 1: Linux の ata_scsi_dev_config)
        "queue_depth" => format!("{}\n", i.depth).into_bytes(),
        "queue_type" => b"simple\n".to_vec(),
        "serial" => format!("{}\n", i.serial).into_bytes(),
        "wwid" => format!("t10.ATA     {}{}\n", model, serial).into_bytes(),
        "vpd_pg0" => page(0, if i.trim { &[0, 0x80, 0x83, 0xb0, 0xb1, 0xb2] } else { &[0, 0x80, 0x83, 0xb0, 0xb1] }),
        "vpd_pg80" => page(0x80, serial.as_bytes()),
        "vpd_pg83" => {
            let mut b = alloc::vec![2u8, 0, 0, 20];
            b.extend_from_slice(serial.as_bytes());
            b.extend_from_slice(&[2, 1, 0, 68]);
            b.extend_from_slice(format!("ATA     {}{}", model, serial).as_bytes());
            page(0x83, &b)
        }
        // 1 つの捨てるセクタ数と、かたまり
        "vpd_pgb0" => {
            let gran = ((i.physical / 512) as u16).to_be_bytes();
            let max = (64u64 * 0xffff).to_be_bytes();
            let one = 1u32.to_be_bytes();
            if i.trim { long(0xb0, &[(6, &gran), (28, &one), (36, &max)]) } else { long(0xb0, &[(6, &gran)]) }
        }
        // 回る速さ (1 は回らない)。形 (nominal form factor) は見ていない
        "vpd_pgb1" => long(0xb1, &[(4, &[0, i.ssd as u8])]),
        "vpd_pgb2" => page(0xb2, &[0, if i.trim { 0x40 } else { 0 }, 0, 0]),
        _ => return None,
    })
}

/// provisioning_mode に読み書きする字 (Linux の lbp_mode。番号は Lbp)
const LBP_MODES: [(&str, Lbp); 3] = [("full", Lbp::Full), ("unmap", Lbp::Unmap), ("disabled", Lbp::Disabled)];

/// scsi_disk/H:0:0:0 (Linux の sd.c の sd_disk_attrs)
fn sdisk_file(s: &Dev, f: &str) -> Result<String, i64> {
    // SATA のもの: 電源を切る前に止め (ata_scsi_dev_config)、TRIM は WRITE SAME(16) から
    if let Some(i) = s.ident() {
        match f {
            "manage_runtime_start_stop" | "manage_shutdown" => return Ok("1\n".into()),
            "provisioning_mode" if i.trim => return Ok("writesame_16\n".into()),
            "thin_provisioning" => return Ok(format!("{}\n", i.trim as u8)),
            _ => {}
        }
    }
    Ok(match f {
        "FUA" => format!("{}\n", s.fua as u8),
        "allow_restart" => "1\n".into(),
        "cache_type" => if s.wce { "write back\n" } else { "write through\n" }.into(),
        "max_medium_access_timeouts" => "2\n".into(),
        "max_retries" => "5\n".into(),
        "protection_mode" | "zoned_cap" => "none\n".into(),
        "provisioning_mode" => format!("{}\n", LBP_MODES[s.thin.mode as usize].0),
        "thin_provisioning" => format!("{}\n", s.thin.told as u8),
        "uevent" => String::new(),
        "zeroing_mode" => "write\n".into(),
        _ => "0\n".into(),
    })
}

/// ディスク (n = 0) と区画のファイル (Linux の genhd.c の disk_attrs と partitions/core.c の part_attrs)
fn disk_file(k: u8, n: u8, f: &str) -> Result<String, i64> {
    let (s, g) = (st(k).ok_or(-ENOENT)?, gd(k).ok_or(-ENOENT)?);
    let p = part(k, n).ok_or(-ENOENT)?;
    let (ma, mi) = crate::block::dev_of_part(&p);
    let name = part_name(k, n).ok_or(-ENOENT)?;
    Ok(match f {
        "dev" => format!("{}:{}\n", ma, mi),
        "diskseq" => format!("{}\n", g.seq),
        "events" | "events_async" => String::new(),
        "events_poll_msecs" => "-1\n".into(),
        "ext_range" => "256\n".into(),
        "inflight" => format!("{:8} {:8}\n", 0, 0),
        "partition" => format!("{}\n", n),
        "partscan" => "1\n".into(),
        "range" => "16\n".into(),
        "removable" => format!("{}\n", (s.inquiry[1] & 0x80 != 0) as u8),
        "ro" => format!("{}\n", crate::block::read_only(&p) as u8),
        "size" => format!("{}\n", p.len),
        "start" => format!("{}\n", p.start),
        "stat" => crate::block::stat_text(&crate::block::part_io(&p)),
        "uevent" if n == 0 => format!("MAJOR={}\nMINOR={}\nDEVNAME={}\nDEVTYPE=disk\nDISKSEQ={}\n", ma, mi, name, g.seq),
        "uevent" => {
            format!("MAJOR={}\nMINOR={}\nDEVNAME={}\nDEVTYPE=partition\nDISKSEQ={}\nPARTN={}\n{}", ma, mi, name, g.seq, n, crate::block::uevent_info(&p))
        }
        _ => "0\n".into(),
    })
}

pub fn write(n: S, b: &[u8]) -> Result<usize, i64> {
    let writable = mode(n) & 0o200 != 0;
    match n {
        // /sys/bus/scsi の drivers_autoprobe、drivers_probe、uevent とドライバの uevent、装置ごとの uevent: 受けとる
        // だけ (aios に udev はない)
        S::BusFile(_) | S::DrvFile(1) | S::AtaFile(_) | S::HostFile(_) | S::TargetFile(_) => Ok(b.len()),
        S::ShostFile(_, f) if SHOST_FILES[f as usize].0 == "uevent" => Ok(b.len()),
        S::SdevFile(_, f) if SDEV_FILES[f as usize].0 == "uevent" => Ok(b.len()),
        S::ClsFile(_, 1, 1) | S::ClsFile(_, 2, _) => Ok(b.len()),
        S::ClsFile(_, 3, f) if SDISK_FILES[f as usize].0 == "uevent" => Ok(b.len()),
        // Linux の provisioning_mode_store: 捨てられると言わない USB のケースでも、unmap と書けば UNMAP で捨てる (WRITE SAME はまだ)
        S::ClsFile(k, 3, f) if SDISK_FILES[f as usize].0 == "provisioning_mode" && k < ATA => {
            if !crate::cred::current().capable(crate::cred::CAP_SYS_ADMIN) {
                return Err(-EACCES);
            }
            match b.strip_suffix(b"\n").unwrap_or(b) {
                b"writesame_16" | b"writesame_10" | b"writesame_zero" => return Err(-EOPNOTSUPP),
                m => crate::usbstor::set_mode(k, LBP_MODES.iter().find(|x| x.0.as_bytes() == m).ok_or(-EINVAL)?.1),
            }
            Ok(b.len())
        }
        S::DiskFile(_, f) if matches!(DISK_FILES[f as usize].0, "uevent" | "events_poll_msecs") => Ok(b.len()),
        S::PartFile(_, _, 9) => Ok(b.len()),
        // queue/ のつまみと、エレベーターのつまみ (blkqueue.rs)
        S::QueueFile(k, f) if writable => {
            let (key, hw) = qhw(k).ok_or(-ENODEV)?;
            crate::blkqueue::store(key, &hw, QUEUE_FILES[f as usize].0, b).unwrap_or(Err(-EOPNOTSUPP))
        }
        S::IoschedFile(k, f) => {
            let (key, hw) = qhw(k).ok_or(-ENODEV)?;
            crate::blkqueue::iosched_store(key, &hw, f as usize, b)
        }
        // Linux の sdev_store_timeout (sscanf の %d)
        S::SdevFile(k, f) if SDEV_FILES[f as usize].0 == "timeout" => {
            let (key, hw) = qhw(k).ok_or(-ENODEV)?;
            let t = core::str::from_utf8(b).unwrap_or("").trim_start();
            let end = t.bytes().position(|c| !c.is_ascii_digit()).unwrap_or(t.len());
            let secs: u32 = t[..end].parse().map_err(|_| -EINVAL)?;
            crate::blkqueue::set_timeout(key, &hw, secs);
            Ok(b.len())
        }
        // ほかの書けるもの (装置を消す、探しなおすなど) は、まだできない
        _ if writable => Err(-EOPNOTSUPP),
        _ => Err(-EACCES),
    }
}
