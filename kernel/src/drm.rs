// DRM (Linux の drivers/gpu/drm) の、どの GPU でも同じ部分: /dev/dri/cardN と renderD(128+N) (major 226)、開いたファイル、
// ハンドル (GEM)、master、PRIME (dma-buf)、sync_file。GPU ごとの部分は Driver で: virtio-gpu は virtgpu.rs、NVIDIA は nvdrm.rs
//
//   ioctl       0x40 から 0x9f はドライバのもの、0xa0 からは KMS (kms.rs)、syncobj は syncobj.rs、ほかは core
//   master      cardN をはじめに開いたファイル (Linux の drm_master_open)。GET_MAGIC と AUTH_MAGIC、SET_MASTER と DROP_MASTER
//   できごと    page flip の終わりはファイルの列に入り、read で読む (poll で POLLIN)
//   PRIME       GPU のメモリ (GEM) を dma-buf の fd にして、ほかのプロセスや GBM へ (DRM_CAP_PRIME は import と export の 3)。
//               fd は mmap と DMA_BUF_IOCTL_SYNC。同じファイルにもどせば同じハンドル
//   sync_file   終わりの印 (fence: syncobj.rs) の fd。poll で待ち、SYNC_IOC_MERGE でまとめる
// 番号と形とエラーの順は Linux と同じ (test/drm-linux.sh と test/nvidia-kms.c の答え)
use crate::cell::Bkl;
use crate::file::{self, FileOps, FileRef, Kind};
use crate::syncobj::Fence;
use alloc::boxed::Box;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::format;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::any::Any;
use core::cell::{Cell, RefCell};

const MAJOR: u32 = 226;
const RENDER: u32 = 128;

const ENOENT: i64 = 2;
const EBADF: i64 = 9;
const EACCES: i64 = 13;
const EBUSY: i64 = 16;
const EFAULT: i64 = 14;
const EINVAL: i64 = 22;
const EMFILE: i64 = 24;
const ENOTTY: i64 = 25;
const EOPNOTSUPP: i64 = 95;

// ioctl の番号 (DRM_IOCTL_NR。種類は 'd')。0x40 から 0x9f はドライバ、0xa0 からは KMS
const NR_VERSION: u32 = 0x00;
const NR_GET_UNIQUE: u32 = 0x01;
const NR_GEM_CLOSE: u32 = 0x09;
const NR_GET_CAP: u32 = 0x0c;
const NR_SET_CLIENT_CAP: u32 = 0x0d;
const NR_PRIME_HANDLE_TO_FD: u32 = 0x2d;
const NR_PRIME_FD_TO_HANDLE: u32 = 0x2e;
const NR_GET_MAGIC: u32 = 0x02;
const NR_MODESET_CTL: u32 = 0x08;
const NR_AUTH_MAGIC: u32 = 0x11;
const NR_SET_MASTER: u32 = 0x1e;
const NR_DROP_MASTER: u32 = 0x1f;
const NR_WAIT_VBLANK: u32 = 0x3a;
const NR_CRTC_GET_SEQUENCE: u32 = 0x3b;
const NR_CRTC_QUEUE_SEQUENCE: u32 = 0x3c;
const COMMAND_BASE: u32 = 0x40;
const COMMAND_END: u32 = 0xa0;

/// mmap のオフセットの始まり (Linux の DRM_FILE_PAGE_OFFSET_START: 4 GiB)
const OFFSET_START: u64 = 1 << 32;

/// ioctl の (カーネルの形の大きさ, 向き: bit 0 書きこみ (IOC_IN)、bit 1 読みだし (IOC_OUT), render の口でも使えるか, master だけか)
pub type Spec = (usize, u8, bool, bool);

/// GPU ごとの部分 (Linux の drm_driver と drm_mode_config_funcs)
pub trait Driver {
    /// VERSION: 名前、日付、説明、版
    fn version(&self) -> (&'static str, &'static str, &'static str, [u32; 3]);
    /// /sys の装置 (cardN を置くところ)
    fn parent(&self) -> crate::sysfs::Parent;
    /// ドライバの ioctl (0x40〜0x9f)。ないものは None
    fn spec(&self, nr: u32) -> Option<Spec>;
    fn ioctl(&self, f: &DrmFile, nr: u32, a: &mut [u8]) -> Result<(), i64>;
    /// どの ioctl の前にも (落ちたものを片づける)
    fn idle(&self) {}
    /// ファイルを開いた (答えは DrmFile の data。None なら、もう開けない: ENXIO)。閉じたときは、ハンドルをみな外したあとに close
    fn open(&self) -> Option<Box<dyn Any>>;
    fn close(&self, _f: &DrmFile) {}
    /// ハンドルをつけた、外した
    fn attach(&self, _f: &DrmFile, _g: &Gem) {}
    fn detach(&self, _f: &DrmFile, _g: &Gem) {}
    /// CREATE_DUMB: もの、1 行のバイト
    fn dumb(&self, f: &DrmFile, w: u32, h: u32, bpp: u32) -> Result<(Rc<Gem>, u32), i64>;
    /// 描くだけの口 (renderDN) も置くか (Linux の DRIVER_RENDER)
    fn render(&self) -> bool {
        true
    }
    /// 画面に出すほう
    fn kms(&self) -> &dyn crate::kms::Driver;
}

/// GPU のメモリ (GEM のもの)。ハンドルの表 (ファイルごと) が持ち、命令を出しているあいだ、写しているあいだ、dma-buf と
/// framebuffer (kms.rs) も持つ
pub struct Gem {
    pub dev: &'static Device,
    pub size: usize,
    /// mmap のオフセット (MAP ではじめて決める。0 はまだ)
    off: Cell<u64>,
    obj: Box<dyn GemObj>,
}

/// ドライバの持つ中身。落とされるのは、最後のハンドルか写しか framebuffer がなくなったとき (ここで眠ってはいけない)
pub trait GemObj: Any {
    /// mmap で見せるページと、メモリの種類 (vm の Backing::Pages の dev。RAM なら 0)
    fn pages(&self) -> Result<(Rc<Vec<*mut u8>>, u64), i64>;
}

impl Gem {
    pub fn new(dev: &'static Device, size: usize, obj: Box<dyn GemObj>) -> Rc<Gem> {
        Rc::new(Gem { dev, size, off: Cell::new(0), obj })
    }

    /// ドライバの中身
    pub fn obj<T: GemObj>(&self) -> Option<&T> {
        (&*self.obj as &dyn Any).downcast_ref::<T>()
    }

    /// 写し (hold: 写しのあるあいだ持つもの)
    fn map(self: &Rc<Gem>, off: usize, fr: &FileRef) -> Result<crate::vm::Backing, i64> {
        let (pages, dev) = self.obj.pages()?;
        Ok(crate::vm::Backing::Pages { pages, off, ro: false, dev, hold: Some(Rc::new((fr.clone(), self.clone()))) })
    }
}

/// GPU 1 つ (Linux の drm_device): cardN と renderD(128+N)
pub struct Device {
    pub index: u32,
    pub drv: Box<dyn Driver>,
    pub kms: crate::kms::Slot,
    st: Bkl<DevSt>,
}

struct DevSt {
    /// 次の mmap のオフセット
    next_off: u64,
    /// master のファイル (cardN をはじめに開いたもの)
    master: Option<u32>,
    /// 開いているファイルの数 (0 になったら KMS をはじめの形に) と、次のファイルの番号
    open: u32,
    next_id: u32,
    /// GET_MAGIC の番号 (1 から) と、その番号のファイル
    magics: BTreeMap<u32, u32>,
    authed: Vec<u32>,
}

static DEVS: Bkl<Vec<&'static Device>> = Bkl::new(Vec::new());

#[cfg(aios_nvidia)]
impl Device {
    /// 開いているファイルの数
    pub fn opens(&self) -> u32 {
        self.st.get().open
    }
}

pub fn le32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}

pub fn le64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

pub fn set32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

pub fn set64(b: &mut [u8], o: usize, v: u64) {
    b[o..o + 8].copy_from_slice(&v.to_le_bytes());
}

/// いちばん小さい空いた番号 (min から。Linux の ida_alloc)
pub fn id_alloc(used: &mut Vec<u32>, min: u32) -> u32 {
    let mut id = min;
    while used.contains(&id) {
        id += 1;
    }
    used.push(id);
    id
}

pub fn id_free(used: &mut Vec<u32>, id: u32) {
    used.retain(|&x| x != id);
}

/// 許可とグループ: 画面の口 (cardN) は video の人だけ、描くだけの口 (renderDN) はだれでも (Linux の udev と同じ)
fn node(render: bool) -> (u32, u32) {
    if render { (0o666, crate::fs::RENDER) } else { (0o660, crate::fs::VIDEO) }
}

/// GPU を足す: /dev/dri/cardN と (render なら) renderD(128+N) を置く (/sys では、その装置の下の drm/)。N を返す
pub fn add(drv: Box<dyn Driver>, kms: impl FnOnce(&'static Device) -> crate::kms::Kms) -> &'static Device {
    let devs = DEVS.get();
    let index = devs.len() as u32;
    let parent = drv.parent();
    let st = DevSt { next_off: OFFSET_START, master: None, open: 0, next_id: 1, magics: BTreeMap::new(), authed: Vec::new() };
    let dev: &'static Device = Box::leak(Box::new(Device { index, drv, kms: crate::kms::Slot::new(), st: Bkl::new(st) }));
    dev.kms.set(kms(dev));
    devs.push(dev);
    let names = [(format!("card{}", index), index), (format!("renderD{}", RENDER + index), RENDER + index)];
    for (name, minor) in names.into_iter().take(if dev.drv.render() { 2 } else { 1 }) {
        let (mode, gid) = node(minor >= RENDER);
        crate::fs::add_dev_group(&format!("dri/{}", name), mode, gid, false, MAJOR, minor);
        let devname = format!("dri/{}", name);
        crate::sysfs::add_chrdev(crate::sysfs::ChrDev { major: MAJOR, minor, name, devname, devtype: "drm_minor", class: "drm", parent });
    }
    if index == 0 {
        file::register_chrdev(MAJOR, |mi, _| {
            let dev = *DEVS.get().get((mi % RENDER) as usize).filter(|d| mi < RENDER || mi < 2 * RENDER && d.drv.render())?;
            Some(Ok(Kind::Ops(Rc::new(DrmFile::new(dev, mi >= RENDER)?))))
        });
    }
    dev
}

/// ファイルの KMS のできごと (page flip) の列。あとで終わる flip も持つ (ファイルが先に閉じても)
pub struct Events {
    st: Bkl<EventsSt>,
}

struct EventsSt {
    q: VecDeque<Vec<u8>>,
    /// まだ入れられるバイト (Linux の event_space: 4096) と、増える数 (epoll の EPOLLET)
    space: usize,
    gen_: u64,
}

impl Events {
    fn new() -> Rc<Events> {
        Rc::new(Events { st: Bkl::new(EventsSt { q: VecDeque::new(), space: 4096, gen_: 0 }) })
    }

    fn chan(&self) -> usize {
        self as *const Events as usize
    }

    /// n バイトのできごとの場所をとる (drm_event_reserve_init)。なければ false
    pub fn reserve(&self, n: usize) -> bool {
        let st = self.st.get();
        let ok = st.space >= n;
        if ok {
            st.space -= n;
        }
        ok
    }

    /// とった場所を返す (drm_event_cancel_free)
    pub fn cancel(&self, n: usize) {
        self.st.get().space += n;
    }

    /// 場所をとってあったできごとを入れて、待っているものを起こす (drm_send_event)
    pub fn push(&self, e: &[u8]) {
        let st = self.st.get();
        st.q.push_back(e.to_vec());
        st.gen_ += 1;
        crate::proc::wakeup(self.chan());
        crate::proc::poll_wake(self.chan());
    }

    /// read: できごとを、入るだけまるごと (はじめのものが入らなければ 0)。なければ待つ (O_NONBLOCK なら EAGAIN)
    fn read(&self, dst: &mut [u8], nonblock: bool) -> Result<usize, i64> {
        loop {
            let st = self.st.get();
            if !st.q.is_empty() {
                let mut n = 0;
                while let Some(e) = st.q.front() {
                    if e.len() > dst.len() - n {
                        break;
                    }
                    dst[n..n + e.len()].copy_from_slice(e);
                    n += e.len();
                    st.space += e.len();
                    st.q.pop_front();
                }
                return Ok(n);
            }
            if nonblock {
                return Err(-11);
            }
            crate::proc::sleep(self.chan())?;
        }
    }
}

/// 開いた DRM の口 (Linux の drm_file)
pub struct DrmFile {
    pub dev: &'static Device,
    render: bool,
    /// ファイルの番号 (framebuffer の持ち主、master)
    id: u32,
    /// 開いたプロセス (SET_MASTER: 前に master だったファイルを、同じプロセスがまた master にするとき)
    tgid: u32,
    st: Bkl<State>,
    pub events: Rc<Events>,
    /// syncobj のハンドル (syncobj.rs)
    pub syncobjs: Bkl<crate::syncobj::Table>,
    /// ドライバのもの (Driver::open)
    data: Box<dyn Any>,
}

#[derive(Default)]
struct State {
    /// GEM のハンドル (1 から)
    handles: BTreeMap<u32, Rc<Gem>>,
    /// SET_CLIENT_CAP: UNIVERSAL_PLANES、ASPECT_RATIO、STEREO_3D、ATOMIC、WRITEBACK_CONNECTORS、CURSOR_PLANE_HOTSPOT
    universal: bool,
    aspect: bool,
    stereo: bool,
    atomic: bool,
    writeback: bool,
    hotspot: bool,
    /// master だったことがある
    was_master: bool,
    /// DRM_AUTH の ioctl (PRIME) を使える: master か、CAP_SYS_ADMIN で開いたか、AUTH_MAGIC で認められた (drm_file の authenticated)
    authed: bool,
}

impl DrmFile {
    fn new(dev: &'static Device, render: bool) -> Option<DrmFile> {
        let data = dev.drv.open()?;
        let d = dev.st.get();
        let id = d.next_id;
        d.next_id += 1;
        d.open += 1;
        // cardN をはじめに開いたものが master (drm_master_open)
        let was_master = !render && d.master.is_none();
        if was_master {
            d.master = Some(id);
            dev.kms.master(dev, true);
        }
        let authed = was_master || crate::cred::current().capable(crate::cred::CAP_SYS_ADMIN);
        let st = State { was_master, authed, ..State::default() };
        Some(DrmFile { dev, render, id, tgid: crate::proc::current().tgid, st: Bkl::new(st), events: Events::new(), syncobjs: Bkl::new(BTreeMap::new()), data })
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    /// ドライバのもの
    pub fn data<T: 'static>(&self) -> &T {
        self.data.downcast_ref::<T>().unwrap()
    }

    /// いまの master か
    pub fn master(&self) -> bool {
        self.dev.st.get().master == Some(self.id)
    }

    pub fn universal_planes(&self) -> bool {
        self.st.get().universal
    }

    /// DRM_CLIENT_CAP_STEREO_3D を言った (nvidia-drm の GET_CLIENT_CAPABILITY)
    #[cfg_attr(not(aios_nvidia), allow(dead_code))]
    pub fn stereo(&self) -> bool {
        self.st.get().stereo
    }

    pub fn aspect_ratio(&self) -> bool {
        self.st.get().aspect
    }

    /// DRM_CLIENT_CAP_ATOMIC を言った (atomic のプロパティが見え、MODE_ATOMIC が使える)
    pub fn atomic(&self) -> bool {
        self.st.get().atomic
    }

    /// DRM_CLIENT_CAP_CURSOR_PLANE_HOTSPOT を言った (仮想の GPU のカーソルの plane は、言わない atomic のファイルには見せない)
    pub fn cursor_hotspot(&self) -> bool {
        self.st.get().hotspot
    }

    pub fn gem(&self, h: u32) -> Option<Rc<Gem>> {
        self.st.get().handles.get(&h).cloned()
    }

    /// GEM に新しいハンドルを (いちばん小さい空いた番号: Linux の idr_alloc)
    pub fn new_handle(&self, g: Rc<Gem>) -> u32 {
        self.dev.drv.attach(self, &g);
        let st = self.st.get();
        let mut h = 1;
        while st.handles.contains_key(&h) {
            h += 1;
        }
        st.handles.insert(h, g);
        h
    }

    /// mmap のオフセット (ドライバの MAP と MAP_DUMB)
    pub fn map_offset(&self, h: u32) -> Result<u64, i64> {
        let g = self.gem(h).ok_or(-ENOENT)?;
        if g.off.get() == 0 {
            let d = self.dev.st.get();
            g.off.set(d.next_off);
            d.next_off += g.size.next_multiple_of(crate::memlayout::PGSIZE) as u64;
        }
        Ok(g.off.get())
    }

    /// GEM_CLOSE と DESTROY_DUMB: ハンドルを外す (ないものは EINVAL)
    pub fn gem_close(&self, h: u32) -> Result<(), i64> {
        let g = self.st.get().handles.remove(&h).ok_or(-EINVAL)?;
        self.dev.drv.detach(self, &g);
        Ok(())
    }

    fn do_ioctl(&self, req: u64, arg: usize) -> Result<i64, i64> {
        // 種類が 'd' でないものは ENOTTY (Linux の drm_ioctl)
        if (req >> 8) & 0xff != 0x64 {
            return Err(-ENOTTY);
        }
        self.dev.drv.idle();
        let nr = (req & 0xff) as u32;
        let usize_ = ((req >> 16) & 0x3fff) as usize;
        const W: u8 = 1;
        const RW: u8 = 3;
        let (ksize, kdir, render_ok, master_only) = match nr {
            NR_VERSION => (64, RW, true, false),
            NR_GET_UNIQUE => (16, RW, false, false),
            NR_GEM_CLOSE => (8, W, true, false),
            NR_GET_CAP => (16, RW, true, false),
            NR_SET_CLIENT_CAP => (16, W, false, false),
            NR_GET_MAGIC => (4, 2, false, false),
            NR_AUTH_MAGIC => (4, W, false, true),
            NR_SET_MASTER | NR_DROP_MASTER => (0, 0, false, false),
            NR_MODESET_CTL => (8, W, false, false),
            NR_WAIT_VBLANK | NR_CRTC_GET_SEQUENCE | NR_CRTC_QUEUE_SEQUENCE => (24, RW, false, false),
            NR_PRIME_HANDLE_TO_FD | NR_PRIME_FD_TO_HANDLE => (12, RW, true, false),
            n if (COMMAND_BASE..COMMAND_END).contains(&n) => self.dev.drv.spec(n).ok_or(-EINVAL)?,
            // syncobj (syncobj.rs): render の口でも (DRM_RENDER_ALLOW だけ)
            n if crate::syncobj::size(n).is_some() => (crate::syncobj::size(n).unwrap_or(0), RW, true, false),
            // KMS (kms.rs): render の口では使えない
            n if n >= COMMAND_END => match crate::kms::spec(n) {
                Some((size, dir, master)) => (size, dir, false, master),
                None if self.render => return Err(-EACCES),
                None => return Err(-EINVAL),
            },
            // ほかの core の ioctl (GEM_FLINK、SET_VERSION、昔のもの ...) は render の口では使えない
            _ if self.render => return Err(-EACCES),
            _ => return Err(-EINVAL),
        };
        if !render_ok && self.render {
            return Err(-EACCES);
        }
        // DRM_AUTH のもの (PRIME)
        if matches!(nr, NR_PRIME_HANDLE_TO_FD | NR_PRIME_FD_TO_HANDLE) && !self.authenticated() {
            return Err(-EACCES);
        }
        // master だけのもの (DRM_MASTER)
        if master_only && !self.master() {
            return Err(-EACCES);
        }
        // 写すのは、ユーザーの番号とカーネルの形のどちらも、その向きのとき (Linux の drm_ioctl)
        let dir_in = req & (1 << 30) != 0 && kdir & W != 0;
        let dir_out = req & (1 << 31) != 0 && kdir & 2 != 0;
        let mut k = vec![0u8; ksize.max(usize_)];
        if dir_in && usize_ > 0 {
            crate::proc::current().pt().copy_in(&mut k[..usize_], arg).ok_or(-EFAULT)?;
        }
        let r = self.call(nr, &mut k[..ksize]);
        // 答えの形は、失敗しても書きもどす (Linux の drm_ioctl)
        if dir_out && usize_ > 0 && crate::proc::current().pt().copy_out(arg, &k[..usize_]).is_none() {
            return Err(-EFAULT);
        }
        r.map(|_| 0)
    }

    fn call(&self, nr: u32, a: &mut [u8]) -> Result<(), i64> {
        match nr {
            NR_VERSION => self.version(a),
            NR_GET_UNIQUE => {
                // unique はない (長さ 0。Linux 6.18 の virtio_gpu と nvidia-drm も同じ)
                set64(a, 0, 0);
                Ok(())
            }
            NR_GEM_CLOSE => self.gem_close(le32(a, 0)),
            NR_GET_CAP => self.get_cap(a),
            NR_SET_CLIENT_CAP => self.set_client_cap(le64(a, 0), le64(a, 8)),
            NR_GET_MAGIC => {
                // このファイルの番号 (はじめて聞いたときに決める。drm_getmagic)
                let d = self.dev.st.get();
                let m = match d.magics.iter().find(|(_, f)| **f == self.id) {
                    Some((&m, _)) => m,
                    None => {
                        let mut m = 1;
                        while d.magics.contains_key(&m) {
                            m += 1;
                        }
                        d.magics.insert(m, self.id);
                        m
                    }
                };
                set32(a, 0, m);
                Ok(())
            }
            NR_AUTH_MAGIC => {
                let d = self.dev.st.get();
                let f = d.magics.remove(&le32(a, 0)).ok_or(-EINVAL)?;
                d.authed.push(f);
                Ok(())
            }
            NR_PRIME_HANDLE_TO_FD => self.prime_export(a),
            NR_PRIME_FD_TO_HANDLE => self.prime_import(a),
            NR_SET_MASTER => self.set_master(),
            NR_DROP_MASTER => {
                self.master_perm()?;
                let d = self.dev.st.get();
                if d.master != Some(self.id) {
                    return Err(-EINVAL);
                }
                d.master = None;
                self.dev.kms.master(self.dev, false);
                Ok(())
            }
            // 昔の vblank の設定: KMS のドライバは何もしない
            NR_MODESET_CTL => Ok(()),
            // vblank はない (virtio_gpu と nvidia-drm は drm_vblank_init をしない)
            NR_WAIT_VBLANK | NR_CRTC_GET_SEQUENCE | NR_CRTC_QUEUE_SEQUENCE => Err(-EOPNOTSUPP),
            n if (COMMAND_BASE..COMMAND_END).contains(&n) => self.dev.drv.ioctl(self, n, a),
            n if crate::syncobj::size(n).is_some() => crate::syncobj::ioctl(&self.syncobjs, n, a),
            n if n >= COMMAND_END => crate::kms::ioctl(self, n, a),
            _ => Err(-EINVAL),
        }
    }

    /// SET_CLIENT_CAP (drm_setclientcap)
    fn set_client_cap(&self, cap: u64, v: u64) -> Result<(), i64> {
        let st = self.st.get();
        match cap {
            // STEREO_3D、UNIVERSAL_PLANES、ASPECT_RATIO
            1 | 2 | 4 if v > 1 => Err(-EINVAL),
            1 => {
                st.stereo = v == 1;
                Ok(())
            }
            2 => {
                st.universal = v == 1;
                Ok(())
            }
            4 => {
                st.aspect = v == 1;
                Ok(())
            }
            // ATOMIC: 0 から 2。universal planes と aspect ratio もいっしょに (Linux の drm_setclientcap。Xorg の
            // modesetting は atomic をまちがって使うので、名前が X で始まるものの 1 は断る)
            3 => {
                if crate::proc::current().comm().starts_with('X') && v == 1 {
                    return Err(-EOPNOTSUPP);
                }
                if v > 2 {
                    return Err(-EINVAL);
                }
                st.atomic = v != 0;
                st.universal = v != 0;
                st.aspect = v != 0;
                Ok(())
            }
            // WRITEBACK_CONNECTORS (aios には writeback の connector はない) と CURSOR_PLANE_HOTSPOT は atomic のときだけ
            5 | 6 if !st.atomic || v > 1 => Err(-EINVAL),
            5 => {
                st.writeback = v == 1;
                Ok(())
            }
            6 => {
                st.hotspot = v == 1;
                Ok(())
            }
            _ => Err(-EINVAL),
        }
    }

    /// master をかえてよいか (drm_master_check_perm: 前に master だったファイルを同じプロセスが、か CAP_SYS_ADMIN)
    fn master_perm(&self) -> Result<(), i64> {
        if self.st.get().was_master && crate::proc::current().tgid == self.tgid {
            return Ok(());
        }
        if !crate::cred::current().capable(crate::cred::CAP_SYS_ADMIN) {
            return Err(-EACCES);
        }
        Ok(())
    }

    /// SET_MASTER (drm_setmaster_ioctl)
    fn set_master(&self) -> Result<(), i64> {
        self.master_perm()?;
        let d = self.dev.st.get();
        if d.master == Some(self.id) {
            return Ok(());
        }
        if d.master.is_some() {
            return Err(-EBUSY);
        }
        d.master = Some(self.id);
        self.dev.kms.master(self.dev, true);
        let st = self.st.get();
        st.was_master = true;
        st.authed = true;
        Ok(())
    }

    /// DRM_AUTH: render の口か、認められた card0 のファイル
    fn authenticated(&self) -> bool {
        self.render || self.st.get().authed || self.dev.st.get().authed.contains(&self.id)
    }

    /// PRIME_HANDLE_TO_FD (drm_prime_handle): handle、flags (DRM_CLOEXEC、DRM_RDWR)、fd (答え)
    fn prime_export(&self, a: &mut [u8]) -> Result<(), i64> {
        const CLOEXEC: u32 = 0o2000000;
        const RDWR: u32 = 2;
        let flags = le32(a, 4);
        if flags & !(CLOEXEC | RDWR) != 0 {
            return Err(-EINVAL);
        }
        let gem = self.gem(le32(a, 0)).ok_or(-ENOENT)?;
        let fl = if flags & RDWR != 0 { file::O_RDWR } else { file::O_RDONLY };
        let f = file::new(Kind::Ops(Rc::new(DmaBuf { gem, name: RefCell::new(String::new()) })), fl);
        let fd = crate::proc::current().files().add(f, flags & CLOEXEC != 0, 0).ok_or(-EMFILE)?;
        set32(a, 8, fd as u32);
        Ok(())
    }

    /// PRIME_FD_TO_HANDLE: この装置の dma-buf なら、このファイルのハンドル (もうあれば同じもの)
    fn prime_import(&self, a: &mut [u8]) -> Result<(), i64> {
        let g = dma_buf(le32(a, 8) as i32)?;
        if !core::ptr::eq(g.dev, self.dev) {
            return Err(-EINVAL);
        }
        let h = match self.st.get().handles.iter().find(|(_, b)| Rc::ptr_eq(b, &g)) {
            Some((&h, _)) => h,
            None => self.new_handle(g),
        };
        set32(a, 0, h);
        Ok(())
    }

    /// 閉じた: ハンドルを外して落とす (Linux の drm_gem_release と postclose)
    fn close(&self) {
        let handles = core::mem::take(&mut self.st.get().handles);
        for g in handles.values() {
            self.dev.drv.detach(self, g);
        }
        drop(handles);
        // syncobj のハンドルを落とす (drm_syncobj_release。fd にしたものは残る)
        drop(core::mem::take(self.syncobjs.get()));
        let d = self.dev.st.get();
        let master = d.master == Some(self.id);
        if master {
            d.master = None;
        }
        d.magics.retain(|_, f| *f != self.id);
        d.authed.retain(|&f| f != self.id);
        d.open -= 1;
        let last = d.open == 0;
        // 映していた framebuffer をとめ、ユーザーの blob を消す (drm_fb_release)。最後のファイルなら、はじめの形に (drm_lastclose)
        self.dev.kms.closed(self.dev, self.id, last);
        if master {
            self.dev.kms.master(self.dev, false);
        }
        self.dev.drv.close(self);
        self.dev.drv.idle();
    }

    /// VERSION (drm_version): 版と、名前・日付・説明 (それぞれ長さと置き場)。置き場が小さければ切って、長さは本当の長さ
    fn version(&self, a: &mut [u8]) -> Result<(), i64> {
        let (name, date, desc, v) = self.dev.drv.version();
        for (i, v) in v.iter().enumerate() {
            set32(a, i * 4, *v);
        }
        let pt = crate::proc::current().pt();
        for (o, v) in [(16usize, name), (32, date), (48, desc)] {
            let (len, buf) = (le64(a, o) as usize, le64(a, o + 8) as usize);
            set64(a, o, v.len() as u64);
            if len > 0 && buf != 0 {
                pt.copy_out(buf, &v.as_bytes()[..len.min(v.len())]).ok_or(-EFAULT)?;
            }
        }
        Ok(())
    }

    /// GET_CAP (drm_getcap): はじめに 0 を入れ、core のものと KMS のもの (kms.rs の cap)。知らないものは EINVAL
    fn get_cap(&self, a: &mut [u8]) -> Result<(), i64> {
        const TIMESTAMP_MONOTONIC: u64 = 6;
        const PRIME: u64 = 5;
        const SYNCOBJ: u64 = 0x13;
        const SYNCOBJ_TIMELINE: u64 = 0x14;
        set64(a, 8, 0);
        let v = match le64(a, 0) {
            TIMESTAMP_MONOTONIC => 1,
            // DRM_PRIME_CAP_IMPORT | DRM_PRIME_CAP_EXPORT
            PRIME => 3,
            // syncobj (Linux の virtio_gpu も nvidia-drm も DRIVER_SYNCOBJ と DRIVER_SYNCOBJ_TIMELINE)
            SYNCOBJ | SYNCOBJ_TIMELINE => 1,
            c => crate::kms::cap(&self.dev.drv.kms().caps(), c)?,
        };
        set64(a, 8, v);
        Ok(())
    }
}

impl FileOps for DrmFile {
    fn describe(&self) -> String {
        if self.render { format!("/dev/dri/renderD{}", RENDER + self.dev.index) } else { format!("/dev/dri/card{}", self.dev.index) }
    }
    fn class(&self) -> usize {
        7
    }
    fn opened(&self) -> bool {
        true
    }
    fn stat(&self) -> file::Stat {
        let (mode, gid) = node(self.render);
        file::Stat::dev(crate::vfs::S_IFCHR | mode, (MAJOR as u64) << 8 | (self.dev.index + if self.render { RENDER } else { 0 }) as u64).group(gid)
    }
    fn mount(&self) -> (u64, bool) {
        file::dev_mount(&self.describe())
    }
    fn stream(&self) -> bool {
        true
    }
    /// KMS のできごと (drm_read)
    fn read(&self, dst: &mut [u8], nonblock: bool) -> Result<usize, i64> {
        self.events.read(dst, nonblock)
    }
    fn write(&self, _src: &[u8], _nonblock: bool) -> Result<usize, i64> {
        Err(-EINVAL)
    }
    fn pollable(&self) -> bool {
        true
    }
    /// できごとがあれば読める (drm_poll: POLLIN だけ)
    fn readiness(&self) -> (bool, bool, bool) {
        (!self.events.st.get().q.is_empty(), false, false)
    }
    fn event_gen(&self) -> u64 {
        self.events.st.get().gen_
    }
    fn poll_keys(&self) -> Option<Vec<usize>> {
        Some(vec![self.events.chan()])
    }
    fn ioctl(&self, req: u64, arg: usize, _nonblock: bool) -> Option<Result<i64, i64>> {
        Some(self.do_ioctl(req, arg))
    }
    /// GEM をそのまま (オフセットは MAP の答え。大きさは GEM より大きくできない: Linux の drm_gem_mmap)
    fn mmap(&self, fr: &FileRef, off: usize, len: usize, _prot: u64) -> Option<Result<crate::vm::Backing, i64>> {
        let g = self.st.get().handles.values().find(|g| g.off.get() == off as u64 && off != 0).cloned();
        Some(g.filter(|g| len <= crate::vm::pg_up(g.size)).ok_or(-EINVAL).and_then(|g| g.map(0, fr)))
    }
    fn release(&self) {
        self.close();
    }
}

/// dma-buf (PRIME_HANDLE_TO_FD の fd: Linux の dma_buf)。GEM を mmap で見せ、lseek の SEEK_END で大きさ
pub struct DmaBuf {
    gem: Rc<Gem>,
    /// DMA_BUF_SET_NAME の名前 (/proc/PID/fdinfo の name)
    name: RefCell<String>,
}

impl FileOps for DmaBuf {
    fn describe(&self) -> String {
        "/dmabuf:".into()
    }
    fn seekable(&self) -> bool {
        true
    }
    fn size(&self) -> Option<i64> {
        Some(self.gem.size as i64)
    }
    fn read_at(&self, _pos: usize, _dst: &mut [u8]) -> Result<usize, i64> {
        Err(-EINVAL)
    }
    fn write_at(&self, _pos: usize, _src: &[u8]) -> Result<usize, i64> {
        Err(-EINVAL)
    }
    fn fdinfo(&self) -> String {
        format!("size:\t{}\ncount:\t1\nexp_name:\t{}\nname:\t{}\n", self.gem.size, self.gem.dev.drv.version().0, self.name.borrow())
    }
    fn pollable(&self) -> bool {
        true
    }
    /// 命令はみな終わっているので、いつも読み書きできる (暗黙の fence を待たない)
    fn readiness(&self) -> (bool, bool, bool) {
        (true, true, false)
    }
    fn poll_keys(&self) -> Option<Vec<usize>> {
        Some(vec![])
    }
    fn ioctl(&self, req: u64, arg: usize, _nonblock: bool) -> Option<Result<i64, i64>> {
        const SYNC: u64 = 0x4008_6200;
        const SET_NAME_A: u64 = 0x4004_6201;
        const SET_NAME_B: u64 = 0x4008_6201;
        Some((|| match req {
            // DMA_BUF_IOCTL_SYNC: flags は READ / WRITE (どちらか要る) と END だけ
            SYNC => {
                let mut b = [0u8; 8];
                crate::proc::current().pt().copy_in(&mut b, arg).ok_or(-EFAULT)?;
                let f = u64::from_le_bytes(b);
                if f & !7 != 0 || f & 3 == 0 {
                    return Err(-EINVAL);
                }
                Ok(0)
            }
            SET_NAME_A | SET_NAME_B => {
                let n = crate::proc::current().pt().copy_in_str(arg, 32).ok_or(-EFAULT)?;
                *self.name.borrow_mut() = String::from_utf8_lossy(&n).into_owned();
                Ok(0)
            }
            _ => Err(-ENOTTY),
        })())
    }
    /// GEM をそのまま (dma_buf_mmap: 大きさをこえれば EINVAL)
    fn mmap(&self, fr: &FileRef, off: usize, len: usize, _prot: u64) -> Option<Result<crate::vm::Backing, i64>> {
        let ok = off.checked_add(len).is_some_and(|e| e <= crate::vm::pg_up(self.gem.size));
        Some(if ok { self.gem.map(off, fr) } else { Err(-EINVAL) })
    }
}

/// fd の dma-buf の GEM (ない fd は EBADF、dma-buf でなければ EINVAL)
pub fn dma_buf(fd: i32) -> Result<Rc<Gem>, i64> {
    let f = if fd < 0 { None } else { crate::proc::current().files().get(fd as u64).cloned() }.ok_or(-EBADF)?;
    let d = f.borrow().kind.ops::<DmaBuf>().ok_or(-EINVAL)?;
    Ok(d.gem.clone())
}

/// 終わりの印 (Linux の sync_file: anon_inode:sync_file)
pub struct SyncFile {
    /// 中の fence (sync_file_get_fence が返すもの)
    fence: Fence,
    /// MERGE でつけた名前 (Linux の user_name。なければ fence から作る)
    name: String,
}

/// fd の sync_file の fence (sync_file_get_fence)。sync_file でなければ None
pub fn sync_file_fence(fd: i32) -> Option<Fence> {
    let f = if fd < 0 { None } else { crate::proc::current().files().get(fd as u64).cloned() }?;
    f.borrow().kind.ops::<SyncFile>().map(|s| s.fence.clone())
}

/// fence の sync_file を開いて fd を返す (O_CLOEXEC: Linux の sync_file_create と get_unused_fd_flags)
pub fn sync_file_fd(fence: Fence) -> Result<usize, i64> {
    let f = file::new(Kind::Ops(Rc::new(SyncFile { fence, name: String::new() })), file::O_RDONLY);
    crate::proc::current().files().add(f, true, 0).ok_or(-EMFILE)
}

impl SyncFile {
    fn do_ioctl(&self, req: u64, arg: usize) -> Result<i64, i64> {
        const SYNC_IOC_MERGE: u64 = 0xc030_3e03;
        const SYNC_IOC_FILE_INFO: u64 = 0xc038_3e04;
        const SYNC_IOC_SET_DEADLINE: u64 = 0x4010_3e05;
        let me = crate::proc::current();
        match req {
            SYNC_IOC_MERGE => {
                // sync_merge_data: name[32], fd2, fence (答え), flags, pad
                let mut m = [0u8; 48];
                me.pt().copy_in(&mut m, arg).ok_or(-EFAULT)?;
                if le32(&m, 40) != 0 || le32(&m, 44) != 0 {
                    return Err(-EINVAL);
                }
                let f2 = me.files().get(le32(&m, 32) as u64).cloned().ok_or(-EBADF)?;
                let other = f2.borrow().kind.ops::<SyncFile>().ok_or(-EINVAL)?;
                let merged = Fence::merged(&[self.fence.clone(), other.fence.clone()]);
                let n = m[..32].iter().position(|&c| c == 0).unwrap_or(31).min(31);
                let sf = SyncFile { fence: merged, name: String::from_utf8_lossy(&m[..n]).into_owned() };
                let fd = me.files().add(file::new(Kind::Ops(Rc::new(sf)), file::O_RDONLY), true, 0).ok_or(-EMFILE)?;
                set32(&mut m, 36, fd as u32);
                if me.pt().copy_out(arg, &m).is_none() {
                    drop(me.files().set(fd, None));
                    return Err(-EFAULT);
                }
                Ok(0)
            }
            SYNC_IOC_FILE_INFO => {
                // sync_file_info: name[32], status, flags, num_fences, pad, sync_fence_info (置き場)
                let mut i = [0u8; 56];
                me.pt().copy_in(&mut i, arg).ok_or(-EFAULT)?;
                if le32(&i, 36) != 0 || le32(&i, 44) != 0 {
                    return Err(-EINVAL);
                }
                let (want, buf) = (le32(&i, 40) as usize, le64(&i, 48) as usize);
                let fence = &self.fence;
                // 置き場がなければ、全体の status を聞く (dma_fence_get_status: timeline の点にも印が立つ)
                let mut status = if want == 0 { fence.status() } else { 1 };
                let leaves = fence.leaves();
                let name = if self.name.is_empty() { fence.name() } else { self.name.clone() };
                i[..32].fill(0);
                i[..name.len().min(31)].copy_from_slice(&name.as_bytes()[..name.len().min(31)]);
                if want > 0 {
                    if want < leaves.len() {
                        return Err(-EINVAL);
                    }
                    // sync_fence_info: obj_name[32], driver_name[32], status, flags, timestamp_ns
                    let mut out = Vec::with_capacity(leaves.len() * 80);
                    for l in &leaves {
                        let (obj, drv) = l.names();
                        let mut e = [0u8; 80];
                        e[..obj.len().min(31)].copy_from_slice(&obj.as_bytes()[..obj.len().min(31)]);
                        e[32..32 + drv.len()].copy_from_slice(drv.as_bytes());
                        let st = l.status();
                        if status > 0 {
                            status = st;
                        }
                        set32(&mut e, 64, st as u32);
                        set64(&mut e, 72, l.ts());
                        out.extend_from_slice(&e);
                    }
                    me.pt().copy_out(buf, &out).ok_or(-EFAULT)?;
                }
                set32(&mut i, 32, status as u32);
                set32(&mut i, 40, leaves.len() as u32);
                me.pt().copy_out(arg, &i).ok_or(-EFAULT)?;
                Ok(0)
            }
            SYNC_IOC_SET_DEADLINE => Ok(0),
            _ => Err(-ENOTTY),
        }
    }
}

impl FileOps for SyncFile {
    fn describe(&self) -> String {
        "anon_inode:sync_file".into()
    }
    fn pollable(&self) -> bool {
        true
    }
    /// 終われば読める (POLLIN)。終わったかを聞くので、timeline の点にも印が立つ (sync_file_poll)
    fn readiness(&self) -> (bool, bool, bool) {
        (self.fence.done(), false, false)
    }
    fn poll_keys(&self) -> Option<Vec<usize>> {
        Some(self.fence.keys())
    }
    fn ioctl(&self, req: u64, arg: usize, _nonblock: bool) -> Option<Result<i64, i64>> {
        Some(self.do_ioctl(req, arg))
    }
}
