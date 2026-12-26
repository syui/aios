// NVMe (Linux の drivers/nvme/host/pci.c と core.c): PCI の class 01:08:02 の装置。いまの UEFI の機械のディスクはたいてい
// これ (QEMU は -device nvme)。装置ごとに、はじめの使える namespace だけを見る (nvme0n1、nvme1n1 …。k は装置の番号で、NVME の
// 中の位置):
//
//   起こす     CC.EN を 0 にして止まるのを待ち、admin のキュー (32) を置いて EN を 1 に (CAP.TO まで待つ)。Identify の
//              controller (MDTS、VWC) と、使える namespace の並び (CNS 2) のはじめのもの (NSZE と LBA の大きさ)、
//              Set Features の Number of Queues (1 つ)、I/O の完了キューと出すキュー (64。CAP.MQES まで) を作る
//   読み書き   要求はキューの深さ - 1 まで並べて出す (blkq.rs の札。コマンドの番号は札と、使いまわした回数)。中身はカーネルのメモリのまま、ページごとに PRP で渡す
//              (2 ページをこえれば PRP の表: 1 ページの表で 512 ページまで。MDTS をこえるものと、ページの途中で切れる
//              ものは分けて出す。4 バイトにそろわないメモリは 1 ページの写しを通す)。完了は完了キューの phase の印で
//              見る。待つのは virtio_blk.rs と同じ 2 通り (回るか、眠って割り込みかタイマに起こしてもらう)
//   しくじり   DNR (やりなおすな) の印のないしくじりは 5 回まで出しなおす (Linux の nvme_max_retries)。30 秒答えが来ないか、
//              controller がこわれた印 (CSTS.CFS) を立てたら、止めて起こしなおし、出ていたコマンドを出しなおす (watch:
//              Linux の nvme_timeout と nvme_reset_work)。それでもだめなら bus master を切り、みな EIO に
//   終わり     電源を切る前と起こしなおす前に CC.SHN で知らせて、終わるのを待つ (Linux の nvme_disable_ctrl)
//   割り込み   MSI-X があれば 0 番の口を admin のキュー、1 番を I/O のキューに (Linux の nvme0q0 と nvme0q1。admin の
//              ものは I/O の handler へまわす)。なければ INTx (ほかの装置と線を分けあう。起こすあいだは INTMS で止める)
//   セクタ     block.rs は 512 バイトのセクタで話す。namespace の LBA が 4096 バイトなら、そのそろったものだけ
//
//   キャッシュ 書き込みのキャッシュ (VWC) があれば、flush で Flush のコマンドを出す (Linux の REQ_PREFLUSH:
//              ジャーナルの順 (jbd2.rs) と fsync のおわり (extfs.rs))
//   捨てる     ONCS が Dataset Management を言えば deallocate (範囲は 1 つ。上限は DMRSL、なければ 32 ビットの LBA 数)、
//              Write Zeroes を言えば BLKZEROOUT で Write Zeroes (上限は WZSL、なければ MDTS。どちらも 65536 LBA まで)。
//              捨てるかたまり (discard_granularity) は NPDG と NPDA (NVM の Identify の NPDGL と NPDAL)。Linux の
//              nvme_id_table の quirk (DISABLE_WRITE_ZEROES と DEALLOCATE_ZEROES) も同じ表で
//   atomic     ちぎれずに書ける大きさは NSFEAT の ATOMICS と NAWUPF (と NABSPF)、なければ 1 LBA。RWF_ATOMIC は 1 つの
//              Write のコマンドで (write_atomic: 分けなければならないものは書かない)
//
// まだ: MSI (MSI-X でないもの)、CPU ごとのキュー、FUA、2 つめの namespace、/dev/nvme0 (管理の口)
use alloc::vec::Vec;
use crate::blkq::{self, BlkQ, Span};
use crate::cell::Bkl;
use crate::memlayout::v2p;
use crate::mmio::{r32, r64, w32, w64};
use core::ptr::{read_volatile, write_volatile};

const EIO: i64 = 5;
const EROFS: i64 = 30;
const PAGE: usize = crate::memlayout::PGSIZE;
/// block.rs のセクタ
const SECTOR: usize = 512;

// レジスタ (NVMe 1.4 の 3.1)
const CAP: usize = 0x00;
const VS: usize = 0x08;
const INTMS: usize = 0x0c;
const INTMC: usize = 0x10;
const CC: usize = 0x14;
const CSTS: usize = 0x1c;
const AQA: usize = 0x24;
const ASQ: usize = 0x28;
const ACQ: usize = 0x30;
const DOORBELL: usize = 0x1000;

const CC_EN: u32 = 1;
/// 電源を切ると知らせる (Normal shutdown notification) と、その様子 (CSTS.SHST: 終わった)
const CC_SHN: u32 = 3 << 14;
const CC_SHN_NORMAL: u32 = 1 << 14;
const CSTS_SHST: u32 = 3 << 2;
const CSTS_SHST_DONE: u32 = 2 << 2;
/// 出すキューの 1 つは 64 バイト (2^6)、完了キューの 1 つは 16 バイト (2^4)
const CC_IOSQES: u32 = 6 << 16;
const CC_IOCQES: u32 = 4 << 20;
const CSTS_RDY: u32 = 1;
const CSTS_CFS: u32 = 2;

// admin のコマンド
const ADM_CREATE_SQ: u8 = 0x01;
const ADM_CREATE_CQ: u8 = 0x05;
const ADM_IDENTIFY: u8 = 0x06;
const ADM_SET_FEATURES: u8 = 0x09;
const FEAT_NUM_QUEUES: u32 = 0x07;
// NVM のコマンド
const IO_FLUSH: u8 = 0x00;
const IO_WRITE: u8 = 0x01;
const IO_READ: u8 = 0x02;
const IO_WRITE_ZEROES: u8 = 0x08;
const IO_DSM: u8 = 0x09;
/// Dataset Management の deallocate (cdw11 の AD)
const DSM_AD: u32 = 1 << 2;
/// Identify の ONCS: Dataset Management と Write Zeroes がある
const ONCS_DSM: u16 = 1 << 2;
const ONCS_WRITE_ZEROES: u16 = 1 << 3;
/// Linux の NVME_DSM_MAX_RANGES (DMRL のない装置の範囲の数の上限)
const DSM_MAX_RANGES: u32 = 256;
/// Identify Namespace の NSFEAT: NAWUN、NAWUPF、NACWU が namespace のもの
const NS_FEAT_ATOMICS: u8 = 1 << 1;
const EINVAL: i64 = 22;
const EOPNOTSUPP: i64 = 95;

// 装置ごとのくせ (Linux の nvme_id_table の NVME_QUIRK_*)
/// 名前の ID がでたらめ (BOGUS_NID)
const Q_BOGUS_NID: u8 = 1;
/// 0 にするのは deallocate で (DEALLOCATE_ZEROES: deallocate したところは 0 と読める)
const Q_DEALLOCATE_ZEROES: u8 = 2;
/// Write Zeroes を使わない (DISABLE_WRITE_ZEROES: おそいか、こわれている)
const Q_NO_WRITE_ZEROES: u8 = 4;
/// (PCI の vendor, device, くせ): Linux 7.4-rc7 の nvme_id_table のうち、aios が見るくせのあるもの
const QUIRKS: [(u16, u16, u8); 22] = [
    (0x1b36, 0x0010, Q_BOGUS_NID), // QEMU
    (0x8086, 0x0953, Q_DEALLOCATE_ZEROES), // Intel 750/P3500/P3600/P3700
    (0x8086, 0x0a53, Q_DEALLOCATE_ZEROES), // Intel P3520
    (0x8086, 0xf1a5, Q_NO_WRITE_ZEROES), // Intel 600P/P3100
    (0x8086, 0x5845, Q_NO_WRITE_ZEROES), // QEMU (古い Intel の番号)
    (0x144d, 0xa822, Q_NO_WRITE_ZEROES), // Samsung PM1725a
    (0x1987, 0x5019, Q_NO_WRITE_ZEROES), // Phison E19
    (0x1987, 0x5021, Q_NO_WRITE_ZEROES), // Phison E21
    (0x1c5c, 0x1504, Q_NO_WRITE_ZEROES), // SK Hynix PC400
    (0x1c5c, 0x1d59, Q_NO_WRITE_ZEROES), // SK Hynix BC901
    (0x15b7, 0x2001, Q_NO_WRITE_ZEROES), // Sandisk Skyhawk
    (0x1d97, 0x2263, Q_NO_WRITE_ZEROES), // SPCC / Lexar NM610
    (0x144d, 0xa80b, Q_NO_WRITE_ZEROES), // Samsung PM9B1 256G と 512G
    (0x144d, 0xa809, Q_NO_WRITE_ZEROES), // Samsung MZALQ256HBJD 256G
    (0x1cc4, 0x6303, Q_NO_WRITE_ZEROES), // UMIS RPJTJ512MGE1QDY 512G
    (0x1cc4, 0x6302, Q_NO_WRITE_ZEROES), // UMIS RPJTJ256MGE1QDY 256G
    (0x2646, 0x5018, Q_NO_WRITE_ZEROES), // KINGSTON OM8SFP4xxxxP OS21012
    (0x2646, 0x5016, Q_NO_WRITE_ZEROES), // KINGSTON OM3PGP4xxxxP OS21011
    (0x2646, 0x501a, Q_NO_WRITE_ZEROES), // KINGSTON OM8PGP4xxxxP OS21005
    (0x2646, 0x501b, Q_NO_WRITE_ZEROES), // KINGSTON OM8PGP4xxxxQ OS21005
    (0x2646, 0x501e, Q_NO_WRITE_ZEROES), // KINGSTON OM3PGP4xxxxQ OS21011
    (0x2646, 0x502f, Q_NO_WRITE_ZEROES), // KINGSTON OM3SGP4xxxxK
];

const ADMIN_DEPTH: u16 = 32;
const IO_DEPTH: u16 = 64;
/// コマンドの番号のうち、札のぶん (IO_DEPTH まで)。上のビットは、その札を使いまわした回数 (Linux の nvme_cid)
const TAG: u16 = IO_DEPTH - 1;
/// PRP の表 (1 ページ) に入るページの数
const PRP_PER_PAGE: usize = PAGE / 8;
/// 答えを待つ長さ (Linux の nvme_core.io_timeout と admin_timeout: 30 秒と 60 秒。起こしなおすときの admin は短く)
const IO_TIMEOUT: u64 = 30_000_000_000;
const ADMIN_MS: u64 = 5000;
/// 出しなおす回数 (Linux の nvme_max_retries)
const RETRIES: u8 = 5;
/// 状態の「やりなおすな」の印 (phase の印をのぞいた 15 ビットの上)
const ST_DNR: u16 = 1 << 14;
/// 起こしなおせなかったときの答え (Linux の NVME_SC_HOST_ABORTED_CMD と DNR)
const ST_DEAD: u16 = 0x371 | ST_DNR;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Cmd {
    /// opcode (0..7)、コマンドの番号 (16..31)
    cdw0: u32,
    nsid: u32,
    cdw2: u32,
    cdw3: u32,
    mptr: u64,
    prp1: u64,
    prp2: u64,
    cdw10: u32,
    cdw11: u32,
    cdw12: u32,
    cdw13: u32,
    cdw14: u32,
    cdw15: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Cqe {
    dw0: u32,
    dw1: u32,
    sqhd: u16,
    sqid: u16,
    cid: u16,
    /// phase の印 (0 ビット) と状態 (1..15)
    status: u16,
}

/// 出すキューと、それに対の完了キュー
struct Queue {
    sq: *mut Cmd,
    cq: *mut Cqe,
    depth: u16,
    tail: u16,
    head: u16,
    phase: bool,
    sq_db: usize,
    cq_db: usize,
    /// 次のコマンドの番号 (admin のキュー。I/O のキューは札から)
    cid: u16,
}

impl Queue {
    /// qid のキュー (depth こ)。出すキューは depth × 64 バイト、完了キューは depth × 16 バイトで、どちらも 1 ページに
    fn new(regs: usize, qid: usize, depth: u16, dstrd: u32) -> Option<Queue> {
        let (sq, cq) = (crate::kalloc::alloc()?, crate::kalloc::alloc()?);
        let stride = 4usize << dstrd;
        Some(Queue {
            sq: sq as *mut Cmd,
            cq: cq as *mut Cqe,
            depth,
            tail: 0,
            head: 0,
            phase: true,
            sq_db: regs + DOORBELL + 2 * qid * stride,
            cq_db: regs + DOORBELL + (2 * qid + 1) * stride,
            cid: 0,
        })
    }

    /// はじめの形に (controller を止めたあとで)
    fn rewind(&mut self) {
        (self.tail, self.head, self.phase) = (0, 0, true);
        // SAFETY: どちらも 1 ページで、止まった controller はもう触らない
        unsafe {
            core::ptr::write_bytes(self.sq as *mut u8, 0, PAGE);
            core::ptr::write_bytes(self.cq as *mut u8, 0, PAGE);
        }
    }

    fn sq_pa(&self) -> u64 {
        v2p(self.sq as usize) as u64
    }

    fn cq_pa(&self) -> u64 {
        v2p(self.cq as usize) as u64
    }

    /// コマンドを出す (番号をつけて、tail のドアベルを鳴らす)。番号を返す
    fn submit(&mut self, c: Cmd) -> u16 {
        let cid = self.cid;
        self.cid = self.cid.wrapping_add(1);
        self.submit_as(cid, c);
        cid
    }

    /// コマンドを番号 cid で出す (出ている数が depth より小さいこと)
    fn submit_as(&mut self, cid: u16, mut c: Cmd) {
        c.cdw0 = c.cdw0 & 0xffff | (cid as u32) << 16;
        unsafe { write_volatile(self.sq.add(self.tail as usize), c) };
        self.tail = (self.tail + 1) % self.depth;
        // キューに書いたものを装置が見る前に (Linux の writel の wmb)
        crate::arch::wmb();
        w32(self.sq_db, self.tail as u32);
    }

    /// 終わったものがあれば受けとる (head のドアベルを鳴らす): (番号, 状態 (0 はうまくいった))
    fn reap(&mut self) -> Option<(u16, u16)> {
        let e = unsafe { read_volatile(self.cq.add(self.head as usize)) };
        if (e.status & 1 != 0) != self.phase {
            return None;
        }
        // 印を見てから中身を読む
        crate::arch::dma_rmb();
        let e = unsafe { read_volatile(self.cq.add(self.head as usize)) };
        self.head += 1;
        if self.head == self.depth {
            self.head = 0;
            self.phase = !self.phase;
        }
        w32(self.cq_db, self.head as u32);
        Some((e.cid, e.status >> 1))
    }
}

/// Identify で読んだもの (/sys の nvme0 と nvme0n1: Linux の nvme_ctrl、nvme_subsystem、nvme_ns_head)
pub struct Ident {
    /// PCI の装置の番号 (pci::devs)
    pub pci: usize,
    pub vid: u16,
    pub sn: [u8; 20],
    pub mn: [u8; 40],
    pub fr: [u8; 8],
    /// SUBNQN (なければ Linux の nvme_init_subnqn と同じく作る)
    pub subnqn: alloc::string::String,
    pub cntlid: u16,
    pub cntrltype: u8,
    pub dctype: u8,
    /// Linux の NVME_QUIRK_BOGUS_NID (QEMU の 1b36:0010: 名前の ID を信じない)
    pub bogus_nid: bool,
    pub nsid: u32,
    /// NUSE (LBA の数。起こしたときのもの)
    pub nuse: u64,
    /// 名前の ID (Linux の nvme_ns_ids: Identify の記述子の並びと namespace の EUI64、NGUID)
    pub uuid: [u8; 16],
    pub nguid: [u8; 16],
    pub eui64: [u8; 8],
    /// I/O のキューの深さ - 1 (Linux の sqsize)
    pub sqsize: u16,
    /// 書き込みのキャッシュがある (Identify の VWC)
    pub vwc: bool,
    /// Linux のタグの数 (blk-mq の queue_depth: min(CAP.MQES + 1, io_queue_depth の 1024) - 1。aios のキューは IO_DEPTH)
    pub tags: u32,
    /// SGL で中身を渡せる (Identify の SGLS の 1:0。Linux の nvme_ctrl_sgl_supported: なければ virt_boundary はページ)
    pub sgl: bool,
    /// Identify の ONCS (使えるコマンド: Dataset Management、Write Zeroes など)
    pub oncs: u16,
}

/// コマンドのしくじりの数 (Linux の ns->errors と ctrl->errors: /sys の diag/command_error_count。書きかえられる)。はじめの装置のものだけ
pub static IO_ERRORS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
pub static ADMIN_ERRORS: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// 札ごとの、いまの番号、1 ページ (PRP の表か、Dataset Management の範囲)、出したコマンドと時刻、出しなおした回数
struct Slot {
    cid: u16,
    page: *mut u64,
    cmd: Cmd,
    at: u64,
    tries: u8,
}

/// controller の様子 (watch がすすめる。u64 は、そこまで待つ時刻)
#[derive(Clone, Copy, PartialEq)]
enum State {
    Live,
    /// CC.EN を 0 にして、止まるのを待っている
    Stopping(u64),
    /// CC.EN を 1 にして、用意ができるのを待っている
    Starting(u64),
    /// I/O のキューを作る admin のコマンドの、k 番目 (番号 cid) の答えを待っている
    Queues(u8, u16, u64),
    /// 起こしなおせなかった: もう使わない
    Dead,
}

struct Nvme {
    /// 番号 (nvmeN)
    k: usize,
    ident: Ident,
    regs: usize,
    aq: Queue,
    io: Queue,
    /// I/O の完了キューの割り込みの口 (cdw11)
    cq11: u32,
    state: State,
    /// 次に様子を見る時刻
    look: u64,
    nsid: u32,
    /// namespace の 512 バイトのセクタの数
    sectors: u64,
    /// LBA の大きさ (2^lba_shift バイト: 9 か 12)
    lba_shift: u32,
    /// 1 つのコマンドのページの数の上限 (MDTS と PRP の表 1 ページ)
    max_pages: usize,
    /// 出ているコマンド (答えは、完了の状態: 0 ならうまくいった) と、札ごとのもの
    bq: BlkQ<u16>,
    slots: Vec<Slot>,
    /// 捨てる 1 つのコマンドの上限 (セクタ。0 は捨てられない: Linux の max_hw_discard_sectors)、捨てるかたまり (バイト:
    /// discard_granularity)、範囲の数の上限 (max_discard_segments)
    discard_max: u32,
    discard_gran: u32,
    discard_segs: u32,
    /// 0 にする 1 つのコマンドの上限 (セクタ。0 はできない: Linux の max_write_zeroes_sectors)。dealloc_zeroes なら
    /// Write Zeroes でなく deallocate で 0 にする。deac は Write Zeroes の DEAC で 0 にしたところを放してよい装置 (DLFEAT:
    /// Linux の NVME_NS_DEAC。aios の BLKZEROOUT は放さない)
    zeroes_max: u32,
    dealloc_zeroes: bool,
    deac: bool,
    /// 物理ブロック、io_min、io_opt (バイト: Linux の nvme_update_disk_info。物理ブロックは atomic write の大きさまで)
    physical: u32,
    io_min: u32,
    io_opt: u32,
    /// ちぎれずに書ける大きさ (Linux の nvme_configure_atomic_write の atomic_write_hw_*。NABO があれば None)
    atomic: Option<crate::block::AtomicHw>,
    /// まだキャッシュから出していない書きがあるか
    unflushed: crate::block::Unflushed,
    irq: Option<u32>,
    /// 書いてよいか (block.rs の aios.disks: root のあるディスクか、みなに書いてよいとき)。書くコマンドを出すところで見る
    writable: bool,
}

static NVME: Bkl<Vec<Nvme>> = Bkl::new(Vec::new());

pub fn set_writable(k: usize, on: bool) {
    disk(k).writable = on;
}

/// 待つ (CAP.TO は 500 ms ごと)。cond が true になれば true
fn wait_until(ms: u64, cond: impl Fn() -> bool) -> bool {
    let end = crate::timer::uptime_ns() + ms * 1_000_000;
    while !cond() {
        if crate::timer::uptime_ns() > end {
            return false;
        }
        core::hint::spin_loop();
    }
    true
}

/// admin のコマンドを出して、終わるまで回って待つ (起こすときだけ)。状態を返す
fn admin(q: &mut Queue, c: Cmd) -> Result<(), u16> {
    let cid = q.submit(c);
    let end = crate::timer::uptime_ns() + 5_000_000_000;
    loop {
        if let Some((id, st)) = q.reap() {
            if id == cid {
                if st != 0 && count() == 0 {
                    ADMIN_ERRORS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                }
                return if st == 0 { Ok(()) } else { Err(st) };
            }
        }
        if crate::timer::uptime_ns() > end {
            return Err(0xffff);
        }
        core::hint::spin_loop();
    }
}

/// 見つけたものをみな使えるようにする (block.rs の init から)。使えるものがあれば true
pub fn init() -> bool {
    let found: Vec<usize> = crate::pci::devs().iter().enumerate().filter(|(_, d)| d.class == 0x010802).map(|(i, _)| i).collect();
    for i in found {
        if bring_up(i) && count() == 1 {
            crate::timer::every(1, poll);
            crate::syscall::at_reboot(shutdown);
        }
    }
    count() > 0
}

/// 使えるものの数
pub fn count() -> usize {
    NVME.get().len()
}

/// PCI の装置 i を使えるようにしたら true
fn bring_up(i: usize) -> bool {
    let Some(regs) = crate::pci::bar_va(i, 0, 0, 0x2000) else {
        println!("nvme: BAR 0 not assigned");
        return false;
    };
    crate::pci::enable(i);
    // MSI-X (Linux の nvme_setup_irqs)。なければ INTx で、起こすあいだは止める (admin の完了でも INTx が立つ。MSI-X の
    // ときは INTMS と INTMC にさわらない: NVMe 1.4 の 3.1.3)
    let msix = crate::pci::msix(i, 2);
    if msix.is_none() {
        w32(regs + INTMS, 1);
    }
    let (irq, iv) = match &msix {
        Some(v) => (Some(v[1]), 1),
        None => (crate::pci::intx(i), 0),
    };
    // 装置のくせ (Linux の nvme_id_table。QEMU の NVMe は名前の ID がでたらめ: NVME_QUIRK_BOGUS_NID)
    let quirks = crate::pci::devs().get(i).map_or(0, |d| QUIRKS.iter().filter(|q| (q.0, q.1) == (d.vendor, d.device)).fold(0, |a, q| a | q.2));
    match start(regs, irq, iv, i, quirks) {
        Some(n) => {
            println!(
                "nvme{}: {} MiB, {}-byte blocks, {} KiB a command, version {:x}",
                count(),
                n.sectors * SECTOR as u64 >> 20,
                1u32 << n.lba_shift,
                n.max_pages * PAGE / 1024,
                r32(regs + VS)
            );
            let irq = n.irq;
            NVME.get().push(n);
            crate::pci::bind(i, "nvme");
            if let Some(v) = &msix {
                crate::irqact::alias(v[0], v[1]);
            }
            if let Some(irq) = irq {
                crate::irqact::request(irq, intr);
                if msix.is_none() {
                    w32(regs + INTMC, 1);
                }
            }
            true
        }
        None => false,
    }
}

/// CAP.TO (止まる・用意ができるまでの長さ: 500 ms ごと)
fn ready_ms(regs: usize) -> u64 {
    ((r64(regs + CAP) >> 24) & 0xff).max(1) * 500
}

/// admin のキューを置いて、CC.EN を 1 に
fn go(regs: usize, aq: &Queue) {
    let n = aq.depth as u32 - 1;
    w32(regs + AQA, n << 16 | n);
    w64(regs + ASQ, aq.sq_pa());
    w64(regs + ACQ, aq.cq_pa());
    w32(regs + CC, CC_EN | CC_IOSQES | CC_IOCQES);
}

/// I/O のキューを 1 つ作る admin のコマンド (Linux の nvme_set_queue_count と adapter_alloc_cq / sq)。順に
fn queue_cmd(k: u8, io: &Queue, cq11: u32) -> Option<Cmd> {
    let size = (io.depth as u32 - 1) << 16 | 1;
    Some(match k {
        0 => Cmd { cdw0: ADM_SET_FEATURES as u32, cdw10: FEAT_NUM_QUEUES, cdw11: 0, ..Default::default() },
        1 => Cmd { cdw0: ADM_CREATE_CQ as u32, prp1: io.cq_pa(), cdw10: size, cdw11: cq11, ..Default::default() },
        2 => Cmd { cdw0: ADM_CREATE_SQ as u32, prp1: io.sq_pa(), cdw10: size, cdw11: 1 << 16 | 1, ..Default::default() },
        _ => return None,
    })
}

/// 装置を起こし (Linux の nvme_pci_configure_admin_queue と nvme_init_ctrl_finish、nvme_create_io_queues)、namespace を見る
/// irq があれば I/O の完了キューに割り込みを入れる (iv は MSI-X の口の番号)
fn start(regs: usize, irq: Option<u32>, iv: u32, pci: usize, quirks: u8) -> Option<Nvme> {
    let bogus_nid = quirks & Q_BOGUS_NID != 0;
    let cap = r64(regs + CAP);
    let mqes = (cap & 0xffff) as u16;
    let to_ms = ready_ms(regs);
    let dstrd = ((cap >> 32) & 0xf) as u32;
    let mpsmin = (cap >> 48) & 0xf;
    if mpsmin != 0 || (cap >> 37) & 1 == 0 {
        println!("nvme: needs 4 KiB pages and the NVM command set (CAP {:#x})", cap);
        return None;
    }
    // 止める
    if r32(regs + CC) & CC_EN != 0 {
        w32(regs + CC, r32(regs + CC) & !CC_EN);
    }
    if !wait_until(to_ms, || r32(regs + CSTS) & CSTS_RDY == 0) {
        println!("nvme: did not stop");
        return None;
    }
    let ad = ADMIN_DEPTH.min(mqes + 1);
    let mut aq = Queue::new(regs, 0, ad, dstrd)?;
    go(regs, &aq);
    if !wait_until(to_ms, || r32(regs + CSTS) & (CSTS_RDY | CSTS_CFS) != 0) || r32(regs + CSTS) & CSTS_CFS != 0 {
        println!("nvme: did not become ready (CSTS {:#x})", r32(regs + CSTS));
        return None;
    }
    let buf = crate::kalloc::alloc()?;
    let id = |aq: &mut Queue, nsid: u32, cns: u32| {
        unsafe { core::ptr::write_bytes(buf, 0, PAGE) };
        admin(aq, Cmd { cdw0: ADM_IDENTIFY as u32, nsid, prp1: v2p(buf as usize) as u64, cdw10: cns, ..Default::default() }).ok()
    };
    let page = |o: usize| unsafe { *buf.add(o) };
    let le32 = |o: usize| u32::from_le_bytes([page(o), page(o + 1), page(o + 2), page(o + 3)]);
    let le16 = |o: usize| u16::from_le_bytes([page(o), page(o + 1)]);
    let vs = r32(regs + VS);
    // controller: MDTS (77: 2^n の最小のページ。0 は上限なし) と /sys に見せるもの
    id(&mut aq, 0, 1)?;
    let mdts = page(77);
    let sn: [u8; 20] = core::array::from_fn(|k| page(4 + k));
    let mn: [u8; 40] = core::array::from_fn(|k| page(24 + k));
    let fr: [u8; 8] = core::array::from_fn(|k| page(64 + k));
    let nqn: alloc::vec::Vec<u8> = (768..1024).map(page).take_while(|&c| c != 0).collect();
    let subnqn = if !nqn.is_empty() && nqn.len() < 256 {
        alloc::string::String::from_utf8_lossy(&nqn).into()
    } else {
        // Linux の nvme_init_subnqn の作りもの (sn と mn はそのまま。NUL で切れる)
        let mut s = alloc::format!("nqn.2014.08.org.nvmexpress:{:04x}{:04x}", le16(0), le16(2)).into_bytes();
        s.extend(sn.iter().chain(mn.iter()).take_while(|&&c| c != 0));
        alloc::string::String::from_utf8_lossy(&s).into()
    };
    let mut ident = Ident {
        pci,
        vid: le16(0),
        sn,
        mn,
        fr,
        subnqn,
        cntlid: le16(78),
        cntrltype: page(111),
        dctype: page(1806),
        bogus_nid,
        nsid: 0,
        nuse: 0,
        uuid: [0; 16],
        nguid: [0; 16],
        eui64: [0; 8],
        sqsize: 0,
        vwc: page(525) & 1 != 0,
        tags: (mqes as u32 + 1).min(1024) - 1,
        sgl: le32(536) & 3 != 0,
        oncs: le16(520),
    };
    let max_pages = if mdts == 0 || mdts >= 10 { PRP_PER_PAGE } else { (1usize << mdts).min(PRP_PER_PAGE) };
    // NVM のコマンドの controller の上限 (CNS 6、CSI 0: 1.2 から。Linux の nvme_init_non_mdts_limits): DMRL (範囲の数)、
    // DMRSL (1 つの範囲の LBA の数)、WZSL (Write Zeroes の大きさ: 2^n の最小のページ)。知らない装置はしくじるので 0 のまま
    let (mut dmrl, mut dmrsl, mut wzsl) = (0u8, 0u32, 0u8);
    if vs >= 0x10200 && id(&mut aq, 0, 6).is_some() {
        (wzsl, dmrl, dmrsl) = (page(1), page(3), le32(4));
    }
    // 使える namespace のはじめ (CNS 2: 番号の並び)
    id(&mut aq, 0, 2)?;
    let nsid = le32(0);
    if nsid == 0 {
        println!("nvme: no active namespace");
        crate::kalloc::free(buf);
        return None;
    }
    // 名前の ID の記述子 (CNS 3。Linux の nvme_identify_ns_descs: 1.3 から)
    if vs >= 0x10300 && !bogus_nid && id(&mut aq, nsid, 3).is_some() {
        let mut o = 0;
        while o + 4 <= 4096 {
            let (t, l) = (page(o), page(o + 1) as usize);
            if t == 0 || l == 0 || o + 4 + l > 4096 {
                break;
            }
            match (t, l) {
                (1, 8) => ident.eui64 = core::array::from_fn(|k| page(o + 4 + k)),
                (2, 16) => ident.nguid = core::array::from_fn(|k| page(o + 4 + k)),
                (3, 16) => ident.uuid = core::array::from_fn(|k| page(o + 4 + k)),
                _ => {}
            }
            o += 4 + l;
        }
    }
    id(&mut aq, nsid, 0)?;
    let nsze = u64::from_le_bytes(core::array::from_fn(|k| page(k)));
    ident.nsid = nsid;
    ident.nuse = u64::from_le_bytes(core::array::from_fn(|k| page(16 + k)));
    // namespace の EUI64 (1.1 から) と NGUID (1.2 から): 記述子になければ (Linux の nvme_ns_info_from_identify)
    if !bogus_nid && vs >= 0x10100 && ident.eui64 == [0; 8] {
        ident.eui64 = core::array::from_fn(|k| page(120 + k));
    }
    if !bogus_nid && vs >= 0x10200 && ident.nguid == [0; 16] {
        ident.nguid = core::array::from_fn(|k| page(104 + k));
    }
    let flbas = (page(26) & 0xf) as usize;
    let lbaf = le32(128 + 4 * flbas);
    let lba_shift = (lbaf >> 16) & 0xff;
    // 捨てるかたまりと、0 にしたところを放せるか (NSFEAT の OPTPERF、NPDG と NPDA (0 から数える)、DLFEAT)
    let (nsfeat, dlfeat, npdg, npda) = (page(24), page(33), le16(68) as u32 + 1, le16(70) as u32 + 1);
    // ちぎれずに書ける大きさ (NAWUPF、NABO、NABSPF: 0 から数える) と、書くのによい大きさ (NPWG と NOWS)
    let (nawupf, nabo, nabspf, npwg, nows) = (le16(36) as u32, le16(42), le16(44) as u32, le16(64) as u32, le16(72) as u32);
    // NVM のコマンドの namespace (CNS 5、CSI 0: 1.2 から): NPDGL と NPDAL (大きなかたまり)。しくじれば 0 のまま
    let (mut npdgl, mut npdal) = (0u32, 0u32);
    if vs >= 0x10200 && id(&mut aq, nsid, 5).is_some() {
        (npdgl, npdal) = (le32(268), le32(284));
    }
    crate::kalloc::free(buf);
    if !(9..=12).contains(&lba_shift) || lbaf & 0xffff != 0 {
        println!("nvme: namespace {} has {}-byte blocks with {} bytes of metadata", nsid, 1u64 << lba_shift, lbaf & 0xffff);
        return None;
    }
    // I/O のキューを 1 つ
    let depth = IO_DEPTH.min(mqes + 1);
    ident.sqsize = depth - 1;
    let io = Queue::new(regs, 1, depth, dstrd)?;
    let cq11 = iv << 16 | if irq.is_some() { 2 } else { 0 } | 1;
    for k in 0.. {
        let Some(c) = queue_cmd(k, &io, cq11) else { break };
        if let Err(st) = admin(&mut aq, c)
            && k > 0
        {
            println!("nvme: creating the {} queue failed ({:#x})", if k == 1 { "completion" } else { "submission" }, st);
            return None;
        }
    }
    // 札ごとのページ。輪がいっぱいと空を見分けるのに、出すのは深さ - 1 まで。ページが足りなければ、とれたぶんだけ並べる
    let mut slots = Vec::new();
    while slots.len() < io.depth as usize - 1
        && let Some(p) = crate::kalloc::alloc()
    {
        slots.push(Slot { cid: slots.len() as u16, page: p as *mut u64, cmd: Cmd::default(), at: 0, tries: 0 });
    }
    if slots.is_empty() {
        return None;
    }
    // 捨てる上限と、かたまり (Linux の nvme_update_disk_info)。LBA は 512 バイトの spl セクタ
    let (bs, spl) = (1u32 << lba_shift, 1u64 << (lba_shift - 9));
    let dsm_ok = ident.oncs & ONCS_DSM != 0;
    let discard_max = match dmrsl as u64 {
        n if n != 0 && n <= u32::MAX as u64 / spl => (n * spl) as u32,
        _ if dsm_ok => u32::MAX,
        _ => 0,
    };
    let optperf = (nsfeat >> 4) & if vs >= 0x20100 { 3 } else { 1 };
    let g = match optperf {
        _ if optperf & 2 != 0 && npdgl != 0 => npdgl,
        _ if optperf & 1 != 0 => npdg,
        _ => 1,
    };
    let a = match optperf {
        _ if optperf & 2 != 0 && npdal != 0 => npdal,
        0 => 1,
        _ => npda,
    };
    let discard_gran = if discard_max == 0 { 0 } else { g.max(a).checked_mul(bs).unwrap_or(bs) };
    // ちぎれずに書ける大きさ (Linux の nvme_configure_atomic_write): 境のずれ (NABO) は使わない。NSFEAT の ATOMICS と
    // NAWUPF があれば (NAWUPF + 1) LBA と、NABSPF の境。なければ 1 LBA (controller の AWUPF は Linux も見ない)
    let (atomic_bs, atomic) = if nabo != 0 {
        (bs, None)
    } else {
        let (abs, boundary) = if nsfeat & NS_FEAT_ATOMICS != 0 && nawupf != 0 {
            ((1 + nawupf) * bs, if nabspf != 0 { (nabspf + 1) * bs } else { 0 })
        } else {
            (bs, 0)
        };
        (abs, Some(crate::block::AtomicHw { max: abs, boundary, unit_min: bs, unit_max: 1 << abs.ilog2() }))
    };
    // 物理ブロックは NPWG (OPTPERF のとき)、ただし atomic write の大きさまで (Linux のファイルシステムは物理ブロックを
    // ちぎれずに書けるものとみる)。io_min は NPWG、io_opt は NOWS。2 のべきでない物理ブロックは、それより小さい 2 のべきに
    // (Linux 7.5 から。前はディスクが使えなくなった)、io_min は物理ブロックより小さくせず、io_opt はそれにそろえる
    let phys_bs = if optperf != 0 { bs * (1 + npwg) } else { bs };
    let physical = 1 << phys_bs.min(atomic_bs).ilog2();
    let io_min = phys_bs.max(physical);
    let io_opt = if optperf != 0 && nows != 0 { bs * (1 + nows) / physical * physical } else { 0 };
    // 0 にする上限 (Linux の nvme_init_non_mdts_limits と nvme_max_write_zeroes_sectors: ふだんは 1 つのコマンドの
    // 大きさ、WZSL があればそれ、LBA の数は 16 ビットまで。DEALLOCATE_ZEROES の装置は deallocate で、上限なし)
    let dealloc_zeroes = quirks & Q_DEALLOCATE_ZEROES != 0 && dsm_ok;
    let zeroes_max = if dealloc_zeroes {
        u32::MAX
    } else if ident.oncs & ONCS_WRITE_ZEROES != 0 && quirks & Q_NO_WRITE_ZEROES == 0 {
        let hw = if wzsl != 0 { 1u64 << (wzsl as u32 + 3).min(32) } else { (max_pages * PAGE / SECTOR) as u64 };
        hw.min(65536 * spl).min(u32::MAX as u64) as u32
    } else {
        0
    };
    Some(Nvme {
        k: count(),
        ident,
        regs,
        aq,
        io,
        cq11,
        state: State::Live,
        look: 0,
        nsid,
        sectors: nsze << (lba_shift - 9),
        lba_shift,
        max_pages,
        bq: BlkQ::new(slots.len()),
        slots,
        discard_max,
        discard_gran,
        discard_segs: if dmrl != 0 { dmrl as u32 } else { DSM_MAX_RANGES },
        zeroes_max,
        dealloc_zeroes,
        deac: dlfeat & 7 == 1 && dlfeat & 8 != 0,
        physical,
        io_min,
        io_opt,
        atomic,
        unflushed: crate::block::Unflushed::new(),
        irq,
        writable: false,
    })
}

/// Identify で読んだもの (/sys に見せる)
pub fn ident(k: usize) -> Option<&'static Ident> {
    NVME.get().get(k).map(|d| &d.ident)
}

/// ディスクの形 (Linux の nvme_set_ctrl_limits と nvme_update_disk_info): LBA の大きさ、1 つのコマンドのかたまりの数
/// (Linux の nvme_max_drv_segments: 1 つのコマンドのページ + 1、NVME_MAX_SEGS (256) まで)、タグの数と、捨てる (DSM) と
/// 0 にする (Write Zeroes) の上限 (start で Identify から)
pub fn limits(k: usize) -> Option<crate::block::Limits> {
    let d = NVME.get().get(k)?;
    let mut l = crate::block::Limits::of(1 << d.lba_shift);
    l.segments = (d.max_pages as u32 + 1).min(256);
    l.depth = d.ident.tags;
    l.dma_align = 3;
    l.integrity_segs = 1;
    l.virt_boundary = if d.ident.sgl { 0 } else { PAGE as u32 - 1 };
    (l.discard_max, l.discard_gran, l.discard_segs, l.zeroes_max) = (d.discard_max, d.discard_gran, d.discard_segs, d.zeroes_max);
    l.zeroes_unmap = if d.deac { d.zeroes_max } else { 0 };
    (l.physical, l.io_min, l.io_opt) = (d.physical, d.io_min, d.io_opt);
    l.atomic = d.atomic;
    Some(l)
}

/// namespace の 512 バイトのセクタの数
pub fn capacity(k: usize) -> Option<u64> {
    NVME.get().get(k).map(|d| d.sectors)
}

#[track_caller]
fn disk(k: usize) -> &'static mut Nvme {
    NVME.get().get_mut(k).expect("no nvme")
}

/// 完了キューを空け (空けないと INTx が立ったまま)、終わったコマンドを出した人を起こす (大きなロックを持って)。終わったものが
/// あれば true
fn complete(d: &mut Nvme) -> bool {
    let mut got = false;
    while d.state == State::Live
        && let Some((cid, st)) = d.io.reap()
    {
        // 前にその札で出したものの答え (番号の上がちがう) は捨てる
        let tag = (cid & TAG) as usize;
        let Some(s) = d.slots.get_mut(tag).filter(|s| s.cid == cid) else { continue };
        if st != 0 && st & ST_DNR == 0 && s.tries < RETRIES {
            s.tries += 1;
            issue(d, tag);
            continue;
        }
        d.bq.finish(tag, st);
        got = true;
    }
    got
}

/// 札 tag のコマンドを出す (新しい番号で)。起こしなおしている途中なら、終わったときに出す
fn issue(d: &mut Nvme, tag: usize) {
    let s = &mut d.slots[tag];
    s.cid = s.cid.wrapping_add(TAG + 1);
    s.at = crate::timer::uptime_ns();
    if d.state == State::Live {
        d.io.submit_as(s.cid, s.cmd);
    }
}

/// 1 秒ごとに: 答えの来ないコマンドがあるか、controller がこわれた印を立てていれば、起こしなおす。起こしなおしている途中なら
/// 1 つすすめる (大きなロックを持ったまま待たないように)。すすんで、もう待たなくてよい人がいれば true
fn watch(d: &mut Nvme) -> bool {
    let now = crate::timer::uptime_ns();
    let regs = d.regs;
    match d.state {
        State::Live => {
            if now < d.look {
                return false;
            }
            d.look = now + 1_000_000_000;
            if d.bq.tags().next().is_none() {
                return false;
            }
            let csts = r32(regs + CSTS);
            let late = d.bq.tags().find(|&t| now.saturating_sub(d.slots[t].at) > IO_TIMEOUT);
            if csts & CSTS_CFS == 0 && late.is_none() {
                return false;
            }
            // 抜けた装置は、みな 1 と読める
            if csts == !0 {
                return dead(d, "gone");
            }
            println!("nvme{}: {}, CSTS {:#x}: resetting the controller", d.k, if late.is_some() { "I/O timeout" } else { "the controller failed" }, csts);
            // 起こしなおして出しなおしたものが、また時間切れになるなら、数えてあきらめる
            if let Some(t) = late {
                d.slots[t].tries += 1;
                if d.slots[t].tries > RETRIES {
                    return dead(d, "no answer after resets");
                }
            }
            w32(regs + CC, r32(regs + CC) & !(CC_EN | CC_SHN));
            d.state = State::Stopping(now + ready_ms(regs) * 1_000_000);
        }
        State::Stopping(end) => {
            if r32(regs + CSTS) & CSTS_RDY == 0 {
                d.aq.rewind();
                d.io.rewind();
                go(regs, &d.aq);
                d.state = State::Starting(now + ready_ms(regs) * 1_000_000);
            } else if now > end {
                return dead(d, "did not stop");
            }
        }
        State::Starting(end) => {
            let csts = r32(regs + CSTS);
            if csts & CSTS_CFS != 0 || now > end {
                return dead(d, "did not become ready");
            }
            if csts & CSTS_RDY != 0 {
                return queues(d, 0, now);
            }
        }
        State::Queues(k, cid, end) => {
            while let Some((c, st)) = d.aq.reap() {
                if c != cid {
                    continue;
                }
                if st != 0 {
                    if d.k == 0 {
                        ADMIN_ERRORS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                    }
                    if k > 0 {
                        return dead(d, "could not make its queues");
                    }
                }
                return queues(d, k + 1, now);
            }
            if now > end {
                return dead(d, "no answer to an admin command");
            }
        }
        State::Dead => {}
    }
    false
}

/// 起こしなおしの、I/O のキューを作る k 番目のコマンドを出す。みな終わったら、出ていたコマンドを出しなおす
fn queues(d: &mut Nvme, k: u8, now: u64) -> bool {
    if let Some(c) = queue_cmd(k, &d.io, d.cq11) {
        d.state = State::Queues(k, d.aq.submit(c), now + ADMIN_MS * 1_000_000);
        return false;
    }
    d.state = State::Live;
    let tags: Vec<usize> = d.bq.tags().collect();
    println!("nvme{}: the controller is back: {} commands again", d.k, tags.len());
    for t in tags {
        issue(d, t);
    }
    false
}

/// もう使わない: DMA を止めてから (止まらなかった controller が、返したページに書かないように)、出ているコマンドをみなしくじりに
fn dead(d: &mut Nvme, why: &str) -> bool {
    println!("nvme{}: {}: the disk is not used any more", d.k, why);
    crate::pci::clear_master(d.ident.pci);
    d.state = State::Dead;
    let tags: Vec<usize> = d.bq.tags().collect();
    for t in tags {
        d.bq.finish(t, ST_DEAD);
    }
    true
}

/// 電源を切る前と起こしなおす前に (syscall.rs の at_reboot): 知らせて、キャッシュを書き出して止まるのを待つ (Linux の
/// nvme_shutdown。知らせずに切ると、起きるときに時間がかかり、SMART の unsafe shutdowns が増える)。ここから先は読み書きしない
fn shutdown(_off: bool) {
    let live = |d: &&mut Nvme| d.state == State::Live;
    // みなに知らせてから待つ
    for d in NVME.get().iter_mut().filter(live) {
        w32(d.regs + CC, r32(d.regs + CC) & !CC_SHN | CC_SHN_NORMAL);
    }
    for d in NVME.get().iter_mut().filter(live) {
        let regs = d.regs;
        if !wait_until(ADMIN_MS, || r32(regs + CSTS) & CSTS_SHST == CSTS_SHST_DONE) {
            println!("nvme{}: did not shut down (CSTS {:#x})", d.k, r32(regs + CSTS));
        }
        d.state = State::Dead;
    }
}

/// 割り込み (MSI-X か INTx: INTx の線はほかの装置と分けあう)
fn intr(irq: u32) {
    for d in NVME.get().iter_mut().filter(|d| d.irq == Some(irq)) {
        complete(d);
        // 起こしなおしている途中は、admin の答え (INTx なら、受けとるまで線が立ったまま)
        if d.state != State::Live {
            watch(d);
        }
    }
}

/// タイマから: 割り込みが来なかったときのためと、時間切れ
fn poll() {
    for d in NVME.get() {
        complete(d);
        watch(d);
    }
}

/// 1 つのコマンドのページの数の上限 (block.rs の写さない書き出しの区切り)
pub fn max_pages(k: usize) -> usize {
    NVME.get().get(k).map_or(1, |d| d.max_pages)
}

/// segs (カーネルのメモリのかたまり (はじめ, 長さ)。あわせて LBA の倍数) を sector からつづけて読み書きする。コマンドは
/// max_pages ページまでで、ページの途中で終わるところで切る (PRP は 2 つめからページのはじめ)。LBA の倍数で切る
fn rw_segs(k: usize, sector: u64, segs: &[(*mut u8, usize)], write: bool, sleep: bool) -> Result<(), i64> {
    let (lba, sectors, max_pages) = {
        let d = disk(k);
        (1usize << d.lba_shift, d.sectors, d.max_pages)
    };
    let len: usize = segs.iter().map(|s| s.1).sum();
    if len == 0 || len % SECTOR != 0 || sector + (len / SECTOR) as u64 > sectors {
        return Err(-EIO);
    }
    // LBA (4 KiB) にそろわない: まわりの LBA まで広げた写しで
    if len % lba != 0 || (sector as usize * SECTOR) % lba != 0 {
        return unaligned(k, sector, segs, lba, write, sleep);
    }
    // 4 バイトにそろわないメモリ (PRP の下の 2 ビットは 0): 1 ページずつ写して
    if segs.iter().any(|s| s.0 as usize % 4 != 0) {
        return bounced(k, sector, segs, write, sleep);
    }
    let mut at = sector;
    let mut pages: alloc::vec::Vec<u64> = alloc::vec::Vec::with_capacity(max_pages);
    let mut bytes = 0usize;
    let mut issue = |pages: &mut alloc::vec::Vec<u64>, bytes: &mut usize| -> Result<(), i64> {
        if *bytes == 0 {
            return Ok(());
        }
        let r = command(k, at, pages, *bytes, write, sleep);
        at += (*bytes / SECTOR) as u64;
        pages.clear();
        *bytes = 0;
        r
    };
    for &(buf, n) in segs {
        let (mut va, end) = (buf as usize, buf as usize + n);
        while va < end {
            // ページの途中からは、つづけられない
            if !pages.is_empty() && va % PAGE != 0 {
                issue(&mut pages, &mut bytes)?;
            }
            let off = va % PAGE;
            let piece = (end - va).min(((max_pages - pages.len()) * PAGE - off) / lba * lba);
            let mut p = va;
            while p < va + piece {
                pages.push(v2p(p) as u64);
                p = (p / PAGE + 1) * PAGE;
            }
            bytes += piece;
            va += piece;
            if va % PAGE != 0 || pages.len() == max_pages {
                issue(&mut pages, &mut bytes)?;
            }
        }
    }
    issue(&mut pages, &mut bytes)
}

/// LBA にそろわない読み書き (LBA が 4 KiB のディスクの、512 バイトのセクタで数える区画表とスーパーブロック、ディスクの口の
/// はんぱな位置): まわりの LBA まで広げた写しに読み、書くならそこへ写して広げたまま書く (Linux もページキャッシュで、論理
/// ブロックより小さい書きこみは読んでから書く)
fn unaligned(k: usize, sector: u64, segs: &[(*mut u8, usize)], lba: usize, write: bool, sleep: bool) -> Result<(), i64> {
    // 読んで書きもどすあいだに、同じ LBA のほかのセクタが書かれると、そちらが消える: 書くなら、大きなロックを持ったまま回って
    let sleep = sleep && !write;
    let spl = (lba / SECTOR) as u64;
    let len: usize = segs.iter().map(|s| s.1).sum();
    let (first, end) = (sector / spl * spl, (sector + (len / SECTOR) as u64).div_ceil(spl) * spl);
    let total = (end - first) as usize * SECTOR;
    let mut v = crate::heap::try_vec_u64(total / 8)?;
    let buf = v.as_mut_ptr() as *mut u8;
    let whole = [(buf, total)];
    rw_segs(k, first, &whole, false, sleep)?;
    let mut at = (sector - first) as usize * SECTOR;
    for &(p, n) in segs {
        unsafe {
            if write {
                core::ptr::copy_nonoverlapping(p, buf.add(at), n);
            } else {
                core::ptr::copy_nonoverlapping(buf.add(at), p, n);
            }
        }
        at += n;
    }
    if write {
        rw_segs(k, first, &whole, true, sleep)?;
    }
    Ok(())
}

/// LBA の大きさ (バイト: 512 か 4096。区画表の LBA)
pub fn lba_size(k: usize) -> usize {
    NVME.get().get(k).map_or(SECTOR, |d| 1 << d.lba_shift)
}

/// 写しのページを通して読み書きする (そろわないメモリ。ページはそのたびにとる: 眠っているあいだにほかの人も使うから)
fn bounced(k: usize, sector: u64, segs: &[(*mut u8, usize)], write: bool, sleep: bool) -> Result<(), i64> {
    let lba = 1usize << disk(k).lba_shift;
    let Some(bounce) = crate::kalloc::alloc() else { return Err(-EIO) };
    let r = bounced_in(k, bounce, lba, sector, segs, write, sleep);
    crate::kalloc::free(bounce);
    r
}

fn bounced_in(k: usize, bounce: *mut u8, lba: usize, sector: u64, segs: &[(*mut u8, usize)], write: bool, sleep: bool) -> Result<(), i64> {
    let mut at = sector;
    // かたまりをこえてつづく 1 本のバイトの並びとして、1 ページずつ
    let total: usize = segs.iter().map(|s| s.1).sum();
    let mut done = 0;
    while done < total {
        let n = (total - done).min(PAGE) / lba * lba;
        let copy = |to_dev: bool| {
            let (mut skip, mut k) = (done, 0);
            for &(buf, len) in segs {
                if skip >= len {
                    skip -= len;
                    continue;
                }
                let m = (len - skip).min(n - k);
                unsafe {
                    if to_dev {
                        core::ptr::copy_nonoverlapping(buf.add(skip), bounce.add(k), m);
                    } else {
                        core::ptr::copy_nonoverlapping(bounce.add(k), buf.add(skip), m);
                    }
                }
                k += m;
                skip = 0;
                if k == n {
                    break;
                }
            }
        };
        if write {
            copy(true);
        }
        command(k, at, &[v2p(bounce as usize) as u64], n, write, sleep)?;
        if !write {
            copy(false);
        }
        at += (n / SECTOR) as u64;
        done += n;
    }
    Ok(())
}

/// 1 つの読み書きのコマンド (pages: ページごとの物理アドレス。はじめのものだけページの途中からでよい)
fn command(k: usize, sector: u64, pages: &[u64], bytes: usize, write: bool, sleep: bool) -> Result<(), i64> {
    let d = disk(k);
    if write && !d.writable {
        return Err(-EROFS);
    }
    if bytes % (1 << d.lba_shift) != 0 {
        return Err(-EIO);
    }
    let slba = (sector * SECTOR as u64) >> d.lba_shift;
    let nlb = (bytes >> d.lba_shift) as u32 - 1;
    let r = exec(k, Span::new(sector, (bytes / SECTOR) as u64, write), sleep, |table| {
        let prp2 = match pages.len() {
            1 => 0,
            2 => pages[1],
            n => {
                for (k, &p) in pages[1..n].iter().enumerate() {
                    unsafe { write_volatile(table.add(k), p) };
                }
                v2p(table as usize) as u64
            }
        };
        Cmd {
            cdw0: if write { IO_WRITE } else { IO_READ } as u32,
            prp1: pages[0],
            prp2,
            cdw10: slba as u32,
            cdw11: (slba >> 32) as u32,
            cdw12: nlb,
            ..Default::default()
        }
    });
    if write {
        disk(k).unflushed.wrote();
    }
    r.map_err(|st| {
        println!("nvme{}: {} of sector {} failed (status {:#x})", k, if write { "write" } else { "read" }, sector, st);
        -EIO
    })
}

/// I/O のコマンドを 1 つ出して終わるまで待つ。span は触るセクタ、make は、札のページを使ってコマンドを作る。しくじれば状態
fn exec(k: usize, span: Span, sleep: bool, make: impl FnOnce(*mut u64) -> Cmd) -> Result<(), u16> {
    let t0 = crate::timer::uptime_ns();
    let reap = || complete(disk(k)) || watch(disk(k));
    let mut done: Option<u16> = None;
    let done = &raw mut done;
    let tag = blkq::enter(|| &mut disk(k).bq, span, done, sleep, reap);
    let d = disk(k);
    let s = &mut d.slots[tag];
    (s.cmd, s.tries) = (Cmd { nsid: d.nsid, ..make(s.page) }, 0);
    if d.state == State::Dead {
        d.bq.finish(tag, ST_DEAD);
    } else {
        issue(d, tag);
    }
    let st = blkq::wait(done, sleep, reap);
    crate::smp::disk_wait(t0, sleep);
    if st != 0 {
        if k == 0 {
            IO_ERRORS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        }
        return Err(st);
    }
    Ok(())
}

/// 書き込みのキャッシュをディスクへ (Linux の REQ_PREFLUSH: nvme_setup_flush)。VWC がないか、前の flush から書いていな
/// ければ何もしない。sleep なら眠って待つ。flush のコマンドを出したら true
pub fn flush(k: usize, sleep: bool) -> Result<bool, i64> {
    if !ident(k).is_some_and(|i| i.vwc) {
        return Ok(false);
    }
    crate::block::flush_cache(|| NVME.get().get_mut(k).map(|d| &mut d.unflushed).ok_or(-EIO), sleep, || {
        exec(k, Span::NONE, sleep, |_| Cmd { cdw0: IO_FLUSH as u32, ..Default::default() }).map_err(|st| {
            println!("nvme{}: flush failed (status {:#x})", k, st);
            -EIO
        })
    })
}

/// sector から count セクタを捨てる (Dataset Management の deallocate: Linux の nvme_setup_discard) か、0 にする (zero:
/// Write Zeroes で、DEAC はつけない: Linux の BLKZEROOUT の REQ_NOUNMAP。DEALLOCATE_ZEROES の装置は deallocate で)。
/// 1 つのコマンドに 1 つの範囲で、max セクタずつ (block.rs が queue/ の discard_max_bytes も入れて渡す。0 なら装置の
/// 上限) に分け、分けるところは gran セクタ (discard_granularity) にそろえる。範囲は LBA にそろって namespace の中で
/// なければ EINVAL。できなければ EOPNOTSUPP、書いてよいディスクでなければ EROFS。sleep なら眠って待つ (ext4 の FITRIM は
/// 眠らない: 眠るとそのあいだにほかが空きを使いはじめる)
pub fn discard(k: usize, sector: u64, count: u64, zero: bool, max: u64, gran: u64, sleep: bool) -> Result<u64, i64> {
    let Some(d) = NVME.get().get(k) else { return Err(-EIO) };
    let hw = if zero { d.zeroes_max } else { d.discard_max } as u64;
    if hw == 0 {
        return Err(-EOPNOTSUPP);
    }
    if !d.writable {
        return Err(-EROFS);
    }
    let spl = 1u64 << (d.lba_shift - 9);
    if sector % spl != 0 || count % spl != 0 || sector.checked_add(count).is_none_or(|e| e > d.sectors) {
        return Err(-EINVAL);
    }
    // 1 つのコマンドのセクタ数 (LBA の倍数に切りさげる。DSM の範囲の LBA の数は 32 ビット)
    let max = if max == 0 { hw } else { max.min(hw) } / spl * spl;
    let gran = gran.max(spl) / spl * spl;
    if max == 0 {
        return Err(-EOPNOTSUPP);
    }
    let dsm = !zero || d.dealloc_zeroes;
    let (mut s, end, mut cmds) = (sector, sector + count, 0);
    while s < end {
        let mut n = (end - s).min(max);
        // 途中で切るなら、切れ目を捨てるかたまりの境に (切りさげて 0 にならなければ)
        if s + n < end && n > (s + n) % gran {
            n -= (s + n) % gran;
        }
        let (slba, nlb) = (s / spl, n / spl);
        let r = exec(k, Span::new(s, n, true), sleep, |page| {
            if dsm {
                // 範囲: cattr (0)、LBA の数 (1 から数える)、はじめの LBA (struct nvme_dsm_range)。ページののこりは 0 に: Linux
                // も、範囲の数を見ずに 256 こぶん読む装置のために 4 KiB をとる
                unsafe {
                    core::ptr::write_bytes(page as *mut u8, 0, PAGE);
                    write_volatile((page as *mut u32).add(1), nlb as u32);
                    write_volatile(page.add(1), slba);
                }
                Cmd { cdw0: IO_DSM as u32, prp1: v2p(page as usize) as u64, cdw10: 0, cdw11: DSM_AD, ..Default::default() }
            } else {
                Cmd { cdw0: IO_WRITE_ZEROES as u32, cdw10: slba as u32, cdw11: (slba >> 32) as u32, cdw12: (nlb - 1) as u32 & 0xffff, ..Default::default() }
            }
        });
        disk(k).unflushed.wrote();
        r.map_err(|st| {
            println!("nvme{}: {} of sector {} + {} failed (status {:#x})", k, if dsm { "deallocate" } else { "write zeroes" }, s, n, st);
            -EIO
        })?;
        s += n;
        cmds += 1;
    }
    Ok(cmds)
}

pub fn read(k: usize, sector: u64, buf: &mut [u8]) -> Result<(), i64> {
    rw_segs(k, sector, &[(buf.as_mut_ptr(), buf.len())], false, false)
}

/// 眠って待つ read (眠ってよいところだけ)
pub fn read_wait(k: usize, sector: u64, buf: &mut [u8]) -> Result<(), i64> {
    rw_segs(k, sector, &[(buf.as_mut_ptr(), buf.len())], false, true)
}

pub fn write(k: usize, sector: u64, buf: &[u8]) -> Result<(), i64> {
    rw_segs(k, sector, &[(buf.as_ptr() as *mut u8, buf.len())], true, false)
}

/// ちぎれずに書く (RWF_ATOMIC: block::atomic_write がたしかめたもの)。1 つの Write のコマンドで出す: 2 つに分けなければ
/// ならないもの (4 バイトにそろわないメモリか、1 つのコマンドのページより多い) は書かずに EINVAL。NVMe に atomic の
/// コマンドはなく、NAWUPF の大きさまでの 1 つの Write が電源が落ちてもちぎれない (Linux の nvme_valid_atomic_write)
pub fn write_atomic(k: usize, sector: u64, buf: &[u8]) -> Result<(), i64> {
    let max_pages = disk(k).max_pages;
    let (va, n) = (buf.as_ptr() as usize, buf.len());
    // LBA にそろわないもの (rw_segs が読んで書きもどす) は、1 つのコマンドにならない
    let lba = lba_size(k) as u64;
    if n == 0 || va % 4 != 0 || (va % PAGE + n).div_ceil(PAGE) > max_pages || (sector * SECTOR as u64 | n as u64) % lba != 0 {
        return Err(-EINVAL);
    }
    rw_segs(k, sector, &[(buf.as_ptr() as *mut u8, n)], true, false)
}

/// 眠って待つ write
pub fn write_wait(k: usize, sector: u64, buf: &[u8]) -> Result<(), i64> {
    rw_segs(k, sector, &[(buf.as_ptr() as *mut u8, buf.len())], true, true)
}

/// pages (each バイトずつ) へ、つづけて sector から読み書きする (写さずに: PRP でページごとに渡す)
pub fn rw_pages(k: usize, sector: u64, pages: &[*mut u8], each: usize, write: bool, sleep: bool) -> Result<(), i64> {
    let segs: alloc::vec::Vec<(*mut u8, usize)> = pages.iter().map(|&p| (p, each)).collect();
    rw_segs(k, sector, &segs, write, sleep)
}
