// NVIDIA の DRM (Linux の nvidia-drm: kernel-open/nvidia-drm): /dev/dri の、NVIDIA の GPU だけの部分。どの GPU でも同じところは
// drm.rs、kms.rs、syncobj.rs。画面の部品 NVKMS の、カーネルの中の人むけの口 (KAPI) は kernel/nvidia/drm.c の aios_nv_drm_* で呼ぶ。
// KAPI はどれも眠るので、大きなロックを放して (unlocked)。
//   GEM           GPU のメモリ 1 つ (Mem)。Vulkan は RM で作ったメモリを IMPORT_NVKMS_MEMORY で GEM にして、dma-buf で渡す。受けた
//                 ほうは EXPORT_NVKMS_MEMORY で RM のメモリにもどす。写すのは BAR1 (GPU のメモリ) か RAM のページ
//   画面          head が crtc 1 つで、primary、cursor、overlay の plane を持つ。モードは NVKMS がモニターの EDID から決めたもの。
//                 映しかえた知らせ (flip) は plane ごとに来る
//   待つもの      semaphore surface: 64 ビットの数がならぶ GPU のメモリで、GPU と CPU がふやし、ある値になったら知らせが来る。
//                 Vulkan の timeline はこれ。fence に (SEMSURF_FENCE_CREATE、EXPORT_TO_SYNCOBJ_POINT)、逆に fence が終わったら値を
//                 進める (SEMSURF_FENCE_WAIT) こともできる。画面の IN_FENCE は、GPU が映す前に見る別の印 (display semaphore) で
// 番号 (オブジェクトもプロパティも) は Linux とちがう (Linux も作った順でかわる)。
// まだ: 色の表 (gamma、CTM、NV_* のプロパティ)、HDR、HDCP、ほかのプロセスに画面を貸す GRANT_PERMISSIONS、昔の PRIME の fence と
// dma-buf につける fence (SEMSURF_FENCE_ATTACH)、ユーザーのメモリの GEM (どれも EOPNOTSUPP)
use crate::cell::{Bkl, RefCell};
use crate::drm::{Device, DrmFile, Gem, GemObj, Spec, le32, le64, set32, set64, sync_file_fd, sync_file_fence};
use crate::edid::{self, Mode};
use crate::kms::{self, Caps, Connector, Encoder, Fb, Kms, P_BITMASK, P_ENUM, P_IMMUTABLE, P_RANGE, PLANE_PROPS, Plane, Prop, State, extra};
use crate::memlayout::PGSIZE;
use crate::nvidia::{MapPages, Timer, aios_nv_flush, aios_nv_queue, aios_nv_ram, aios_nv_timer_set, locked};
use crate::smp::unlocked;
use crate::syncobj::{self, Fence, Pend};
use alloc::boxed::Box;
use alloc::rc::{Rc, Weak};
use alloc::vec;
use alloc::vec::Vec;
use core::any::Any;
use core::cell::Cell;
use core::ffi::{c_int, c_void};
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, Ordering::*};

const ENOENT: i64 = 2;
const EAGAIN: i64 = 11;
const ENOMEM: i64 = 12;
const ENODEV: i64 = 19;
const EINVAL: i64 = 22;
const EOPNOTSUPP: i64 = 95;
const ETIMEDOUT: i32 = 110;

// ---- kernel/nvidia/drm.c (形は aios.h) ----

const LAYERS: usize = 8;
const HEADS: usize = 4;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct LayerCaps {
    formats: u64,
    blend: u32,
    rotate: u32,
}

#[repr(C)]
#[derive(Default)]
struct GpuCaps {
    gpu: u32,
    heads: u32,
    size: [u32; 4],
    cursor: u32,
    cursor_blend: u32,
    pitch: u32,
    vidmem: u32,
    kind: u32,
    sems: u32,
    cursor_formats: u64,
    sem_stride: u64,
    sem_max: u64,
    layers: [u32; HEADS],
    layer: [LayerCaps; LAYERS],
}

#[repr(C)]
struct Display {
    handle: u32,
    heads: u32,
    index: u32,
    connector: u32,
    encoder: u32,
    path: [u8; 64],
}

#[repr(C)]
#[derive(Default)]
struct Monitor {
    connected: u32,
    vrr: u32,
    width: u32,
    height: u32,
    edid: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct CMode {
    clock: u32,
    hz: u32,
    h: [u32; 5],
    v: [u32; 4],
    flags: u32,
    name: [u8; 32],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Layer {
    surface: *mut c_void,
    src: [u32; 4],
    dst: [i32; 4],
    rotate: u32,
    blend: u32,
    alpha: u32,
    space: u32,
    full: u32,
    yuv: u32,
    tear: u32,
    touched: u32,
    sem: i32,
    pad: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Head {
    active: u32,
    vrr: u32,
    displays: u32,
    display: [u32; 4],
    pad: u32,
    mode: CMode,
    cursor: Layer,
    layer: [Layer; LAYERS],
}

#[repr(C)]
struct SurfaceArgs {
    mem: [*mut c_void; 3],
    offset: [u32; 3],
    pitch: [u32; 3],
    w: u32,
    h: u32,
    format: u32,
    explicit: u32,
    modifier: u64,
}

type Job = extern "C" fn(*mut c_void);

// MapPages は C のほうでは中を見ない
#[allow(improper_ctypes)]
unsafe extern "C" {
    fn aios_nv_drm_start(bdf: u32, data: *const c_void, c: *mut GpuCaps) -> *mut c_void;
    fn aios_nv_drm_listen(d: *mut c_void) -> c_int;
    fn aios_nv_drm_stop(d: *mut c_void);
    fn aios_nv_drm_own(d: *mut c_void, on: c_int) -> c_int;
    fn aios_nv_drm_crc(d: *mut c_void, head: u32, v: *mut [u32; 6]) -> c_int;
    fn aios_nv_drm_format(i: u32) -> u32;
    fn aios_nv_drm_displays(d: *mut c_void, h: *mut u32, n: u32) -> u32;
    fn aios_nv_drm_display(d: *mut c_void, h: u32, o: *mut Display) -> c_int;
    fn aios_nv_drm_detect(d: *mut c_void, h: u32, m: *mut Monitor, edid: *mut u8) -> c_int;
    fn aios_nv_drm_mode(d: *mut c_void, h: u32, i: u32, m: *mut CMode) -> c_int;
    fn aios_nv_drm_mode_ok(d: *mut c_void, h: u32, m: *const CMode) -> c_int;
    fn aios_nv_drm_alloc(d: *mut c_void, size: u64, flags: u32, compressible: *mut u8) -> *mut c_void;
    fn aios_nv_drm_import(d: *mut c_void, size: u64, p: u64, n: u64) -> *mut c_void;
    fn aios_nv_drm_export(d: *mut c_void, m: *mut c_void, p: u64, n: u64) -> c_int;
    fn aios_nv_drm_free(d: *mut c_void, m: *mut c_void);
    fn aios_nv_drm_is_vidmem(m: *mut c_void) -> c_int;
    fn aios_nv_drm_map(d: *mut c_void, m: *mut c_void) -> u64;
    fn aios_nv_drm_unmap(d: *mut c_void, m: *mut c_void, pa: u64);
    fn aios_nv_drm_pages(d: *mut c_void, m: *mut c_void, ctx: *mut MapPages) -> c_int;
    fn aios_nv_drm_surface(d: *mut c_void, s: *const SurfaceArgs) -> *mut c_void;
    fn aios_nv_drm_free_surface(d: *mut c_void, s: *mut c_void);
    fn aios_nv_drm_commit(d: *mut c_void, heads: u32, n: *const Head, o: *const Head, commit: c_int) -> c_int;
    fn aios_nv_drm_display_sem(d: *mut c_void, i: u32, op: c_int) -> c_int;
    fn aios_nv_drm_sem_import(d: *mut c_void, p: u64, n: u64, map: *mut *const u8, max: *mut *const u8, size: *mut u64) -> *mut c_void;
    fn aios_nv_drm_sem_free(d: *mut c_void, s: *mut c_void);
    fn aios_nv_drm_sem_wait(d: *mut c_void, s: *mut c_void, f: Option<Job>, data: *mut c_void, index: u64, wait: u64, next: u64, h: *mut *mut c_void) -> c_int;
    fn aios_nv_drm_sem_unwait(d: *mut c_void, s: *mut c_void, index: u64, wait: u64, h: *mut c_void) -> c_int;
}

const ALLOC_TILED: u32 = 1;
const ALLOC_OFFSCREEN: u32 = 2;
const ALLOC_UNCACHED: u32 = 4;
const ALLOC_VIDMEM: u32 = 8;

/// 仕事の列 (aios.h の AIOS_NV_Q_*)。DRM は眠って待つもの (片づけ、モニターを見なおす)、FENCE は待たないもの。映しおわった
/// 知らせは KMS の列で来るので、どちらもそこではしない
const Q_DRM: u32 = 6;
const Q_FENCE: u32 = 7;

/// v を持って f を、列 q のスレッドで (大きなロックなしで)
fn later<T>(q: u32, f: Job, v: T) {
    aios_nv_queue(q, f, Box::into_raw(Box::new(v)) as *mut c_void);
}

/// later の持っていたもの
unsafe fn taken<T>(p: *mut c_void) -> T {
    // SAFETY: later の Box で、1 度だけ
    *unsafe { Box::from_raw(p as *mut T) }
}

// ---- GPU ----

struct Nv {
    /// KAPI の装置
    d: *mut c_void,
    caps: GpuCaps,
    pci: usize,
    dev: Cell<Option<&'static Device>>,
    /// encoder ごとの出口 (KAPI の display)
    displays: Vec<u32>,
    /// plane ごとの (head, layer の番号。カーソルは None)
    planes: RefCell<Vec<(usize, Option<usize>)>>,
    /// 次にためす display semaphore
    sem: Cell<u32>,
    /// ファイルの番号 (GET_DRM_FILE_UNIQUE_ID)
    opens: Cell<u64>,
    /// モニターを見なおす仕事が、もう列にある
    seen: AtomicBool,
    /// GPU を止めるところ: もう開けないし、できごとも見ない
    gone: Cell<bool>,
}

struct Driver(&'static Nv);

/// 動いている画面の装置
static ALL: Bkl<Vec<&'static Nv>> = Bkl::new(Vec::new());

const COLOR_ENCODING: u32 = 40;
const COLOR_RANGE: u32 = 41;
const ALPHA: u32 = 42;
const BLEND: u32 = 43;
const ROTATION: u32 = 44;
const VRR_CAPABLE: u32 = 45;
/// オブジェクトの番号の始まり
const FIRST_ID: u32 = 64;

/// いちばん多い出口 (nvidia-drm の NVKMS_KAPI_MAX_CONNECTORS の 2 倍: DP は 2 つずつ)
const MAX_DISPLAYS: usize = 32;

/// 動きだした GPU (PCI の i 番目) の画面を /dev/dri に (大きなロックなしで)
pub fn start(i: usize, p: &crate::pci::Dev) {
    let bdf = (p.bus as u32) << 8 | (p.slot as u32) << 3 | p.func as u32;
    // できごとの行き先は、装置より先に決める
    let home: &'static Cell<Option<&'static Nv>> = Box::leak(Box::new(Cell::new(None)));
    let mut caps = GpuCaps::default();
    // SAFETY: caps は aios.h の形
    let d = unsafe { aios_nv_drm_start(bdf, home as *const _ as *const c_void, &mut caps) };
    if d.is_null() {
        return println!("nvidia-drm: {}: no display engine", p.name());
    }
    caps.heads = caps.heads.min(HEADS as u32);
    let mut h = [0u32; MAX_DISPLAYS];
    let n = unsafe { aios_nv_drm_displays(d, h.as_mut_ptr(), h.len() as u32) } as usize;
    let shown: Vec<Display> = h[..n]
        .iter()
        .filter_map(|&h| {
            let mut o = Display { handle: 0, heads: 0, index: 0, connector: 0, encoder: 0, path: [0; 64] };
            (unsafe { aios_nv_drm_display(d, h, &mut o) } != 0).then_some(o)
        })
        .collect();
    let nv: &'static Nv = Box::leak(Box::new(Nv {
        d,
        caps,
        pci: i,
        dev: Cell::new(None),
        displays: shown.iter().map(|o| o.handle).collect(),
        planes: RefCell::new(Vec::new()),
        sem: Cell::new(0),
        opens: Cell::new(0),
        seen: AtomicBool::new(false),
        gone: Cell::new(false),
    }));
    let dev = locked(|| {
        crate::fbcon::off("nvidia-drm");
        let dev = crate::drm::add(Box::new(Driver(nv)), |dev| nv.modeset_init(dev, &shown));
        nv.dev.set(Some(dev));
        home.set(Some(nv));
        ALL.get().push(nv);
        dev
    });
    if unsafe { aios_nv_drm_listen(d) } == 0 {
        println!("nvidia-drm: no display events");
    }
    locked(|| nv.detect_all());
    println!("drm: /dev/dri/card{} and renderD{} (nvidia-drm: {} heads, {} connectors)", dev.index, 128 + dev.index, nv.caps.heads, shown.len());
}

/// 電源を切る前と起こしなおす前に: これからはだれも開けなくして、開いているファイルの数を返す
pub fn shut() -> u32 {
    locked(|| {
        let opens = |nv: &&'static Nv| {
            nv.gone.set(true);
            nv.dev.get().map_or(0, |dev| dev.opens())
        };
        ALL.get().iter().map(opens).sum()
    })
}

/// 画面の装置を返す (nv_drm_dev_unload)。shut が 0 で、列の仕事もみな終わってから、大きなロックなしで
pub fn stop() {
    for nv in locked(|| core::mem::take(ALL.get())) {
        // SAFETY: start の d で、使う人はもういない
        unsafe { aios_nv_drm_stop(nv.d) };
    }
}

/// NVKMS の知らせ (KMS の列のスレッドから、大きなロックなしで。ここから KAPI は呼べない)
#[unsafe(no_mangle)]
extern "C" fn aios_nv_drm_event(home: *const Cell<Option<&'static Nv>>, what: u32, v: u32) {
    locked(|| {
        // SAFETY: start の home で、ずっとある
        let Some((nv, dev)) = unsafe { &*home }.get().filter(|nv| !nv.gone.get()).and_then(|nv| Some((nv, nv.dev.get()?))) else { return };
        if what == 0 {
            dev.kms.flip_done(v as usize);
        } else if !nv.seen.swap(true, AcqRel) {
            aios_nv_queue(Q_DRM, detect_job, nv as *const Nv as *mut c_void);
        }
    });
}

extern "C" fn detect_job(nv: *mut c_void) {
    // SAFETY: start の Box::leak
    let nv = unsafe { &*(nv as *const Nv) };
    nv.seen.store(false, Release);
    locked(|| nv.detect_all());
}

extern "C" fn work_job(dev: *mut c_void) {
    // SAFETY: drm::add の Box::leak
    let dev: &'static Device = unsafe { &*(dev as *const Device) };
    locked(|| dev.kms.work());
}

/// NVIDIA_BLOCK_LINEAR_2D(0, 1, g, k, h) (drm_fourcc.h)
fn block_linear(kind: u32, h: u64) -> u64 {
    let generation = if kind == 6 { 2 } else { 0 };
    3 << 56 | 0x10 | h | (kind as u64) << 12 | generation << 20 | 1 << 22
}

impl Nv {
    fn detect_all(&self) {
        if let Some(dev) = self.dev.get() {
            dev.kms.with(|k| (0..k.conns.len()).for_each(|c| kms::Driver::detect(self, k, c)));
        }
    }

    /// plane、crtc、encoder、connector (nv_drm_enumerate_crtcs_and_planes と nv_drm_enumerate_encoders_and_connectors の順に)
    fn modeset_init(&self, dev: &'static Device, shown: &[Display]) -> Kms {
        let c = &self.caps;
        let formats = |mask: u64| (0..64).filter(|i| mask >> i & 1 != 0).map(|i| unsafe { aios_nv_drm_format(i) }).filter(|&f| f != 0).collect::<Vec<u32>>();
        let tiled: Vec<u64> = (0..6).map(|i| block_linear(c.kind, 5 - i)).chain([0]).collect();
        let mut k = Kms::new(dev, ((c.size[0], c.size[0]), (c.size[2], c.size[2])), Box::leak(props(c).into_boxed_slice()));
        let mut id = FIRST_ID;
        let mut next = || {
            id += 1;
            id - 1
        };
        let plane = |k: &mut Kms, head: usize, layer: Option<usize>, next: &mut dyn FnMut() -> u32| {
            let (kind, cap) = match layer {
                Some(i) => (if i == 0 { kms::PRIMARY } else { kms::OVERLAY }, c.layer[i]),
                None => (kms::CURSOR, LayerCaps { formats: c.cursor_formats, blend: c.cursor_blend, rotate: 1 }),
            };
            let formats = formats(cap.formats);
            let modifiers = if layer.is_some() { tiled.clone() } else { vec![0] };
            let id = next();
            let in_formats = k.keep_blob(next(), &kms::in_formats(&formats, &modifiers));
            let mut more = vec![(COLOR_ENCODING, 1), (COLOR_RANGE, 1)];
            if cap.blend != 0 {
                more.extend([(ALPHA, 0xffff), (BLEND, 0)]);
            }
            if cap.rotate != 1 {
                more.push((ROTATION, 1));
            }
            let props = PLANE_PROPS.into_iter().chain([kms::IN_FORMATS]).chain(more.iter().map(|p| p.0)).collect();
            self.planes.borrow_mut().push((head, layer));
            k.add_plane(Plane { id, kind, crtcs: 1 << head, formats, modifiers, in_formats, props }, more)
        };
        for head in 0..c.heads as usize {
            let primary = plane(&mut k, head, Some(0), &mut next);
            let cursor = (c.cursor_formats != 0).then(|| plane(&mut k, head, None, &mut next));
            k.add_crtc(next(), primary, cursor, &[], vec![(kms::VRR_ENABLED, 0)]);
            for i in 1..(c.layers[head] as usize).min(LAYERS) {
                plane(&mut k, head, Some(i), &mut next);
            }
        }
        // 同じ口 (形、番号、DP の道) の出口は、1 つの connector に
        let mut conns: Vec<(usize, Vec<usize>)> = Vec::new();
        for (i, o) in shown.iter().enumerate() {
            k.add_enc(Encoder { id: next(), typ: o.encoder, crtcs: o.heads, clones: 0 });
            let same = |p: &Display| (p.index, p.connector, p.path) == (o.index, o.connector, o.path);
            match conns.iter_mut().find(|c| same(&shown[c.0])) {
                Some(c) => c.1.push(i),
                None => conns.push((i, vec![i])),
            }
        }
        let mut numbers: Vec<u32> = Vec::new();
        for (i, encs) in conns {
            let typ = shown[i].connector;
            numbers.push(typ);
            let type_id = numbers.iter().filter(|&&t| t == typ).count() as u32;
            let props = vec![kms::EDID, kms::DPMS, kms::LINK_STATUS, kms::NON_DESKTOP, kms::TILE, kms::CRTC_ID, VRR_CAPABLE];
            let conn = Connector { id: next(), typ, type_id, enc: encs[0], encs, connected: false, mm: (0, 0), modes: Vec::new(), edid: 0, props };
            k.add_conn(conn, vec![(VRR_CAPABLE, 0)]);
        }
        k
    }

    /// KAPI に渡す head ごとの形。touched は、このコミットで変わる plane (ビット)
    fn heads(&self, k: &Kms, s: &State, touched: u64) -> Vec<Head> {
        let none = Layer { surface: null_mut(), src: [0; 4], dst: [0; 4], rotate: 1, blend: OPAQUE, alpha: 0xffff, space: 1, full: 1, yuv: 0, tear: 0, touched: 0, sem: -1, pad: 0 };
        let mut v = vec![Head { active: 0, vrr: 0, displays: 0, display: [0; 4], pad: 0, mode: CMode::default(), cursor: none, layer: [none; LAYERS] }; HEADS];
        for (i, c) in s.crtcs.iter().enumerate() {
            let h = &mut v[i];
            (h.active, h.vrr) = (c.active as u32, extra(&c.extra, kms::VRR_ENABLED).unwrap_or(0) as u32);
            h.mode = c.mode.as_ref().map(to_c).unwrap_or_default();
            for j in (0..k.conns.len()).filter(|&j| s.conns[j].crtc == k.crtcs[i].id) {
                if let Some(d) = h.display.get_mut(h.displays as usize) {
                    *d = self.displays[k.conns[j].enc];
                }
                h.displays += 1;
            }
        }
        for (i, (p, &(head, layer))) in s.planes.iter().zip(&*self.planes.borrow()).enumerate() {
            let l = match layer {
                Some(n) => &mut v[head].layer[n],
                None => &mut v[head].cursor,
            };
            l.touched = (touched >> i & 1) as u32;
            let Some(fb) = k.fbs.get(&p.fb) else { continue };
            let get = |prop, or| extra(&p.extra, prop).map_or(or, |v| v as u32);
            *l = Layer {
                surface: surface(fb),
                src: p.src.map(|v| v >> 16),
                dst: [p.dst.0, p.dst.1, p.dst.2 as i32, p.dst.3 as i32],
                rotate: get(ROTATION, 1),
                blend: get(BLEND, OPAQUE),
                alpha: get(ALPHA, 0xffff),
                space: get(COLOR_ENCODING, 1),
                full: get(COLOR_RANGE, 1),
                yuv: yuv(fb.format) as u32,
                tear: (s.tear && layer == Some(0)) as u32,
                ..*l
            };
        }
        v
    }

    fn apply(&self, heads: u32, new: &[Head], old: &[Head], commit: bool) -> Result<(), i64> {
        if heads == 0 {
            return Ok(());
        }
        // SAFETY: どちらも HEADS 個
        let ok = unlocked(|| unsafe { aios_nv_drm_commit(self.d, heads, new.as_ptr(), old.as_ptr(), commit as c_int) });
        if ok != 0 { Ok(()) } else { Err(-EINVAL) }
    }

    /// このコミットで変わる plane。カーソルの絵だけを変えるなら、その crtc の plane もみな (nv_drm_atomic_check: GPU がまだ
    /// 見ているカーソルの絵を返さないように)
    fn touched(&self, k: &Kms, s: &State) -> u64 {
        let mine = |i: &usize| s.p_in >> i & 1 != 0;
        let only = (0..k.planes.len()).filter(mine).all(|i| k.planes[i].kind == kms::CURSOR);
        if !only || !(0..k.planes.len()).filter(mine).any(|i| s.planes[i].fb != k.st.planes[i].fb) {
            return s.p_in;
        }
        let on = |p: &kms::PlaneSt| k.crtc_at(p.crtc).is_some_and(|c| s.c_in >> c & 1 != 0);
        k.st.planes.iter().enumerate().filter(|(_, p)| on(p)).fold(s.p_in, |m, (i, _)| m | 1 << i)
    }

    fn crtc(&self, id: u32) -> Result<u32, i64> {
        let dev = self.dev.get().ok_or(-ENODEV)?;
        dev.kms.with(|k| k.crtc_at(id)).flatten().map(|c| c as u32).ok_or(-ENOENT)
    }

    fn crc(&self, crtc: u32) -> Result<[u32; 6], i64> {
        let head = self.crtc(crtc)?;
        let mut v = [0; 6];
        if unlocked(|| unsafe { aios_nv_drm_crc(self.d, head, &mut v) }) == 0 { Err(-ENODEV) } else { Ok(v) }
    }
}

/// 透けない (pixel blend mode の None とはちがい、プロパティのない plane のもの: aios.h の AIOS_DRM_OPAQUE)
const OPAQUE: u32 = 3;

fn props(c: &GpuCaps) -> Vec<Prop> {
    let turns = c.layer.iter().fold(0, |m, l| m | l.rotate);
    let all = [(0, "rotate-0"), (1, "rotate-90"), (2, "rotate-180"), (3, "rotate-270"), (4, "reflect-x"), (5, "reflect-y")];
    let bits: Vec<(u64, &'static str)> = all.into_iter().filter(|&(b, _)| if b < 4 { turns >> b & 1 != 0 } else { turns >> 12 & 1 != 0 }).collect();
    let values: Vec<u64> = bits.iter().map(|b| b.0).collect();
    let spaces = &[(0, "ITU-R BT.601 YCbCr"), (1, "ITU-R BT.709 YCbCr"), (2, "ITU-R BT.2020 YCbCr")];
    vec![
        Prop { id: COLOR_ENCODING, name: "COLOR_ENCODING", flags: P_ENUM, values: &[0, 1, 2], enums: spaces },
        Prop { id: COLOR_RANGE, name: "COLOR_RANGE", flags: P_ENUM, values: &[0, 1], enums: &[(0, "YCbCr limited range"), (1, "YCbCr full range")] },
        Prop { id: ALPHA, name: "alpha", flags: P_RANGE, values: &[0, 0xffff], enums: &[] },
        Prop { id: BLEND, name: "pixel blend mode", flags: P_ENUM, values: &[2, 0, 1], enums: &[(2, "None"), (0, "Pre-multiplied"), (1, "Coverage")] },
        Prop { id: ROTATION, name: "rotation", flags: P_BITMASK, values: values.leak(), enums: bits.leak() },
        Prop { id: VRR_CAPABLE, name: "vrr_capable", flags: P_RANGE | P_IMMUTABLE, values: &[0, 1], enums: &[] },
    ]
}

/// YCbCr の形か
fn yuv(format: u32) -> bool {
    let f = format.to_le_bytes();
    f[..2] == *b"NV" || f[0] == b'P' || &f == b"YUYV" || &f == b"UYVY"
}

fn to_c(m: &Mode) -> CMode {
    let mut name = [0; 32];
    let n = m.name();
    let k = n.len().min(31);
    name[..k].copy_from_slice(&n.as_bytes()[..k]);
    CMode {
        clock: m.clock,
        hz: m.vrefresh(),
        h: [m.hd, m.hss, m.hse, m.ht, m.hsk].map(u32::from),
        v: [m.vd, m.vss, m.vse, m.vt].map(u32::from),
        flags: m.flags & 0x3f,
        name,
    }
}

fn from_c(m: &CMode, best: bool) -> Mode {
    let [hd, hss, hse, ht, hsk] = m.h.map(|v| v as u16);
    let [vd, vss, vse, vt] = m.v.map(|v| v as u16);
    Mode { clock: m.clock, hd, hss, hse, ht, hsk, vd, vss, vse, vt, vs: 0, flags: m.flags, typ: if best { edid::TYPE_PREFERRED } else { 0 }, ar: 0 }
}

// ---- メモリ (GEM) ----

/// GEM の中身: KAPI のメモリ
struct Mem {
    d: *mut c_void,
    h: *mut c_void,
    vidmem: bool,
    size: usize,
    /// 写すページ (はじめて写すときに) と、GPU のメモリならその番地
    map: RefCell<Option<(Rc<Vec<*mut u8>>, u64)>>,
}

/// もうだれも持っていないメモリ: KAPI の (装置、メモリ、写しの番地)
struct Gone(*mut c_void, *mut c_void, u64);

extern "C" fn free_job(p: *mut c_void) {
    // SAFETY: Mem の drop のもの
    unsafe {
        let Gone(d, m, pa) = taken(p);
        if pa != 0 {
            aios_nv_drm_unmap(d, m, pa);
        }
        aios_nv_drm_free(d, m);
    }
}

impl Drop for Mem {
    fn drop(&mut self) {
        later(Q_DRM, free_job, Gone(self.d, self.h, self.map.get_mut().as_ref().map_or(0, |m| m.1)));
    }
}

impl Mem {
    fn new(nv: &Nv, dev: &'static Device, h: *mut c_void, size: usize) -> Rc<Gem> {
        let vidmem = unsafe { aios_nv_drm_is_vidmem(h) } != 0;
        Gem::new(dev, size, Box::new(Mem { d: nv.d, h, vidmem, size, map: RefCell::new(None) }))
    }
}

impl GemObj for Mem {
    fn pages(&self) -> Result<(Rc<Vec<*mut u8>>, u64), i64> {
        use crate::arch::paging::{PTE_COMBINE, PTE_DEVICE};
        if self.map.borrow().is_none() {
            let n = self.size / PGSIZE;
            let mut pages = MapPages::default();
            let pa = unlocked(|| unsafe {
                if self.vidmem {
                    aios_nv_drm_map(self.d, self.h)
                } else {
                    aios_nv_drm_pages(self.d, self.h, &mut pages);
                    0
                }
            });
            if pa != 0 {
                pages.v = (0..n).map(|i| aios_nv_ram(pa + (i * PGSIZE) as u64)).collect();
            }
            if pages.full || pages.v.len() < n {
                return Err(-ENOMEM);
            }
            let mut m = self.map.borrow_mut();
            if m.is_none() {
                *m = Some((Rc::new(pages.v), pa));
            } else if pa != 0 {
                // 同時に写した人がいた
                drop(m);
                unlocked(|| unsafe { aios_nv_drm_unmap(self.d, self.h, pa) });
            }
        }
        let m = self.map.borrow();
        let pages = m.as_ref().ok_or(-ENOMEM)?.0.clone();
        Ok((pages, if self.vidmem { PTE_DEVICE | PTE_COMBINE } else { 0 }))
    }
}

/// framebuffer の KAPI の面 (NULL は、画面に出せないメモリのもの)
struct Surface(*mut c_void, *mut c_void);

extern "C" fn surface_job(p: *mut c_void) {
    // SAFETY: Surface の drop のもの
    unsafe {
        let (d, s): (*mut c_void, *mut c_void) = taken(p);
        aios_nv_drm_free_surface(d, s);
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        if !self.1.is_null() {
            later(Q_DRM, surface_job, (self.0, self.1));
        }
    }
}

fn surface(fb: &Fb) -> *mut c_void {
    fb.data.downcast_ref::<Surface>().map_or(null_mut(), |s| s.1)
}

// ---- semaphore surface ----

/// fence を待つ長さ (NV_DRM_SEMAPHORE_SURFACE_FENCE_MAX_TIMEOUT_MS)
const FENCE_TIMEOUT_MS: u32 = 5000;

/// fence の流れ (nv_drm_semsurf_fence_ctx): semaphore surface の index 番目の値を待つもの
struct Sems {
    d: *mut c_void,
    surf: *mut c_void,
    index: u64,
    /// 値と、出した (GPU がこれから書く) いちばん大きい値 (NULL なら、値が 64 ビット)
    map: *const u8,
    max: *const u8,
    ctx: u64,
    st: Bkl<SemSt>,
}

#[derive(Default)]
struct SemSt {
    seq: u64,
    /// 待っている (値、期限 (ns)、fence)。値の小さい順
    pending: Vec<(u64, u64, Rc<Pend>)>,
    /// 頼んである知らせ: (値、KAPI の印、札)
    asked: Option<(u64, *mut c_void, *mut c_void)>,
    /// 見ている人がいる、もう 1 度見る
    busy: bool,
    again: bool,
    dead: bool,
}

/// GEM の中身 (ハンドルがなくなれば、流れも終わり)
struct SemGem(Rc<Sems>);

impl GemObj for SemGem {
    fn pages(&self) -> Result<(Rc<Vec<*mut u8>>, u64), i64> {
        Err(-EINVAL)
    }
}

impl Drop for SemGem {
    fn drop(&mut self) {
        later(Q_FENCE, close_job, self.0.clone());
    }
}

/// 待つもののある流れと、ときどき見るタイマ (期限と、来なかった知らせのため)
static LIVE: Bkl<Vec<Weak<Sems>>> = Bkl::new(Vec::new());
static TICK: Timer = Timer { f: tick, data: null_mut() };
static TICKING: AtomicBool = AtomicBool::new(false);
const TICK_NS: u64 = 1_000_000_000;

extern "C" fn tick(_: *mut c_void) {
    aios_nv_queue(Q_FENCE, sweep_job, null_mut());
}

extern "C" fn sweep_job(_: *mut c_void) {
    locked(|| {
        TICKING.store(false, Relaxed);
        let all: Vec<Rc<Sems>> = LIVE.get().iter().filter_map(|w| w.upgrade()).collect();
        LIVE.get().retain(|w| w.strong_count() > 0);
        all.iter().for_each(|s| s.pump());
    });
}

extern "C" fn close_job(p: *mut c_void) {
    // SAFETY: SemGem の drop のもの
    locked(|| unsafe { taken::<Rc<Sems>>(p) }.close());
}

/// 値が来た (RM の割り込みのあとの仕事から。何も持たずに、列へ)
extern "C" fn reached(p: *mut c_void) {
    aios_nv_queue(Q_FENCE, reached_job, p);
}

extern "C" fn reached_job(p: *mut c_void) {
    locked(|| {
        // SAFETY: pump の札
        let s: Rc<Sems> = unsafe { taken(p) };
        let st = s.st.get();
        if st.asked.is_some_and(|a| a.2 == p) {
            st.asked = None;
        }
        s.pump();
    });
}

impl Sems {
    /// いまの値 (__nv_drm_semsurf_get_value)。値が 32 ビットなら、上の半分は max から
    fn value(&self) -> u64 {
        // SAFETY: 流れがあるあいだ写してある (close まで)
        unsafe {
            if self.max.is_null() {
                return (self.map as *const u64).read_volatile();
            }
            let mut max = (self.max as *const u64).read_volatile();
            core::sync::atomic::fence(SeqCst);
            let v = (self.map as *const u32).read_volatile() as u64;
            if max & 0xffff_ffff < v {
                max = max.wrapping_sub(1 << 32);
            }
            v | max & !0xffff_ffff
        }
    }

    /// 値が wait になったら終わる fence
    fn fence_at(self: &Rc<Sems>, wait: u64, ms: u32) -> Fence {
        let st = self.st.get();
        st.seq += 1;
        let p = Pend::new("NVIDIA", "nvidia.semaphore_surface".into(), self.ctx, st.seq);
        let end = crate::timer::uptime_ns() + ms as u64 * 1_000_000;
        let at = st.pending.partition_point(|e| e.0 <= wait);
        st.pending.insert(at, (wait, end, p.clone()));
        self.pump();
        Fence::Pend(p)
    }

    /// 来た値と期限を見て、つぎの値の知らせを頼む。KAPI を呼ぶあいだは大きなロックを放すので、見る人は 1 人だけ
    fn pump(self: &Rc<Sems>) {
        let st = self.st.get();
        if st.busy || st.dead {
            st.again = true;
            return;
        }
        st.busy = true;
        loop {
            st.again = false;
            let (v, now) = (self.value(), crate::timer::uptime_ns());
            let (done, left): (Vec<_>, Vec<_>) = core::mem::take(&mut st.pending).into_iter().partition(|e| e.0 <= v || e.1 <= now);
            st.pending = left;
            for (wait, _, p) in done {
                p.signal(if wait <= v { 0 } else { -ETIMEDOUT });
            }
            let want = st.pending.first().map(|e| e.0);
            if st.asked.map(|a| a.0) != want {
                if st.asked.is_some() {
                    self.unask();
                } else if let Some(wait) = want {
                    self.ask(wait);
                }
                st.again |= st.asked.map(|a| a.0) != want && !st.pending.is_empty();
            }
            if !st.again {
                break;
            }
        }
        st.busy = false;
        if !st.pending.is_empty() && !TICKING.swap(true, Relaxed) {
            aios_nv_timer_set(&TICK, TICK_NS);
        }
    }

    fn ask(self: &Rc<Sems>, wait: u64) {
        let (d, surf, index) = (self.d, self.surf, self.index);
        // 札: 知らせが来るまで、流れを持っている
        let card = Box::into_raw(Box::new(self.clone())) as *mut c_void;
        let mut h = null_mut();
        // 頼んだとたんに来ても (reached_job は大きなロックを待つ) わかるように、先に覚える
        self.st.get().asked = Some((wait, null_mut(), card));
        let r = unlocked(|| unsafe { aios_nv_drm_sem_wait(d, surf, Some(reached), card, index, wait, 0, &mut h) });
        let st = self.st.get();
        match r {
            1 => {
                // もう来ていれば None
                if let Some(a) = st.asked.as_mut().filter(|a| a.2 == card) {
                    a.1 = h;
                }
            }
            r => {
                // 2 はもうその値。0 はできない: 期限まで待つ (tick)
                // SAFETY: KAPI は札を持たなかった
                drop(unsafe { taken::<Rc<Sems>>(card) });
                st.asked = if r == 2 { None } else { Some((wait, null_mut(), null_mut())) };
            }
        }
    }

    /// 頼んだ知らせをやめる。もう来たか来るところなら、札は reached_job が返す
    fn unask(&self) {
        let Some((wait, h, card)) = self.st.get().asked.take() else { return };
        if h.is_null() {
            return;
        }
        let (d, surf, index) = (self.d, self.surf, self.index);
        if unlocked(|| unsafe { aios_nv_drm_sem_unwait(d, surf, index, wait, h) }) != 0 {
            // SAFETY: KAPI はもう呼ばない
            drop(unsafe { taken::<Rc<Sems>>(card) });
        }
    }

    /// ハンドルがなくなった: 待っているものはエラーで終える (__nv_drm_semsurf_fence_ctx_destroy)
    fn close(&self) {
        let st = self.st.get();
        st.dead = true;
        self.unask();
        core::mem::take(&mut st.pending).into_iter().for_each(|e| e.2.signal(-ETIMEDOUT));
        let (d, surf) = (self.d, self.surf);
        unlocked(|| unsafe { aios_nv_drm_sem_free(d, surf) });
    }
}

/// SEMSURF_FENCE_WAIT: fence が終わったら、値が pre になったところで post にする
struct Post {
    gem: Rc<Gem>,
    pre: u64,
    post: u64,
}

extern "C" fn post_job(p: *mut c_void) {
    locked(|| {
        // SAFETY: fence_wait のもの
        let p: Post = unsafe { taken(p) };
        if let Some(SemGem(s)) = p.gem.obj::<SemGem>() {
            let (d, surf, index) = (s.d, s.surf, s.index);
            let r = unlocked(|| unsafe { aios_nv_drm_sem_wait(d, surf, None, null_mut(), index, p.pre, p.post, null_mut()) });
            if r == 0 {
                println!("nvidia-drm: cannot advance a semaphore to {}", p.post);
            }
        }
    });
}

/// IN_FENCE が終わった: 画面の待つ印を進める
extern "C" fn display_job(p: *mut c_void) {
    // SAFETY: commit のもの
    unsafe {
        let (d, i): (*mut c_void, u32) = taken(p);
        aios_nv_drm_display_sem(d, i, 1);
    }
}

// ---- ioctl (nv_drm_common_ioctl.h) ----

const NR_CRC32: u32 = 0x40;
const NR_IMPORT: u32 = 0x41;
const NR_IMPORT_USER: u32 = 0x42;
const NR_DEV_INFO: u32 = 0x43;
const NR_FENCE_SUPPORTED: u32 = 0x44;
const NR_PRIME_FENCE_CTX: u32 = 0x45;
const NR_PRIME_FENCE_ATTACH: u32 = 0x46;
const NR_CLIENT_CAP: u32 = 0x48;
const NR_EXPORT: u32 = 0x49;
const NR_MAP_OFFSET: u32 = 0x4a;
const NR_ALLOC: u32 = 0x4b;
const NR_CRC32_V2: u32 = 0x4c;
const NR_EXPORT_DMABUF: u32 = 0x4d;
const NR_IDENTIFY: u32 = 0x4e;
const NR_DMABUF_SUPPORTED: u32 = 0x4f;
const NR_DPY_FOR_CONNECTOR: u32 = 0x50;
const NR_CONNECTOR_FOR_DPY: u32 = 0x51;
const NR_GRANT: u32 = 0x52;
const NR_REVOKE: u32 = 0x53;
const NR_SEMSURF_CTX: u32 = 0x54;
const NR_SEMSURF_CREATE: u32 = 0x55;
const NR_SEMSURF_WAIT: u32 = 0x56;
const NR_SEMSURF_ATTACH: u32 = 0x57;
const NR_FILE_ID: u32 = 0x58;
const NR_SYNCOBJ_POINT: u32 = 0x5d;
const NR_SYNCOBJ_SYNCFD: u32 = 0x5e;

impl Driver {
    fn mem(&self, f: &DrmFile, h: u32) -> Option<Rc<Gem>> {
        f.gem(h).filter(|g| g.obj::<Mem>().is_some())
    }

    fn sems(&self, f: &DrmFile, h: u32) -> Result<Rc<Gem>, i64> {
        f.gem(h).filter(|g| g.obj::<SemGem>().is_some()).ok_or(-EINVAL)
    }

    /// connector と、その出口の番号
    fn outputs(&self) -> Vec<(u32, u32)> {
        let list = |k: &mut Kms| k.conns.iter().filter(|c| c.connected).map(|c| (c.id, self.0.displays[c.enc])).collect();
        self.0.dev.get().and_then(|d| d.kms.with(list)).unwrap_or_default()
    }

    /// GEM_ALLOC_NVKMS_MEMORY: handle (答え)、block_linear、compressible、pad、memory_size、flags (1 は画面に出さない)、pad
    fn alloc(&self, f: &DrmFile, a: &mut [u8]) -> Result<(), i64> {
        let (size, flags) = (le64(a, 8), le32(a, 16));
        if a[6] | a[7] != 0 || le32(a, 20) != 0 || size == 0 || size % PGSIZE as u64 != 0 {
            return Err(-EINVAL);
        }
        let nv = self.0;
        let kind = if a[4] != 0 { ALLOC_TILED } else { 0 } | if flags & 1 != 0 { ALLOC_OFFSCREEN } else { 0 };
        let vidmem = if nv.caps.vidmem != 0 { ALLOC_VIDMEM } else { 0 };
        let mut compress = a[5];
        let mut h = unlocked(|| unsafe { aios_nv_drm_alloc(nv.d, size, kind | vidmem, &mut compress) });
        if h.is_null() && flags & 1 != 0 {
            h = unlocked(|| unsafe { aios_nv_drm_alloc(nv.d, size, kind, &mut compress) });
        }
        if h.is_null() {
            return Err(-EINVAL);
        }
        a[5] = compress;
        set32(a, 0, f.new_handle(Mem::new(nv, f.dev, h, size as usize)));
        Ok(())
    }

    /// SEMSURF_FENCE_CTX_CREATE: index、nvkms_params_ptr、nvkms_params_size、handle (答え)、pad
    fn sem_ctx(&self, f: &DrmFile, a: &mut [u8]) -> Result<(), i64> {
        let nv = self.0;
        let (index, p, n) = (le64(a, 0), le64(a, 8), le64(a, 16));
        if le32(a, 28) != 0 {
            return Err(-EINVAL);
        }
        if nv.caps.sem_stride == 0 {
            return Err(-EOPNOTSUPP);
        }
        let (mut map, mut max, mut size) = (core::ptr::null(), core::ptr::null(), 0);
        let surf = unlocked(|| unsafe { aios_nv_drm_sem_import(nv.d, p, n, &mut map, &mut max, &mut size) });
        if surf.is_null() {
            return Err(-ENOMEM);
        }
        // 写した面の外の index は断る
        if index >= size / nv.caps.sem_stride {
            unlocked(|| unsafe { aios_nv_drm_sem_free(nv.d, surf) });
            return Err(-EINVAL);
        }
        let at = (index * nv.caps.sem_stride) as usize;
        // SAFETY: KAPI の写した面の中
        let (map, max) = unsafe { (map.add(at), if max.is_null() { max } else { max.add(at + nv.caps.sem_max as usize) }) };
        let s = Rc::new(Sems { d: nv.d, surf, index, map, max, ctx: syncobj::new_ctx(), st: Bkl::new(SemSt::default()) });
        LIVE.get().push(Rc::downgrade(&s));
        set32(a, 24, f.new_handle(Gem::new(f.dev, 0, Box::new(SemGem(s)))));
        Ok(())
    }

    /// SEMSURF_FENCE_WAIT: fence_context_handle、fd、pre_wait_value、post_wait_value。いつも 0 を返す (Linux も)
    fn fence_wait(&self, f: &DrmFile, a: &[u8]) -> Result<(), i64> {
        let (pre, post) = (le64(a, 8), le64(a, 16));
        if pre < post
            && let Ok(gem) = self.sems(f, le32(a, 0))
            && let Some(fence) = sync_file_fence(le32(a, 4) as i32)
        {
            fence.then(Box::new(move || later(Q_FENCE, post_job, Post { gem, pre, post })));
        }
        Ok(())
    }
}

impl crate::drm::Driver for Driver {
    fn version(&self) -> (&'static str, &'static str, &'static str, [u32; 3]) {
        ("nvidia-drm", "0", "NVIDIA DRM driver", [0, 0, 0])
    }

    fn parent(&self) -> crate::sysfs::Parent {
        crate::sysfs::Parent::Pci(self.0.pci)
    }

    fn spec(&self, nr: u32) -> Option<Spec> {
        const W: u8 = 1;
        const RW: u8 = 3;
        let (size, dir) = match nr {
            NR_FENCE_SUPPORTED | NR_DMABUF_SUPPORTED => (0, 0),
            NR_CRC32 | NR_IDENTIFY | NR_DPY_FOR_CONNECTOR | NR_CONNECTOR_FOR_DPY | NR_REVOKE | NR_FILE_ID => (8, RW),
            NR_GRANT => (12, RW),
            NR_CLIENT_CAP | NR_MAP_OFFSET | NR_SYNCOBJ_SYNCFD => (16, RW),
            NR_PRIME_FENCE_ATTACH => (16, W),
            NR_IMPORT_USER | NR_EXPORT | NR_ALLOC | NR_EXPORT_DMABUF | NR_SEMSURF_CREATE => (24, RW),
            NR_SEMSURF_WAIT | NR_SEMSURF_ATTACH | NR_SYNCOBJ_POINT => (24, W),
            NR_CRC32_V2 => (28, RW),
            NR_IMPORT | NR_SEMSURF_CTX => (32, RW),
            NR_DEV_INFO => (36, RW),
            NR_PRIME_FENCE_CTX => (48, RW),
            _ => return None,
        };
        Some((size, dir, !matches!(nr, NR_CLIENT_CAP | NR_GRANT | NR_REVOKE), matches!(nr, NR_GRANT | NR_REVOKE)))
    }

    fn ioctl(&self, f: &DrmFile, nr: u32, a: &mut [u8]) -> Result<(), i64> {
        let nv = self.0;
        match nr {
            NR_DEV_INFO => {
                let c = &nv.caps;
                let sem = (c.sem_stride != 0) as u32;
                // gpu_id、mig_device (0 はなし: NO_MIG_DEVICE。Vulkan は自分のものと同じか見る)、primary_index、supports_alloc、generic_page_kind、page_kind_generation、
                // sector_layout、supports_sync_fd、supports_semsurf
                let v = [c.gpu, 0, f.dev.index, 1, c.kind, if c.kind == 6 { 2 } else { 0 }, 1, sem, sem];
                v.into_iter().enumerate().for_each(|(i, v)| set32(a, i * 4, v));
                Ok(())
            }
            NR_DMABUF_SUPPORTED => Ok(()),
            NR_FILE_ID => {
                set64(a, 0, *f.data::<u64>());
                Ok(())
            }
            NR_CLIENT_CAP => {
                let v = match le64(a, 0) {
                    1 => f.stereo(),
                    2 => f.universal_planes(),
                    3 => f.atomic(),
                    _ => return Err(-EINVAL),
                };
                set64(a, 8, v as u64);
                Ok(())
            }
            // mem_size、nvkms_params_ptr、nvkms_params_size、handle (答え)、pad
            NR_IMPORT => {
                let (size, p, n) = (le64(a, 0), le64(a, 8), le64(a, 16));
                if size == 0 || size % PGSIZE as u64 != 0 {
                    return Err(-EINVAL);
                }
                let h = unlocked(|| unsafe { aios_nv_drm_import(nv.d, size, p, n) });
                if h.is_null() {
                    return Err(-EINVAL);
                }
                set32(a, 24, f.new_handle(Mem::new(nv, f.dev, h, size as usize)));
                Ok(())
            }
            // handle、pad、nvkms_params_ptr、nvkms_params_size
            NR_EXPORT => {
                let g = self.mem(f, le32(a, 0)).filter(|_| le32(a, 4) == 0).ok_or(-EINVAL)?;
                let h = g.obj::<Mem>().ok_or(-EINVAL)?.h;
                let (p, n) = (le64(a, 8), le64(a, 16));
                if unlocked(|| unsafe { aios_nv_drm_export(nv.d, h, p, n) }) == 0 { Err(-EINVAL) } else { Ok(()) }
            }
            NR_MAP_OFFSET => {
                self.mem(f, le32(a, 0)).ok_or(-EINVAL)?;
                set64(a, 8, f.map_offset(le32(a, 0))?);
                Ok(())
            }
            NR_ALLOC => self.alloc(f, a),
            NR_IDENTIFY => {
                set32(a, 4, if self.mem(f, le32(a, 0)).is_some() { 0 } else { i32::MAX as u32 });
                Ok(())
            }
            NR_CRC32 => {
                let v = nv.crc(le32(a, 0))?;
                set32(a, 4, v[0]);
                Ok(())
            }
            NR_CRC32_V2 => {
                let v = nv.crc(le32(a, 0))?;
                v.into_iter().enumerate().for_each(|(i, v)| set32(a, 4 + i * 4, v));
                Ok(())
            }
            NR_DPY_FOR_CONNECTOR => {
                let o = self.outputs().into_iter().find(|o| o.0 == le32(a, 0)).ok_or(-EINVAL)?;
                set32(a, 4, o.1);
                Ok(())
            }
            NR_CONNECTOR_FOR_DPY => {
                let o = self.outputs().into_iter().find(|o| o.1 == le32(a, 0)).ok_or(-EINVAL)?;
                set32(a, 4, o.0);
                Ok(())
            }
            NR_SEMSURF_CTX => self.sem_ctx(f, a),
            // fence_context_handle、timeout_value_ms、wait_value、fd (答え)、pad
            NR_SEMSURF_CREATE => {
                if le32(a, 20) != 0 {
                    return Err(-EINVAL);
                }
                let g = self.sems(f, le32(a, 0))?;
                let SemGem(s) = g.obj().ok_or(-EINVAL)?;
                let ms = match le32(a, 4) {
                    0 => FENCE_TIMEOUT_MS,
                    ms => ms.min(FENCE_TIMEOUT_MS),
                };
                let fd = sync_file_fd(s.fence_at(le64(a, 8), ms))?;
                set32(a, 16, fd as u32);
                Ok(())
            }
            NR_SEMSURF_WAIT => self.fence_wait(f, a),
            // semaphore_fence_context、syncobj_handle、wait_value、syncobj_point
            NR_SYNCOBJ_POINT => {
                let g = self.sems(f, le32(a, 0))?;
                let SemGem(s) = g.obj().ok_or(-EINVAL)?;
                let o = syncobj::find(&f.syncobjs, le32(a, 4)).ok_or(-ENOENT)?;
                o.add_point(s.fence_at(le64(a, 8), FENCE_TIMEOUT_MS), le64(a, 16));
                Ok(())
            }
            // syncobj_handle、fd (答え)、syncobj_point
            NR_SYNCOBJ_SYNCFD => {
                let fence = syncobj::find_fence(&f.syncobjs, le32(a, 0), le64(a, 8), 0)?;
                set32(a, 4, sync_file_fd(fence)? as u32);
                Ok(())
            }
            NR_IMPORT_USER | NR_EXPORT_DMABUF | NR_FENCE_SUPPORTED | NR_PRIME_FENCE_CTX | NR_PRIME_FENCE_ATTACH | NR_SEMSURF_ATTACH | NR_GRANT | NR_REVOKE => Err(-EOPNOTSUPP),
            _ => Err(-EINVAL),
        }
    }

    /// 片づけをみな終えてから (すぐ前に終わったプロセスの GPU のメモリが、もう空いているように)
    fn open(&self) -> Option<Box<dyn Any>> {
        unlocked(|| aios_nv_flush(Q_DRM));
        if self.0.gone.get() {
            return None;
        }
        self.0.opens.set(self.0.opens.get() + 1);
        Some(Box::new(self.0.opens.get()))
    }

    fn dumb(&self, f: &DrmFile, w: u32, h: u32, bpp: u32) -> Result<(Rc<Gem>, u32), i64> {
        let nv = self.0;
        let pitch = (w * bpp.div_ceil(8)).checked_next_multiple_of(nv.caps.pitch.max(1)).ok_or(-EINVAL)?;
        let size = (h as u64 * pitch as u64).next_multiple_of(PGSIZE as u64);
        let flags = ALLOC_UNCACHED | if nv.caps.vidmem != 0 { ALLOC_VIDMEM } else { 0 };
        let mut compress = 0;
        let m = unlocked(|| unsafe { aios_nv_drm_alloc(nv.d, size, flags, &mut compress) });
        if m.is_null() {
            return Err(-ENOMEM);
        }
        let g = Mem::new(nv, f.dev, m, size as usize);
        g.obj::<Mem>().ok_or(-ENOMEM)?.pages()?;
        Ok((g, pitch))
    }

    fn kms(&self) -> &dyn kms::Driver {
        self.0
    }
}

// ---- 画面 ----

impl kms::Driver for Nv {
    fn caps(&self) -> Caps {
        Caps { depth: 24, shadow: true, async_flip: true, atomic_async: true, cursor: self.caps.cursor as u64, modifiers: true, virt: false }
    }

    fn sleeps(&self) -> bool {
        true
    }

    fn later(&self, dev: &'static Device) {
        aios_nv_queue(Q_DRM, work_job, dev as *const Device as *mut c_void);
    }

    /// 画面を映すのは master だけ (nv_drm_master_set と nv_drm_master_drop)。いなくなったら、みなとめて NVKMS に返す
    fn master(&self, k: &mut Kms, on: bool) {
        if !on {
            kms::disable_all(k);
        }
        if unlocked(|| unsafe { aios_nv_drm_own(self.d, on as c_int) }) == 0 {
            println!("nvidia-drm: somebody else owns the screen");
        }
    }

    /// nv_drm_framebuffer_init
    fn fb(&self, k: &Kms, fb: &Fb) -> Result<Box<dyn Any>, i64> {
        let format = (0..64).find(|&i| unsafe { aios_nv_drm_format(i) } == fb.format).ok_or(-EINVAL)?;
        if fb.explicit && !k.planes.iter().any(|p| p.modifiers.contains(&fb.modifier)) {
            return Err(-EINVAL);
        }
        let mut s = SurfaceArgs {
            mem: [null_mut(); 3],
            offset: [0; 3],
            pitch: [0; 3],
            w: fb.w,
            h: fb.h,
            format,
            explicit: fb.explicit as u32,
            modifier: fb.modifier,
        };
        let mut vidmem = true;
        for (i, (g, pitch, offset)) in fb.planes.iter().enumerate() {
            let m = g.as_ref().and_then(|g| g.obj::<Mem>()).ok_or(-ENOENT)?;
            vidmem &= m.vidmem || self.caps.vidmem == 0;
            (s.mem[i], s.offset[i]) = (m.h, *offset);
            // 32x32 のカーソルの 1 行は 256 バイトから (nv_drm_framebuffer_init)
            s.pitch[i] = if (fb.w, fb.h, *pitch) == (32, 32, 128) { 256 } else { *pitch };
        }
        if !vidmem {
            return Ok(Box::new(Surface(self.d, null_mut())));
        }
        let h = unlocked(|| unsafe { aios_nv_drm_surface(self.d, &s) });
        if h.is_null() { Err(-EINVAL) } else { Ok(Box::new(Surface(self.d, h))) }
    }

    fn mode_ok(&self, k: &Kms, conn: usize, m: &Mode) -> bool {
        let c = &k.conns[conn];
        let (h, m) = (self.displays[c.enc], to_c(m));
        c.connected && unlocked(|| unsafe { aios_nv_drm_mode_ok(self.d, h, &m) }) != 0
    }

    /// つながっている出口をさがして、モードを読む (nv_drm_connector_detect と nv_drm_connector_get_modes)
    fn detect(&self, k: &mut Kms, conn: usize) {
        let (mut m, mut edid) = (Monitor::default(), vec![0u8; 2048]);
        let encs = k.conns[conn].encs.clone();
        let enc = encs.into_iter().find(|&e| unlocked(|| unsafe { aios_nv_drm_detect(self.d, self.displays[e], &mut m, edid.as_mut_ptr()) }) != 0 && m.connected != 0);
        edid.truncate(if enc.is_some() { m.edid as usize } else { 0 });
        let mut modes = Vec::new();
        if let Some(e) = enc {
            unlocked(|| {
                for i in 0.. {
                    let mut c = CMode::default();
                    // 1 は使える、2 はモニターのいちばんよいもの。0 で終わり
                    let r = unsafe { aios_nv_drm_mode(self.d, self.displays[e], i, &mut c) };
                    if r <= 0 {
                        break;
                    }
                    if r & 1 != 0 {
                        modes.push(from_c(&c, r & 2 != 0));
                    }
                }
            });
        }
        k.set_edid(conn, &edid);
        if let Some(v) = k.st.conns[conn].extra.iter_mut().find(|e| e.0 == VRR_CAPABLE) {
            v.1 = (enc.is_some() && m.vrr != 0) as u64;
        }
        let c = &mut k.conns[conn];
        c.enc = enc.unwrap_or(c.enc);
        c.connected = enc.is_some();
        c.modes = edid::settle(modes, k.size.1.0, |_| true);
        c.mm = edid::size_mm(&edid);
    }

    fn check(&self, k: &Kms, s: &State) -> Result<(), i64> {
        for (i, p) in s.planes.iter().enumerate().filter(|(i, _)| s.p_in >> i & 1 != 0) {
            if k.fbs.get(&p.fb).is_some_and(|fb| surface(fb).is_null()) {
                return Err(-EINVAL);
            }
            // 向きは 1 つ (drm_atomic_plane_set_property)
            if !extra(&p.extra, ROTATION).is_none_or(|r| (r & 0xf).is_power_of_two()) || i >= 64 {
                return Err(-EINVAL);
            }
        }
        let new = self.heads(k, s, self.touched(k, s));
        if new.iter().any(|h| h.displays as usize > h.display.len()) {
            return Err(-EINVAL);
        }
        self.apply(s.c_in, &new, &self.heads(k, &k.st, 0), false)
    }

    /// 映していた layer を変えると、1 つずつ知らせが来る (nvidia-drm の __will_generate_flip_event)
    fn flips(&self, k: &Kms, s: &State, crtc: usize) -> u32 {
        let (id, touched) = (k.crtcs[crtc].id, self.touched(k, s));
        if !k.st.crtcs[crtc].active {
            return 0;
        }
        let shown = |i: &usize| touched >> i & 1 != 0 && k.planes[*i].kind != kms::CURSOR && k.st.planes[*i].crtc == id && k.st.planes[*i].fb != 0;
        (0..k.planes.len()).filter(shown).count() as u32
    }

    fn fences(&self) -> bool {
        true
    }

    fn commit(&self, k: &Kms, s: &State) -> Result<(), i64> {
        let touched = self.touched(k, s);
        let mut new = self.heads(k, s, touched);
        // まだ終わっていない IN_FENCE は、GPU が映す前に待つ印に (__nv_drm_convert_in_fences)
        let mut waits: Vec<(u32, Fence)> = Vec::new();
        let mut r = Ok(());
        for (i, p) in s.planes.iter().enumerate() {
            let (head, Some(layer)) = self.planes.borrow()[i] else { continue };
            let Some(f) = p.fence.as_ref().filter(|f| touched >> i & 1 != 0 && p.fb != 0 && s.crtcs[head].active && !f.done()) else { continue };
            let n = self.caps.sems;
            let free = (0..n).map(|j| (self.sem.get() + j) % n).find(|&j| unlocked(|| unsafe { aios_nv_drm_display_sem(self.d, j, 0) }) != 0);
            let Some(j) = free else {
                r = Err(-EAGAIN);
                break;
            };
            self.sem.set((j + 1) % n);
            new[head].layer[layer].sem = j as i32;
            waits.push((j, f.clone()));
        }
        let r = r.and_then(|_| self.apply(s.c_in, &new, &self.heads(k, &k.st, 0), true));
        for (j, f) in waits {
            let d = self.d;
            match r {
                Ok(()) => f.then(Box::new(move || later(Q_FENCE, display_job, (d, j)))),
                Err(_) => {
                    unlocked(|| unsafe { aios_nv_drm_display_sem(d, j, 2) });
                }
            }
        }
        r
    }
}
