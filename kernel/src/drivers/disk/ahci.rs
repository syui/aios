// AHCI (SATA のコントローラ: Linux の drivers/ata/ahci.c、libahci.c と libata): PCI の class 01:06:01 の装置。NVMe より前の PC の
// ディスク (QEMU は q35 にいつもある ich9-ahci)。
//
//   起こす     GHC.AE、HBA のリセット (GHC.HR) と、リセットで消える BIOS の書いたもの (CAP、CAP2、PI、Intel の PCS) の書きもどし。
//              実装されたポート (PI) ごとに、止めて、コマンドの並びと受けとった FIS の場所を置き、COMRESET (PxSCTL.DET)
//              をみないっしょに。つながったら (PxSSTS.DET = 3)、BSY と DRQ が落ちるのを待って ST を入れる
//   数える     signature が ATA のディスクなら IDENTIFY DEVICE (大きさ、モデル、キャッシュ、TRIM) と SET FEATURES (転送の形:
//              Linux の ata_dev_set_xfermode)。Linux と同じく SCSI のディスク sdX (8:N) として block.rs の add_disk へ
//   読み書き   NCQ (READ / WRITE FPDMA QUEUED) で、ディスクの言う深さ (32 まで) を並べて出す (blkq.rs の札がスロットとタグの番号)。
//              NCQ のないディスクと、NCQ のこわれているもの (NO_NCQ: Linux の __ata_dev_quirks) は、READ / WRITE DMA EXT (LBA48 も
//              なければ READ / WRITE DMA) で 1 度に 1 つ。ほかのコマンド (flush など) は NCQ と混ぜられないので、いつもひとりで。
//              起動の引数 libata.force=noncq で使わない。中身はカーネルのメモリのまま PRDT で渡す (つづいたページは 1 つに)。終わりは PxSACT と PxCI の印で見る。
//              待つのは nvme.rs と同じ 2 通り (回るか、眠って割り込みかタイマに起こしてもらう)
//   キャッシュ 書きこみのキャッシュ (IDENTIFY の 85 の bit 5) があれば、flush で FLUSH CACHE (EXT)
//   捨てる     DATA SET MANAGEMENT の TRIM (512 バイトに 64 この範囲: Linux の ATA_MAX_TRIM_RNUM)
//   しくじり   PxIS のエラーか時間切れなら、次に出す前にポートを起こしなおす (restart: ST を入れなおし、だめなら COMRESET と、
//              同じディスクかの IDENTIFY)。Linux と同じく、媒体が読めない (UNC) のでなければ、3 回まで出しなおす。
//              NCQ のとちゅうでしくじると、出ていたものはみなやめになる: 装置は READ LOG EXT の 10h のページを読むまで何も受け
//              ない (restart)。どれのしくじりかは、NCQ なしで 1 つずつ出しなおして見る。NCQ_FAULTS 回つづけば、NCQ はやめる
//   電源       切る前に、キャッシュを書き出して STANDBY IMMEDIATE (Linux の sd_shutdown。SSD が急に電源を失わないように)
//   割り込み   MSI か INTx (ほかの装置と線を分けあう)
//
// 書いてよいのは root のあるディスクだけ (block.rs の aios.disks)。起動のときに起こすのは、aios.disks=all か、起動の引数
// rd.modules_load=ahci があるときだけで、ほかは modprobe ahci で (PC の中のディスクは、ほかの OS のものかもしれない)。
// レジスタの大きさは BAR のまま使う (Intel の PCH は 2 KiB、QEMU は 4 KiB)。
// まだ: 光学ドライブ (ATAPI)、ポートマルチプライヤ、抜き差し、リンクの省電力、512 バイトでない論理セクタ、64 ビットの番地を
// 出せない HBA (S64A なし) で 4 GiB より上のメモリ
use crate::blkq::{self, BlkQ, Span};
use crate::block::{self, Gendisk, SECTOR, Unflushed};
use crate::cell::Bkl;
use crate::memlayout::v2p;
use crate::mmio::{r32, w32};
use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::ptr::write_volatile;
use core::sync::atomic::{AtomicBool, Ordering};

const EIO: i64 = 5;
const ENOMEM: i64 = 12;
const ENODEV: i64 = 19;
const EINVAL: i64 = 22;
const EROFS: i64 = 30;
const EOPNOTSUPP: i64 = 95;
const PAGE: usize = crate::memlayout::PGSIZE;

// HBA のレジスタ (AHCI 1.3.1 の 3.1)
const CAP: usize = 0x00;
const GHC: usize = 0x04;
const IS: usize = 0x08;
const PI: usize = 0x0c;
const VS: usize = 0x10;
const CAP2: usize = 0x24;
const PORTS_AT: usize = 0x100;
const PORT_LEN: usize = 0x80;
const CAP_S64A: u32 = 1 << 31;
const CAP_SNCQ: u32 = 1 << 30;
const CAP_SSS: u32 = 1 << 27;
const CAP_SCLO: u32 = 1 << 24;
const GHC_HR: u32 = 1;
const GHC_IE: u32 = 1 << 1;
const GHC_AE: u32 = 1 << 31;

// ポートのレジスタ (3.3)
const PX_CLB: usize = 0x00;
const PX_FB: usize = 0x08;
const PX_IS: usize = 0x10;
const PX_IE: usize = 0x14;
const PX_CMD: usize = 0x18;
const PX_TFD: usize = 0x20;
const PX_SIG: usize = 0x24;
const PX_SSTS: usize = 0x28;
const PX_SCTL: usize = 0x2c;
const PX_SERR: usize = 0x30;
const PX_SACT: usize = 0x34;
const PX_CI: usize = 0x38;
const CMD_ST: u32 = 1;
const CMD_SUD: u32 = 1 << 1;
const CMD_POD: u32 = 1 << 2;
const CMD_CLO: u32 = 1 << 3;
const CMD_FRE: u32 = 1 << 4;
const CMD_FR: u32 = 1 << 14;
const CMD_CR: u32 = 1 << 15;
/// PxCMD の ICC (31..28): リンクを起こす
const CMD_ICC: u32 = 0xf << 28;
const CMD_ICC_ACTIVE: u32 = 1 << 28;
const TFD_ERR: u32 = 1;
const TFD_DRQ: u32 = 1 << 3;
const TFD_BSY: u32 = 1 << 7;
/// 終わりを知らせるもの: D2H、PIO Setup、DMA Setup、Set Device Bits の FIS
const IE_DONE: u32 = 0xf;
/// しくじり: Task File Error、Host Bus の 2 つ、Interface Fatal、Overflow
const IS_ERR: u32 = 1 << 30 | 1 << 29 | 1 << 28 | 1 << 27 | 1 << 24;
const SIG_ATA: u32 = 0x0000_0101;

// ATA のコマンド
const ATA_DSM: u8 = 0x06;
const ATA_READ_EXT: u8 = 0x25;
const ATA_READ_LOG_EXT: u8 = 0x2f;
const ATA_WRITE_EXT: u8 = 0x35;
const ATA_FPDMA_READ: u8 = 0x60;
const ATA_FPDMA_WRITE: u8 = 0x61;
const ATA_READ: u8 = 0xc8;
const ATA_WRITE: u8 = 0xca;
const ATA_STANDBYNOW: u8 = 0xe0;
const ATA_FLUSH: u8 = 0xe7;
const ATA_FLUSH_EXT: u8 = 0xea;
const ATA_IDENTIFY: u8 = 0xec;
const ATA_SET_FEATURES: u8 = 0xef;
/// エラーのレジスタ: 装置がそのコマンドをことわった (ABRT)、媒体が読めない (UNC)
const ERR_ABRT: u32 = 1 << 2;
const ERR_UNC: u32 = 1 << 6;

/// NCQ のエラーのログのページ
const LOG_NCQ: u64 = 0x10;

/// コマンドの並び (32 こ × 32 バイト) と、受けとった FIS (256 バイト) を 1 ページに。コマンドの表 (FIS と PRDT) は、スロットごとに
/// 1 ページ
const FIS_AT: usize = 1024;
const PRDT_AT: usize = 0x80;
/// 1 つのコマンドのかたまりの数の上限 (表の 1 ページに入るだけ) と、運ぶ大きさの上限 (ほかの人が待つ長さ)
const NSEG: usize = (PAGE - PRDT_AT) / 16;
const MAX_BYTES: usize = 1 << 20;
/// PRDT の 1 つは 4 MiB まで
const SEG_BYTES: usize = 4 << 20;
/// 1 つの TRIM のセクタ数の上限 (範囲 64 こ × 65535: Linux の max_hw_discard_sectors)
const TRIM_RANGES: usize = SECTOR / 8;
const TRIM_LEN: u64 = 0xffff;
/// 時間切れ (Linux の SD_TIMEOUT、SD_FLUSH_TIMEOUT と、起こすときの 5 秒)
const RW_MS: u64 = 30_000;
const FLUSH_MS: u64 = 60_000;
const PROBE_MS: u64 = 5_000;
const TRIES: usize = 3;
/// NCQ をやめる、媒体のせいでないしくじりの数と、数えなおすまでの時間 (Linux の ata_eh_speed_down_verdict の、10 分に 3 回より
/// 多く、にあたる)
const NCQ_FAULTS: u32 = 4;
const NCQ_WINDOW: u64 = 600 * 1_000_000_000;
/// TRIM がこわれているもの (Linux の __ata_dev_quirks の ATA_QUIRK_NOTRIM)
const NO_TRIM: [&str; 2] = ["SuperSSpeed S238", "M88V29"];

/// NCQ がこわれているもの (Linux の __ata_dev_quirks の ATA_QUIRK_NONCQ): モデルと、ファームウェアの版のはじめの字 (`*` で終わる
/// モデルは、そこまで)。Seagate の SD1 は、Linux では SD15 から SD19 だけ
const NO_NCQ: [(&str, &str); 18] = [
    ("WDC WD740ADFD-00", ""),
    ("WDC WD740ADFD-00NLR1", ""),
    ("FUJITSU MHT2060BH", ""),
    ("Maxtor *", "BANC"),
    ("Maxtor 7V300F0", "VA111630"),
    ("ST380817AS", "3.42"),
    ("ST3160023AS", "3.42"),
    ("OCZ CORE_SSD", "02.10104"),
    ("ST31500341AS", "SD1"),
    ("ST31000333AS", "SD1"),
    ("ST3640323AS", "SD1"),
    ("ST3640623AS", "SD1"),
    ("ST3320613AS", "SD1"),
    ("ST3320813AS", "SD1"),
    ("HTS541060G9SA00", "MB3OC60D"),
    ("HTS541080G9SA00", "MB4OC60D"),
    ("HTS541010G9SA00", "MBZOC60D"),
    ("C300-CTFDDAC128MAG", "0001"),
];

/// IDENTIFY で読んだもの
pub struct Ident {
    pub model: String,
    pub serial: String,
    pub fw: String,
    pub sectors: u64,
    pub physical: u32,
    lba48: bool,
    /// 書きこみのキャッシュがあって、入っている
    pub wcache: bool,
    flush: u8,
    pub trim: bool,
    /// 並べて出せる数 (NCQ の深さ。1 なら NCQ なし)
    pub depth: u32,
    /// 回らない (SSD)
    pub ssd: bool,
    /// 転送の形 (UDMA の番号) と ATA の版
    udma: Option<u8>,
    version: u32,
}

/// 出したコマンドのしくじり
#[derive(Clone, Copy, PartialEq)]
enum Fault {
    /// PxIS と PxTFD
    Bad(u32, u32),
    Timeout,
    /// いっしょに出ていた、どれかがしくじった (自分かもしれない)
    Aborted,
    /// ポートを起こしなおせなかった
    Dead,
}

/// ポート (Linux の ata_port と、その SCSI のホスト。実装されていないポートも、Linux と同じくホストだけある)
pub struct Port {
    /// ポートのレジスタ (実装されていなければ 0)
    regs: usize,
    /// HBAS の番号と、その中のポートの番号
    hba: usize,
    pub no: u32,
    /// ataN の番号 (1 から) と、hostN の番号
    pub ata: u32,
    pub host: u32,
    list: *mut u8,
    /// スロットごとのコマンドの表 (はじめの 1 つは、いつもある)
    tables: Vec<*mut u8>,
    pub ident: Option<Ident>,
    pub inquiry: [u8; 96],
    /// block.rs のディスクの番号 (0 はまだ)
    pub disk: u8,
    /// 出ているコマンド (札はスロットの番号) と、スロットごとの時間切れの時刻。queued は、そのうち NCQ のもの
    q: BlkQ<Result<(), Fault>>,
    ends: [u64; 32],
    queued: u32,
    /// NCQ のしくじりの数 (NCQ_FAULTS で、もう使わない) とさいごの時刻、装置が NCQ のエラーのログを読むまで待っているか
    ncq_faults: u32,
    ncq_fault_at: u64,
    ncq_stuck: bool,
    /// 次に出す前に起こしなおす: しくじりで止まった (halted: ST を入れなおす) か、COMRESET から (broken)
    halted: bool,
    broken: bool,
    /// もう使えない (起こしなおせなかったか、ちがうディスクになった)
    dead: bool,
    /// まだキャッシュから出していない書きがあるか
    unflushed: Unflushed,
    /// 出したコマンド、終わったコマンド、しくじったコマンドの数 (Linux の iorequest_cnt、iodone_cnt、ioerr_cnt)
    pub cnt: [u32; 3],
}

pub struct Hba {
    regs: usize,
    pub pci: usize,
    irq: u32,
    map: u32,
    pub cap: u32,
    pub cap2: u32,
    pub vs: u32,
}

/// 起こしたもの (なくならないので、ポートは置いたまま動かさない)
static HBAS: Bkl<Vec<Hba>> = Bkl::new(Vec::new());
static PORTS: Bkl<Vec<*mut Port>> = Bkl::new(Vec::new());
static STARTED: AtomicBool = AtomicBool::new(false);

/// 出すコマンド (Linux の ata_taskfile)
#[derive(Clone, Copy, Default)]
struct Task {
    cmd: u8,
    feature: u16,
    lba: u64,
    count: u16,
    device: u8,
    write: bool,
}

#[track_caller]
fn port(k: usize) -> &'static mut Port {
    // SAFETY: Box::into_raw で置いたまま放さない。大きなロックを持つ人だけが触る
    unsafe { &mut *PORTS.get()[k] }
}

/// ポート (sysscsi.rs の /sys。番号つき)
pub fn ports() -> impl Iterator<Item = (usize, &'static Port)> {
    PORTS.get().iter().enumerate().map(|(k, &p)| (k, unsafe { &*p }))
}

pub fn get(k: usize) -> Option<&'static Port> {
    PORTS.get().get(k).map(|&p| unsafe { &*p })
}

pub fn hba(p: &Port) -> &'static Hba {
    &HBAS.get()[p.hba]
}

/// いまの PxCMD (/sys の ahci_port_cmd)
pub fn port_cmd(p: &Port) -> Option<u32> {
    (p.regs != 0).then(|| r32(p.regs + PX_CMD))
}

fn now() -> u64 {
    crate::timer::uptime_ns()
}

/// cond が true になるまで、ms まで回って待つ
fn wait_until(ms: u64, cond: impl Fn() -> bool) -> bool {
    let end = now() + ms * 1_000_000;
    while !cond() {
        if now() > end {
            return cond();
        }
        core::hint::spin_loop();
    }
    true
}

fn delay_ms(ms: u64) {
    wait_until(ms, || false);
}

impl Port {
    fn r(&self, off: usize) -> u32 {
        r32(self.regs + off)
    }

    fn w(&self, off: usize, v: u32) {
        w32(self.regs + off, v)
    }

    /// コマンドを止める (Linux の ahci_stop_engine: CR が落ちるまで 500 ms)
    fn stop(&self) -> bool {
        let c = self.r(PX_CMD);
        if c & (CMD_ST | CMD_CR) != 0 {
            self.w(PX_CMD, c & !CMD_ST);
        }
        wait_until(500, || self.r(PX_CMD) & CMD_CR == 0)
    }

    /// FIS を受けるのも止めて、メモリの場所を置き、受けはじめる (Linux の ahci_stop_fis_rx と ahci_start_fis_rx)
    fn place(&self) -> bool {
        let c = self.r(PX_CMD);
        self.w(PX_CMD, c & !CMD_FRE);
        if !wait_until(500, || self.r(PX_CMD) & CMD_FR == 0) {
            return false;
        }
        let pa = v2p(self.list as usize) as u64;
        self.w(PX_CLB, pa as u32);
        self.w(PX_CLB + 4, (pa >> 32) as u32);
        self.w(PX_FB, (pa + FIS_AT as u64) as u32);
        self.w(PX_FB + 4, (pa >> 32) as u32);
        // 回しはじめて (SUD、POD)、リンクを起こす
        let c = self.r(PX_CMD) & !CMD_ICC;
        self.w(PX_CMD, c | CMD_SUD | CMD_POD | CMD_ICC_ACTIVE);
        self.w(PX_CMD, self.r(PX_CMD) | CMD_FRE);
        let _ = self.r(PX_CMD);
        true
    }

    /// COMRESET の入りと切り (1 ms より長く)。省電力の 2 つの形へは移らせない (IPM = 3)
    fn comreset(&self, on: bool) {
        self.w(PX_SCTL, self.r(PX_SCTL) & 0xf0 | 0x300 | on as u32);
        let _ = self.r(PX_SCTL);
    }

    fn det(&self) -> u32 {
        self.r(PX_SSTS) & 0xf
    }

    /// COMRESET を切ったあと: つながって、装置が用意できるまで待ち、コマンドを受けはじめる。何もなければ false
    fn up(&self, ready_ms: u64) -> bool {
        if !wait_until(2_000, || self.det() == 3) {
            return false;
        }
        self.w(PX_SERR, self.r(PX_SERR));
        if !wait_until(ready_ms, || self.r(PX_TFD) & (TFD_BSY | TFD_DRQ) == 0) {
            println!("ata{}: not ready (TFD {:#x})", self.ata, self.r(PX_TFD));
            return false;
        }
        self.begin();
        true
    }

    /// コマンドを受けはじめる (Linux の ahci_start_engine)
    fn begin(&self) {
        self.w(PX_SERR, self.r(PX_SERR));
        self.w(PX_IS, self.r(PX_IS));
        self.w(PX_CMD, self.r(PX_CMD) | CMD_ST);
        let _ = self.r(PX_CMD);
    }

    /// NCQ で並べて出すか
    fn ncq(&self) -> bool {
        self.ident.as_ref().is_some_and(|i| i.depth > 1) && self.ncq_faults < NCQ_FAULTS
    }

    /// スロット slot にコマンドを置いて出す。segs は (物理アドレス, 長さ) で、どちらも偶数。queued なら、読み書きを NCQ の形に
    /// (セクタの数は feature に、count の上の 5 ビットはタグ)
    fn issue(&mut self, slot: usize, t: &Task, segs: &[(u64, u32)], queued: bool) {
        let nc = Task { cmd: if t.write { ATA_FPDMA_WRITE } else { ATA_FPDMA_READ }, feature: t.count, count: (slot as u16) << 3, device: 0x40, ..*t };
        let t = if queued { &nc } else { t };
        let page = self.tables[slot];
        let l = t.lba.to_le_bytes();
        // Register Host to Device の FIS (C = コマンド)
        let fis = [
            0x27,
            0x80,
            t.cmd,
            t.feature as u8,
            l[0],
            l[1],
            l[2],
            t.device,
            l[3],
            l[4],
            l[5],
            (t.feature >> 8) as u8,
            t.count as u8,
            (t.count >> 8) as u8,
            0,
            0,
        ];
        let table = v2p(page as usize) as u64;
        // SAFETY: list と表はこのポートのページで、このスロットのコマンドは出ていない
        unsafe {
            for (i, w) in fis.as_chunks::<4>().0.iter().enumerate() {
                write_volatile((page as *mut u32).add(i), u32::from_le_bytes(*w));
            }
            write_volatile((page as *mut u32).add(4), 0);
            let prdt = page.add(PRDT_AT) as *mut u32;
            for (i, &(pa, n)) in segs.iter().enumerate() {
                write_volatile(prdt.add(i * 4), pa as u32);
                write_volatile(prdt.add(i * 4 + 1), (pa >> 32) as u32);
                write_volatile(prdt.add(i * 4 + 2), 0);
                write_volatile(prdt.add(i * 4 + 3), n - 1);
            }
            // コマンドの頭: FIS の長さ (5 語)、書き、PRDT の数。運んだ数は HBA が書く
            let h = (self.list as *mut u32).add(slot * 8);
            write_volatile(h, 5 | (t.write as u32) << 6 | (segs.len() as u32) << 16);
            write_volatile(h.add(1), 0);
            write_volatile(h.add(2), table as u32);
            write_volatile(h.add(3), (table >> 32) as u32);
        }
        // メモリに書いたものを HBA が見る前に (Linux の writel の wmb)
        crate::arch::wmb();
        // 1 を書いたスロットだけが動く (0 は何もしない)
        if queued {
            self.w(PX_SACT, 1 << slot);
        }
        self.w(PX_CI, 1 << slot);
    }

    /// polled がスロット 0 に出したコマンドが終わったか
    fn check(&self) -> Option<Result<(), Fault>> {
        let is = self.r(PX_IS);
        if is != 0 {
            self.w(PX_IS, is);
        }
        if is & IS_ERR != 0 {
            return Some(Err(Fault::Bad(is, self.r(PX_TFD))));
        }
        if self.r(PX_CI) & 1 != 0 {
            return None;
        }
        // 印を見てから中身を読む
        crate::arch::dma_rmb();
        let tfd = self.r(PX_TFD);
        Some(if tfd & TFD_ERR != 0 { Err(Fault::Bad(is, tfd)) } else { Ok(()) })
    }

    /// コマンドを出して、終わるまで回って待つ (起こすときと、起こしなおすときだけ)
    fn polled(&mut self, t: &Task, segs: &[(u64, u32)], ms: u64) -> Result<(), Fault> {
        self.issue(0, t, segs, false);
        let end = now() + ms * 1_000_000;
        loop {
            if let Some(r) = self.check() {
                return r;
            }
            if now() > end {
                return Err(Fault::Timeout);
            }
            core::hint::spin_loop();
        }
    }

    /// IDENTIFY DEVICE の 256 語
    fn identify(&mut self) -> Result<[u16; 256], Fault> {
        self.words(&Task { cmd: ATA_IDENTIFY, ..Default::default() })
    }

    /// 256 語を読むコマンド
    fn words(&mut self, t: &Task) -> Result<[u16; 256], Fault> {
        let page = crate::kalloc::alloc().ok_or(Fault::Dead)?;
        let r = self.polled(t, &[(v2p(page as usize) as u64, SECTOR as u32)], PROBE_MS);
        let mut id = [0u16; 256];
        // SAFETY: HBA が書きおわったか、止めるまで触らない自分のページ
        unsafe { core::ptr::copy_nonoverlapping(page as *const u16, id.as_mut_ptr(), 256) };
        if r == Err(Fault::Timeout) {
            // まだ書くかもしれない: 止めてから放す
            self.stop();
        }
        crate::kalloc::free(page);
        r.map(|_| id.map(u16::from_le))
    }

    /// しくじったあとに、使えるようにもどす (Linux の ahci_error_handler)。装置が答えられる形なら ST を入れなおすだけ、
    /// でなければ COMRESET をして、転送の形を入れなおし、同じディスクかをたしかめる (回って待つ: まれなので)
    fn restart(&mut self) -> Result<(), Fault> {
        if self.dead {
            return Err(Fault::Dead);
        }
        let stopped = self.stop();
        let cap = HBAS.get()[self.hba].cap;
        if stopped && self.det() == 3 {
            if self.r(PX_TFD) & (TFD_BSY | TFD_DRQ) != 0 && cap & CAP_SCLO != 0 && !self.broken {
                self.w(PX_CMD, self.r(PX_CMD) | CMD_CLO);
                wait_until(500, || self.r(PX_CMD) & CMD_CLO == 0);
            }
            if !self.broken && self.r(PX_TFD) & (TFD_BSY | TFD_DRQ) == 0 {
                self.begin();
                self.halted = false;
                // NCQ のエラーのあと、装置はこのログを読むまで、ほかのコマンドをみなことわる (ACS の Queued Error)。読めなければ
                // COMRESET から。同じディスクかも見る (Linux の ATA_EH_REVALIDATE。QEMU では、前のエラーの印も、これで消える:
                // のこっていると、次の NCQ のコマンドがしくじったことになる)
                let log = Task { cmd: ATA_READ_LOG_EXT, lba: LOG_NCQ, count: 1, ..Default::default() };
                if (!core::mem::take(&mut self.ncq_stuck) || self.words(&log).is_ok()) && self.same() {
                    return Ok(());
                }
                self.stop();
            }
        }
        self.ncq_stuck = false;
        println!("ata{}: hard resetting link", self.ata);
        self.comreset(true);
        delay_ms(2);
        self.comreset(false);
        if !(self.up(10_000) && self.same()) {
            println!("ata{}: disabled", self.ata);
            self.dead = true;
            self.stop();
            return Err(Fault::Dead);
        }
        (self.halted, self.broken) = (false, false);
        self.set_xfer();
        println!("ata{}: link up again", self.ata);
        Ok(())
    }

    /// IDENTIFY の答えが、はじめのものと同じディスクか
    fn same(&mut self) -> bool {
        match (self.identify(), &self.ident) {
            (Ok(id), Some(was)) => text(&id, 10..20) == was.serial && text(&id, 27..47) == was.model && capacity(&id) == was.sectors,
            _ => false,
        }
    }

    /// 転送の形 (SET FEATURES の 03h。Linux はどの SATA のディスクにも出す。ことわられてもよい)
    fn set_xfer(&mut self) {
        let Some(u) = self.ident.as_ref().and_then(|i| i.udma) else { return };
        let t = Task { cmd: ATA_SET_FEATURES, feature: 0x03, count: 0x40 | u as u16, ..Default::default() };
        if let Err(e) = self.polled(&t, &[], PROBE_MS) {
            println!("ata{}.00: failed to set xfermode ({})", self.ata, why(e));
            let _ = self.recover(e);
        }
    }

    /// ことわられただけなら ST を入れなおす
    fn recover(&mut self, e: Fault) -> Result<(), Fault> {
        self.broken = e == Fault::Timeout;
        if self.broken { Err(e) } else { self.stop().then(|| self.begin()).ok_or(Fault::Dead) }
    }
}

fn why(f: Fault) -> String {
    match f {
        Fault::Bad(is, tfd) => format!("IS {:#x}, status {:#x}, error {:#x}", is, tfd & 0xff, tfd >> 8 & 0xff),
        Fault::Timeout => "timeout".into(),
        Fault::Aborted => "aborted".into(),
        Fault::Dead => "disabled".into(),
    }
}

/// IDENTIFY の字 (語の中は上のバイトが先。前と後ろの空白はとる)
fn text(id: &[u16; 256], r: core::ops::Range<usize>) -> String {
    let b: Vec<u8> = id[r].iter().flat_map(|w| w.to_be_bytes()).map(|c| if (0x20..0x7f).contains(&c) { c } else { b' ' }).collect();
    String::from_utf8_lossy(&b).trim().into()
}

/// LBA48 のコマンドが使えるか (83 と 86 の bit 10)
fn lba48(id: &[u16; 256]) -> bool {
    id[83] & 0xc400 == 0x4400 && id[86] & 1 << 10 != 0
}

/// セクタの数 (Linux の ata_id_n_sectors)
fn capacity(id: &[u16; 256]) -> u64 {
    let n = |r: core::ops::Range<usize>| id[r].iter().rev().fold(0u64, |v, &w| v << 16 | w as u64);
    if lba48(id) { n(100..104) } else { n(60..62) }
}

/// NCQ の深さ (75 と 76。Linux の ata_id_has_ncq と ata_id_queue_depth)。使えない、こわれている、使うなと言われたなら 1
fn depth(id: &[u16; 256]) -> u32 {
    let (model, fw) = (text(id, 27..47), text(id, 23..27));
    let broken = NO_NCQ.iter().any(|&(m, f)| match m.strip_suffix('*') {
        Some(m) => model.starts_with(m) && fw.starts_with(f),
        None => model == m && fw.starts_with(f),
    });
    let off = crate::dtb::arg("libata.force").is_some_and(|a| a.split(',').any(|o| o == "noncq"));
    if id[76] == 0 || id[76] == 0xffff || id[76] & 1 << 8 == 0 || !lba48(id) || broken || off { 1 } else { (id[75] as u32 & 0x1f) + 1 }
}

/// 論理セクタの大きさ (バイト) と、物理セクタの大きさ (106 と 117、118)
fn sector_size(id: &[u16; 256]) -> (u32, u32) {
    let w = id[106];
    if w & 0xc000 != 0x4000 {
        return (SECTOR as u32, SECTOR as u32);
    }
    let logical = if w & 1 << 12 != 0 { 2 * (id[117] as u32 | (id[118] as u32) << 16) } else { SECTOR as u32 };
    (logical, if w & 1 << 13 != 0 { logical << (w & 0xf) } else { logical })
}

/// IDENTIFY の 256 語から (使えないディスクなら、そのわけ)
fn parse(id: &[u16; 256]) -> Result<Ident, &'static str> {
    if id[0] & 0x8000 != 0 {
        return Err("not an ATA disk");
    }
    if id[49] & 0x300 != 0x300 {
        return Err("no LBA or DMA");
    }
    if id[128] & 4 != 0 {
        return Err("locked with a password");
    }
    let (logical, physical) = sector_size(id);
    if logical as usize != SECTOR {
        return Err("not 512-byte sectors (not yet)");
    }
    let sectors = capacity(id);
    if sectors == 0 {
        return Err("no capacity");
    }
    let model = text(id, 27..47);
    // 83..85 は、言っていること (bit 14 が 1 で 15 が 0) を見てから
    let ext = id[83] & 0xc000 == 0x4000;
    let flush = if ext && id[86] & 1 << 13 != 0 && lba48(id) { ATA_FLUSH_EXT } else { ATA_FLUSH };
    let udma = (id[53] & 4 != 0 && id[88] & 0x7f != 0).then(|| 7 - ((id[88] & 0x7f) as u8).leading_zeros() as u8);
    Ok(Ident {
        trim: id[169] & 1 != 0 && lba48(id) && !NO_TRIM.iter().any(|m| model.starts_with(m)),
        serial: text(id, 10..20),
        fw: text(id, 23..27),
        sectors,
        physical,
        lba48: lba48(id),
        wcache: id[82] & 1 << 5 != 0 && id[85] & 1 << 5 != 0,
        flush,
        depth: depth(id),
        ssd: id[217] == 1,
        udma,
        version: if id[80] == 0xffff { 0 } else { (1..15).rev().find(|b| id[80] & 1 << b != 0).unwrap_or(0) },
        model,
    })
}

/// SCSI の INQUIRY の答え (Linux の ata_scsiop_inq_std)
fn inquiry(i: &Ident) -> [u8; 96] {
    let mut q = [0u8; 96];
    q[2] = 5;
    q[3] = 2;
    q[4] = 95 - 4;
    q[7] = 2;
    let mut put = |at: usize, n: usize, s: &str| {
        q[at..at + n].fill(b' ');
        for (d, s) in q[at..at + n].iter_mut().zip(s.bytes()) {
            *d = s;
        }
    };
    put(8, 8, "ATA");
    put(16, 16, &i.model);
    // 版の 8 字の後ろの 4 字 (空なら前の 4 字)
    put(32, 4, i.fw.get(4..).filter(|s| !s.trim().is_empty()).unwrap_or(&i.fw));
    q[58..64].copy_from_slice(&[0, 0x60, 0x03, 0x20, 0x03, 0]);
    q
}

// ---- 読み書き ----

/// 終わったコマンドを出した人に答えて起こす (大きなロックを持って)。しくじりか時間切れなら、出ているものをみなやめる。終わった
/// ものがあれば true
fn service(k: usize) -> bool {
    let p = port(k);
    let out: u32 = p.q.tags().map(|t| 1 << t).sum();
    if out == 0 || p.halted {
        return false;
    }
    let is = p.r(PX_IS);
    if is != 0 {
        p.w(PX_IS, is);
    }
    // 終わったもの: タグ (PxSACT) もスロット (PxCI) も消えたもの。印を見てから中身を読む
    let gone = out & !(p.r(PX_SACT) | p.r(PX_CI));
    crate::arch::dma_rmb();
    // NCQ でないコマンド (いつもひとり) は、印が消えても、しくじりのことがある
    let single = p.queued == 0;
    let tfd = if single || is & IS_ERR != 0 { p.r(PX_TFD) } else { 0 };
    let bad = is & IS_ERR != 0 || single && gone != 0 && tfd & TFD_ERR != 0;
    let late = (0..32).any(|t| out & !gone & 1 << t != 0 && now() > p.ends[t]);
    let mut done = gone;
    // しくじったのがどれか、わかるか: 出ていたのが 1 つだけのとき。NCQ でいくつもなら、みなやめて、ひとりで出しなおして見る
    let known = single || (out & !gone).count_ones() == 1;
    if bad || late {
        p.cnt[2] = p.cnt[2].wrapping_add(1);
        // 答える前に HBA を止める: 出した人がメモリを放してから、そこへ書かれないように
        if !p.stop() {
            p.comreset(true);
        }
        // 装置のことわったものは ST を入れなおすだけ、時間切れとリンクや HBA のしくじりは COMRESET から
        p.halted = true;
        p.broken = !bad || is & IS_ERR & !(1 << 30) != 0;
        if !single {
            p.ncq_stuck = true;
            // 媒体が読めないのは、NCQ のせいではない
            if tfd >> 8 & ERR_UNC == 0 {
                p.ncq_faults = if now() > p.ncq_fault_at + NCQ_WINDOW { 1 } else { p.ncq_faults + 1 };
                p.ncq_fault_at = now();
            }
            if !known {
                let what = why(if bad { Fault::Bad(is, tfd) } else { Fault::Timeout });
                println!("ata{}.00: {} queued commands aborted ({})", p.ata, (out & !gone).count_ones(), what);
            }
            if p.ncq_faults == NCQ_FAULTS {
                println!("ata{}.00: NCQ disabled due to excessive errors", p.ata);
            }
        }
        done = out;
    }
    for t in (0..32).filter(|t| done & 1 << t != 0) {
        let ok = gone & 1 << t != 0 && !(single && bad);
        let r = match (ok, known, bad) {
            (true, ..) => Ok(()),
            (_, false, _) => Err(Fault::Aborted),
            (_, true, true) => Err(Fault::Bad(is, tfd)),
            (_, true, false) => Err(Fault::Timeout),
        };
        p.queued &= !(1 << t);
        p.cnt[1] = p.cnt[1].wrapping_add(1);
        p.q.finish(t, r);
    }
    done != 0
}

/// 割り込み (MSI か INTx: 線はほかの装置と分けあう)
fn intr(irq: u32) {
    for (n, h) in HBAS.get().iter().enumerate().filter(|(_, h)| h.irq == irq) {
        let is = r32(h.regs + IS) & h.map;
        if is == 0 {
            continue;
        }
        for (k, p) in ports().filter(|(_, p)| p.hba == n && p.regs != 0 && is & 1 << p.no != 0) {
            if !service(k) {
                // 待つ人のいない印も消す (消さないと INTx が立ったまま)。出ているコマンドのしくじりは service が見る
                let pis = p.r(PX_IS);
                if pis != 0 && p.q.tags().next().is_none() {
                    p.w(PX_IS, pis);
                }
            }
        }
        // ポートのものを消してから (AHCI 1.3.1 の 5.6.2)
        w32(h.regs + IS, is);
    }
}

/// タイマから: 割り込みが来なかったときと、時間切れのため
fn poll() {
    for k in 0..PORTS.get().len() {
        service(k);
    }
}

/// 書いてよいディスクか (block.rs の決めたもの。書くコマンドを出すところでも見る)
fn writable(p: &Port) -> bool {
    block::gendisk(p.disk).is_some_and(|g| !g.ro && g.ro_set & 1 == 0)
}

/// コマンドを 1 つ出して終わるまで待つ。span は触るセクタ (NCQ でないコマンドは、ひとりで)
fn exec(k: usize, t: &Task, segs: &[(u64, u32)], ms: u64, span: Span, sleep: bool) -> Result<(), Fault> {
    // 起動のとき (まだプロセスがない) は眠れない
    let sleep = sleep && crate::proc::try_current().is_some();
    let t0 = now();
    let reap = || service(k);
    let mut done: Option<Result<(), Fault>> = None;
    let done = &raw mut done;
    let queued = span.is_shared();
    let tag = blkq::enter(|| &mut port(k).q, span, done, sleep, reap);
    let p = port(k);
    if (p.dead || p.halted || p.broken)
        && let Err(e) = p.restart()
    {
        p.q.finish(tag, Err(e));
        return Err(e);
    }
    p.ends[tag] = now() + ms * 1_000_000;
    p.cnt[0] = p.cnt[0].wrapping_add(1);
    p.queued |= (queued as u32) << tag;
    p.issue(tag, t, segs, queued);
    let r = blkq::wait(done, sleep, reap);
    crate::smp::dev_wait(0, t0);
    if sleep {
        crate::smp::DISK_SLEPT.fetch_add(1, Ordering::Relaxed);
    }
    r
}

/// コマンドを出す。しくじれば TRIES 回まで。媒体の読めない読み書きと、ことわられたほかのコマンドは 1 回 (Linux の
/// ata_eh_worth_retry)。読み書きは、はじめは NCQ で並べて、しくじればひとりで出しなおす (どれのしくじりかが、それでわかる)
fn command(k: usize, t: &Task, segs: &[(u64, u32)], ms: u64, sleep: bool) -> Result<(), i64> {
    if (t.write || t.cmd == ATA_DSM) && !writable(port(k)) {
        return Err(-EROFS);
    }
    let mut n = 0;
    let mut span = match t.cmd {
        ATA_READ_EXT | ATA_WRITE_EXT if port(k).ncq() => Span::new(t.lba, t.count as u64, t.write),
        _ => Span::ALONE,
    };
    loop {
        let r = exec(k, t, segs, ms, span, sleep);
        if t.write {
            port(k).unflushed.wrote();
        }
        let Err(e) = r else { return Ok(()) };
        span = Span::ALONE;
        if e == Fault::Aborted {
            continue;
        }
        n += 1;
        println!("ata{}.00: command {:02x} at {} failed ({})", port(k).ata, t.cmd, t.lba, why(e));
        let last = if segs.is_empty() || t.cmd == ATA_DSM { ERR_ABRT } else { ERR_UNC };
        let give_up = matches!(e, Fault::Bad(_, tfd) if tfd >> 8 & last != 0);
        if n == TRIES || give_up || e == Fault::Dead {
            return Err(-EIO);
        }
    }
}

/// data (カーネルのメモリのかたまり。どれも 512 バイトの倍数) を sector からつづけて読み書きする
fn rw(k: usize, sector: u64, data: &[(*mut u8, usize)], write: bool, sleep: bool) -> Result<(), i64> {
    let i = get(k).and_then(|p| p.ident.as_ref()).ok_or(-ENODEV)?;
    let len: usize = data.iter().map(|d| d.1).sum();
    if data.iter().any(|d| d.1 % SECTOR != 0) || sector.checked_add((len / SECTOR) as u64).is_none_or(|e| e > i.sectors) {
        return Err(-EIO);
    }
    // 2 バイトにそろわないメモリは PRDT で渡せない: 1 ページずつ写して
    if data.iter().any(|d| d.0 as usize % 2 != 0) {
        return bounced(k, sector, data, write, sleep);
    }
    let max = if i.lba48 { MAX_BYTES } else { 256 * SECTOR };
    let mut at = sector;
    let mut segs: Vec<(u64, u32)> = Vec::with_capacity(len.div_ceil(PAGE).min(max / PAGE) + data.len().min(NSEG) + 1);
    let mut bytes = 0usize;
    let ms = match port(k).disk {
        0 => RW_MS,
        d => crate::block::timeout_ms(d) as u64,
    };
    let mut go = |segs: &mut Vec<(u64, u32)>, bytes: &mut usize| -> Result<(), i64> {
        if *bytes == 0 {
            return Ok(());
        }
        let n = *bytes / SECTOR;
        let t = match (i.lba48, write) {
            (true, w) => Task { cmd: if w { ATA_WRITE_EXT } else { ATA_READ_EXT }, lba: at, count: n as u16, device: 0x40, write: w, ..Default::default() },
            // LBA28: 上の 4 ビットは device に、256 セクタは 0
            (false, w) => Task {
                cmd: if w { ATA_WRITE } else { ATA_READ },
                lba: at & 0xff_ffff,
                count: n as u16 & 0xff,
                device: 0x40 | (at >> 24) as u8 & 0xf,
                write: w,
                ..Default::default()
            },
        };
        let r = command(k, &t, segs, ms, sleep);
        at += n as u64;
        segs.clear();
        *bytes = 0;
        r
    };
    for &(buf, n) in data {
        let (mut va, end) = (buf as usize, buf as usize + n);
        while va < end {
            let m = (PAGE - va % PAGE).min(end - va).min(max - bytes);
            let pa = v2p(va) as u64;
            let full = segs.len() == NSEG;
            match segs.last_mut() {
                // 前のものにつづいていれば 1 つに
                Some(l) if l.0 + l.1 as u64 == pa && l.1 as usize + m <= SEG_BYTES => l.1 += m as u32,
                _ if full => {
                    // もう入らない: セクタの切れ目まで戻って出す
                    let mut back = bytes % SECTOR;
                    (bytes, va) = (bytes - back, va - back);
                    while let Some(l) = segs.last_mut().filter(|_| back > 0) {
                        let c = back.min(l.1 as usize);
                        (l.1, back) = (l.1 - c as u32, back - c);
                        if l.1 == 0 {
                            segs.pop();
                        }
                    }
                    go(&mut segs, &mut bytes)?;
                    continue;
                }
                _ => segs.push((pa, m as u32)),
            }
            (bytes, va) = (bytes + m, va + m);
            if bytes == max {
                go(&mut segs, &mut bytes)?;
            }
        }
    }
    go(&mut segs, &mut bytes)
}

/// 写しのページを通して読み書きする
fn bounced(k: usize, sector: u64, data: &[(*mut u8, usize)], write: bool, sleep: bool) -> Result<(), i64> {
    let page = crate::kalloc::alloc().ok_or(-ENOMEM)?;
    let mut at = sector;
    let mut r = Ok(());
    'out: for &(buf, len) in data {
        for o in (0..len).step_by(PAGE) {
            let n = (len - o).min(PAGE);
            // SAFETY: buf は呼ぶ人の len バイト、page は自分の 1 ページ
            unsafe {
                if write {
                    core::ptr::copy_nonoverlapping(buf.add(o), page, n);
                }
                r = rw(k, at, &[(page, n)], write, sleep);
                if r.is_err() {
                    break 'out;
                }
                if !write {
                    core::ptr::copy_nonoverlapping(page, buf.add(o), n);
                }
            }
            at += (n / SECTOR) as u64;
        }
    }
    crate::kalloc::free(page);
    r
}

// ---- block.rs から (key は PORTS の番号) ----

fn read(key: usize, sector: u64, buf: &mut [u8], sleep: bool) -> Result<(), i64> {
    rw(key, sector, &[(buf.as_mut_ptr(), buf.len())], false, sleep)
}

fn write(key: usize, sector: u64, buf: &[u8], sleep: bool) -> Result<(), i64> {
    rw(key, sector, &[(buf.as_ptr() as *mut u8, buf.len())], true, sleep)
}

fn rw_pages(key: usize, sector: u64, pages: &[*mut u8], each: usize, write: bool, sleep: bool) -> Result<(), i64> {
    let v: Vec<(*mut u8, usize)> = pages.iter().map(|&p| (p, each)).collect();
    rw(key, sector, &v, write, sleep)
}

/// 書きこみのキャッシュをディスクへ。キャッシュがないか、前の flush から書いていなければ何もしない
fn flush(key: usize, sleep: bool) -> Result<(), i64> {
    let Some(cmd) = port(key).ident.as_ref().filter(|i| i.wcache).map(|i| i.flush) else { return Ok(()) };
    let issue = || command(key, &Task { cmd, device: 0x40, ..Default::default() }, &[], FLUSH_MS, sleep);
    crate::block::flush_cache(|| Ok(&mut port(key).unflushed), sleep, issue).map(|_| ())
}

/// sector から count セクタを捨てる (TRIM: Linux の ata_scsi_write_same_xlat)。1 つのコマンドは max セクタまでで、切れ目は gran
/// セクタにそろえる (nvme.rs の discard と同じ)。出したコマンドの数を返す
fn discard(key: usize, sector: u64, count: u64, max: u64, gran: u64, sleep: bool) -> Result<u64, i64> {
    let i = get(key).and_then(|p| p.ident.as_ref()).ok_or(-ENODEV)?;
    if !i.trim {
        return Err(-EOPNOTSUPP);
    }
    if sector.checked_add(count).is_none_or(|e| e > i.sectors) {
        return Err(-EINVAL);
    }
    let hw = TRIM_RANGES as u64 * TRIM_LEN;
    let (max, gran) = (if max == 0 { hw } else { max.min(hw) }, gran.max(1));
    let page = crate::kalloc::alloc().ok_or(-ENOMEM)?;
    let (mut s, end, mut cmds, mut r) = (sector, sector + count, 0, Ok(()));
    while s < end && r.is_ok() {
        let mut n = (end - s).min(max);
        if s + n < end && n > (s + n) % gran {
            n -= (s + n) % gran;
        }
        // 範囲: LBA (48 ビット) と長さ (16 ビット。0 は使わない)
        for j in 0..TRIM_RANGES as u64 {
            let len = n.saturating_sub(j * TRIM_LEN).min(TRIM_LEN);
            let v = if len == 0 { 0 } else { s + j * TRIM_LEN | len << 48 };
            // SAFETY: 自分のページの 512 バイトまで
            unsafe { write_volatile((page as *mut u64).add(j as usize), v.to_le()) };
        }
        let t = Task { cmd: ATA_DSM, feature: 1, count: 1, device: 0x40, write: true, ..Default::default() };
        r = command(key, &t, &[(v2p(page as usize) as u64, SECTOR as u32)], FLUSH_MS, sleep);
        (s, cmds) = (s + n, cmds + 1);
    }
    crate::kalloc::free(page);
    r.map(|_| cmds)
}

/// 電源を切る前と起こしなおす前に (syscall.rs の at_reboot): キャッシュを書き出し、切るなら止めて (STANDBY IMMEDIATE)、ポートを
/// 止める。ここから先は読み書きしない
fn shutdown(off: bool) {
    for k in 0..PORTS.get().len() {
        if port(k).disk == 0 || port(k).dead {
            continue;
        }
        let _ = flush(k, false);
        if off {
            let _ = command(k, &Task { cmd: ATA_STANDBYNOW, device: 0x40, ..Default::default() }, &[], RW_MS, false);
        }
        port(k).stop();
    }
}

// ---- 起こす ----

/// モジュール ahci (block.rs の init からも): SATA のコントローラをみな起こし、ディスクを数える。コントローラがなければ false
pub fn init() -> bool {
    if STARTED.swap(true, Ordering::Relaxed) {
        return !HBAS.get().is_empty();
    }
    let list: Vec<usize> = crate::pci::devs().iter().enumerate().filter(|(_, d)| d.class == 0x010601).map(|(i, _)| i).collect();
    for i in list {
        if let Err(e) = start(i) {
            println!("ahci {}: {}", crate::pci::devs()[i].name(), e);
        }
    }
    if HBAS.get().is_empty() {
        return false;
    }
    crate::timer::every(1, poll);
    crate::syscall::at_reboot(shutdown);
    crate::file::register_blkdev(block::SD_MAJOR, |mi, fl| {
        block::part_of_dev(block::SD_MAJOR, mi).map(|p| Ok(crate::file::Kind::Ops(alloc::rc::Rc::new(block::BlockFile::new(p, fl)))))
    });
    for k in 0..PORTS.get().len() {
        attach(k);
    }
    true
}

/// コントローラ i を起こして、つながっているものを見る (Linux の ahci_init_one)
fn start(i: usize) -> Result<(), &'static str> {
    let d = &crate::pci::devs()[i];
    let (name, size) = (d.name(), d.res[5].size() as usize);
    let regs = crate::pci::bar_va(i, 5, 0, size.max(PORTS_AT)).ok_or("BAR 5 not assigned")?;
    crate::pci::power_on(i);
    crate::pci::enable(i);
    w32(regs + GHC, r32(regs + GHC) | GHC_AE);
    // BIOS が起動のときに 1 度だけ書くもの: リセットで消える (Linux の ahci_save_initial_config)
    let (cap, pi, vs) = (r32(regs + CAP), r32(regs + PI), r32(regs + VS));
    let cap2 = if vs >= 0x1_0200 { r32(regs + CAP2) } else { 0 };
    let np = (cap & 0x1f) + 1;
    // PI が 0 の古いものは、CAP の数だけあるとみる (Linux と同じ)
    let map = if pi == 0 && vs < 0x1_0300 { ((1u64 << np) - 1) as u32 } else { pi };
    let count = np.max(32 - map.leading_zeros());
    let top = 32 - map.leading_zeros() as usize;
    if map == 0 || PORTS_AT + top * PORT_LEN > size {
        return Err("no ports");
    }
    if cap & CAP_S64A == 0 && crate::kalloc::npages() * PAGE > 3 << 30 {
        return Err("only 32-bit DMA, and there is memory above 4 GiB (not yet)");
    }
    // リセット (1 秒まで: AHCI 1.3.1 の 10.4.3)
    w32(regs + GHC, r32(regs + GHC) & !GHC_IE);
    w32(regs + GHC, r32(regs + GHC) | GHC_HR);
    if !wait_until(1_000, || r32(regs + GHC) & GHC_HR == 0) {
        return Err("controller reset failed");
    }
    w32(regs + GHC, GHC_AE);
    let _ = r32(regs + GHC);
    w32(regs + CAP, cap);
    if cap2 != 0 {
        w32(regs + CAP2, cap2);
    }
    w32(regs + PI, map);
    let _ = r32(regs + PI);
    crate::pci::intel_pcs(i, map);
    let speed = ["?", "1.5", "3", "6"].get((cap >> 20 & 0xf) as usize).unwrap_or(&"?");
    println!("ahci {}: AHCI vers {:04x}.{:04x}, {} command slots, {} Gbps, SATA mode", name, vs >> 16, vs & 0xffff, (cap >> 8 & 0x1f) + 1, speed);
    println!("ahci {}: {}/{} ports implemented (port mask {:#x})", name, map.count_ones(), count, map);

    // ホストの番号 (USB のストレージと同じ並び)
    let hba = HBAS.get().len();
    let first = PORTS.get().len();
    let mut new: Vec<Box<Port>> = Vec::new();
    for no in 0..count {
        let there = map & 1 << no != 0;
        let used = |h: u32| crate::usbstor::stors().any(|s| s.host == h) || ports().any(|(_, p)| p.host == h) || new.iter().any(|p| p.host == h);
        let host = (0..).find(|&h| !used(h)).unwrap_or(0);
        let (list, tables) = match there {
            true => (crate::kalloc::alloc().ok_or("no memory")?, alloc::vec![crate::kalloc::alloc().ok_or("no memory")?]),
            false => (core::ptr::null_mut(), Vec::new()),
        };
        new.push(Box::new(Port {
            regs: if there { regs + PORTS_AT + no as usize * PORT_LEN } else { 0 },
            hba,
            no,
            ata: (first + no as usize) as u32 + 1,
            host,
            list,
            tables,
            ident: None,
            inquiry: [0; 96],
            disk: 0,
            q: BlkQ::new(1),
            ends: [0; 32],
            queued: 0,
            ncq_faults: 0,
            ncq_fault_at: 0,
            ncq_stuck: false,
            halted: false,
            broken: false,
            dead: false,
            unflushed: Unflushed::new(),
            cnt: [0; 3],
        }));
    }
    HBAS.get().push(Hba { regs, pci: i, irq: 0, map, cap, cap2, vs });
    crate::pci::bind(i, "ahci");

    // どのポートも止めて、COMRESET をいっしょに (1 つずつだと、空のポートの数だけ待つ)
    for p in new.iter_mut().filter(|p| p.regs != 0) {
        p.w(PX_IE, 0);
        if !p.stop() || !p.place() {
            println!("ata{}: did not stop (CMD {:#x})", p.ata, p.r(PX_CMD));
            p.dead = true;
            continue;
        }
        p.comreset(true);
    }
    delay_ms(2);
    for p in new.iter().filter(|p| p.regs != 0 && !p.dead) {
        p.comreset(false);
    }
    // 何かいれば、すぐに見える (Linux の sata_deb_timing_normal は 100 ms)。ゆっくり回しはじめる HBA (SSS) は長めに
    let end = now() + if cap & CAP_SSS != 0 { 500 } else { 100 } * 1_000_000;
    while now() < end && new.iter().any(|p| p.regs != 0 && !p.dead && p.det() != 3) {
        core::hint::spin_loop();
    }
    for p in new.iter_mut().filter(|p| p.regs != 0 && !p.dead) {
        probe(p);
    }

    // 割り込み: MSI か INTx。印をみな消してから入れる
    let irq = crate::pci::msi(i).or_else(|| crate::pci::intx(i)).unwrap_or(0);
    for p in new.iter().filter(|p| p.regs != 0) {
        p.w(PX_IS, p.r(PX_IS));
        p.w(PX_IE, if p.ident.is_some() { IE_DONE | IS_ERR } else { 0 });
    }
    w32(regs + IS, r32(regs + IS));
    for p in new {
        PORTS.get().push(Box::into_raw(p));
    }
    HBAS.get()[hba].irq = irq;
    if irq != 0 {
        crate::irqact::request(irq, intr);
        w32(regs + GHC, r32(regs + GHC) | GHC_IE);
    }
    Ok(())
}

/// ポートにつながっているものを見る (Linux の ata_eh_revalidate_and_attach と ata_dev_configure)
fn probe(p: &mut Port) {
    if p.det() == 0 {
        println!("ata{}: SATA link down (SStatus {:X} SControl {:X})", p.ata, p.r(PX_SSTS), p.r(PX_SCTL));
        return;
    }
    // HDD は回りだすまで答えない (Linux の ata_wait_after_reset: 35 秒まで)
    if !p.up(35_000) {
        println!("ata{}: link is slow to respond, giving up (SStatus {:X})", p.ata, p.r(PX_SSTS));
        return;
    }
    let speed = ["?", "1.5", "3.0", "6.0"].get((p.r(PX_SSTS) >> 4 & 0xf) as usize).copied().unwrap_or("?");
    println!("ata{}: SATA link up {} Gbps (SStatus {:X} SControl {:X})", p.ata, speed, p.r(PX_SSTS), p.r(PX_SCTL));
    let sig = p.r(PX_SIG);
    if sig != SIG_ATA {
        println!("ata{}: not a disk (signature {:#x})", p.ata, sig);
        return;
    }
    let mut id = p.identify();
    if let Err(e) = id {
        // 1 度だけ出しなおす (起きたばかりの装置)
        println!("ata{}.00: IDENTIFY failed ({})", p.ata, why(e));
        if p.recover(e).is_err() {
            return;
        }
        id = p.identify();
    }
    let mut i = match id.map_err(why).and_then(|id| parse(&id).map_err(String::from)) {
        Ok(i) => i,
        Err(e) => {
            println!("ata{}.00: not used: {}", p.ata, e);
            return;
        }
    };
    const UDMA: [&str; 7] = ["16", "25", "33", "44", "66", "100", "133"];
    let mode = i.udma.map_or("PIO".into(), |u| format!("UDMA/{}", UDMA[u as usize]));
    println!("ata{}.00: ATA-{}: {}, {}, max {}", p.ata, i.version, i.model, i.fw, mode);
    // HBA の側: NCQ (CAP) とスロットの数。Linux が NCQ を使わない組も (VT8251、Marvell の 6121 と 6145、ATI の SB と Samsung の SSD)。
    // 表のページは、並べる数だけ (足りなければ、とれたぶん)
    let cap = HBAS.get()[p.hba].cap;
    let d = &crate::pci::devs()[HBAS.get()[p.hba].pci];
    let ati = d.vendor == 0x1002 && (["Samsung SSD 860", "Samsung SSD 870"].iter().any(|m| i.model.starts_with(m)) || i.model.starts_with("SAMSUNG") && i.model.contains("MZ7LH"));
    if cap & CAP_SNCQ == 0 || ati || matches!((d.vendor, d.device), (0x1106, 0x3349 | 0x6287) | (0x11ab, 0x6145 | 0x6121)) {
        i.depth = 1;
    }
    i.depth = i.depth.min((cap >> 8 & 0x1f) + 1);
    while p.tables.len() < i.depth as usize
        && let Some(t) = crate::kalloc::alloc()
    {
        p.tables.push(t);
    }
    i.depth = i.depth.min(p.tables.len() as u32);
    p.q = BlkQ::new(i.depth as usize);
    let ncq = if i.depth > 1 { format!(", NCQ (depth {})", i.depth) } else { String::new() };
    println!("ata{}.00: {} sectors{}{}{}", p.ata, i.sectors, if i.lba48 { ", LBA48" } else { "" }, ncq, if i.trim { ", TRIM" } else { "" });
    p.inquiry = inquiry(&i);
    p.ident = Some(i);
    p.set_xfer();
    if p.broken {
        // 次に使うときに COMRESET から
        println!("ata{}: needs a reset", p.ata);
    }
}

/// 見つけたディスクを sdX に
fn attach(k: usize) {
    let Some(i) = port(k).ident.as_ref() else { return };
    let index = block::next_sd();
    let name = crate::usbstor::sd_name(index);
    // queue/ に見せるもの (Linux の libata と sd: 1 つの要求は 65535 セクタまで、タグは NCQ の深さ)
    let hw = crate::blkqueue::Hw {
        rotational: !i.ssd,
        add_random: !i.ssd,
        wc: i.wcache,
        fua: false,
        max_hw_sectors: if i.lba48 { 0xffff } else { 256 },
        logical: SECTOR as u32,
        physical: i.physical,
        io_min: i.physical,
        io_opt: 0,
        discard_gran: if i.trim { i.physical } else { 0 },
        discard_max: if i.trim { (TRIM_RANGES as u64 * TRIM_LEN) as u32 } else { 0 },
        wzeroes_unmap: 0,
        depth: i.depth,
        timeout_ms: Some(RW_MS as u32),
    };
    let g = Gendisk {
        name: name.clone(),
        major: block::SD_MAJOR,
        first_minor: index * 16,
        ro: false,
        parts: Vec::new(),
        key: k,
        read,
        write,
        pages: rw_pages,
        flush,
        discard: if i.trim { Some(discard) } else { None },
        ro_set: 0,
        wce: i.wcache,
        io: Vec::new(),
        hw,
        seq: 0,
        uuids: Vec::new(),
        kinds: Vec::new(),
        dead: false,
        lost: false,
        opens: 0,
        release: |_| {},
    };
    let disk = block::add_disk(g, i.sectors);
    port(k).disk = disk;
    println!("sd {}:0:0:0: [{}] {} 512-byte logical blocks, write cache {}", port(k).host, name, i.sectors, if i.wcache { "enabled" } else { "disabled" });
}
