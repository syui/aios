// ファームウェアの映している画面の DRM (Linux の drivers/gpu/drm/sysfb の simpledrm): GPU のドライバのない PC でも、UEFI の GOP
// の画面 (efi.rs の screen) に /dev/dri/card0 から映せるように。モードはファームウェアの決めた 1 つだけで、変えられない。
// drm.rs と kms.rs の口で、Linux と同じもの (drm_sysfb_modeset.c): primary plane 1 つ (拡大なし、画面ぜんぶ。modifier は
// LINEAR だけ)、crtc、encoder (NONE)、connector (Unknown-1。大きさは 96 dpi として)。カーソルの plane と render の口 (renderDN) は
// ない。framebuffer は RAM の dumb buffer で、映すときと DIRTYFB で、変わったところを画面のメモリに写す (画面からは読まない)。
// 点の並びが XRGB8888 でない画面では、写すときに直す。vblank は分からないので、page flip はすぐ終わる。
//
// 起こしても (modprobe simpledrm)、だれかが映すまでは fbcon (カーネルの字) が画面を使い、card0 の最後のファイルを閉じると
// もどす (Linux の fbdev の上の fbcon)。panic のときも (Linux の drm_panic。lastwords.rs)。GPU のドライバが画面を持ったら、
// もう触らない (gone: Linux の aperture_remove_conflicting_devices。card0 は残る)。
// /sys では PCI の GPU の下の simple-framebuffer.0 (PCI でなければ platform の下。sysfs.rs の PLAT_FB)。
// まだ: FB_DAMAGE_CLIPS (atomic ではいつも画面ぜんぶを写す)、/dev/fb0、EDID、32 ビットでない画面
use crate::cell::Bkl;
use crate::drm::{Device, DrmFile, Gem, GemObj, Spec};
use crate::edid::{self, Mode};
use crate::fbcon::{self, Screen};
use crate::kalloc;
use crate::kms::{self, fourcc, Caps, Connector, Encoder, Fb, Kms, Plane, State, PLANE_PROPS, XRGB8888};
use crate::memlayout::PGSIZE;
use crate::spinlock::SpinLock;
use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;
use core::any::Any;

const ENOMEM: i64 = 12;
const ENODEV: i64 = 19;
const EINVAL: i64 = 22;
const ERANGE: i64 = 34;

const PLANE: u32 = 33;
const IN_FORMATS_BLOB: u32 = 34;
const CRTC: u32 = 35;
const ENCODER: u32 = 36;
const CONNECTOR: u32 = 37;
/// カーネルの字を映している印の framebuffer
const CONSOLE: u32 = 38;
const FIRST_ID: u32 = 39;
/// DRM_SHADOW_PLANE_MAX_WIDTH と HEIGHT
const MAX: u32 = 4096;
/// dumb buffer 1 つの大きさの限り
const BO_MAX: usize = 256 << 20;

/// 映しているところ: 写した番地 (書きこみをまとめる形)、画面
struct Out {
    va: usize,
    s: Screen,
    /// 画面の点の並び (fourcc。知らないものは 0)
    native: u32,
}

/// 画面 (None: 起こしていないか、GPU のドライバにわたした)。写すあいだ持つ
static OUT: SpinLock<Option<Out>> = SpinLock::new(None);

struct Bo {
    pages: Rc<Vec<*mut u8>>,
}

/// 落ちた BO のページ: 写し (mmap) がなくなってから返す (idle)
static DEAD: Bkl<Vec<Rc<Vec<*mut u8>>>> = Bkl::new(Vec::new());

impl GemObj for Bo {
    fn pages(&self) -> Result<(Rc<Vec<*mut u8>>, u64), i64> {
        Ok((self.pages.clone(), 0))
    }
}

impl Drop for Bo {
    fn drop(&mut self) {
        DEAD.get().push(self.pages.clone());
    }
}

struct Simple;

/// ファームウェアの画面があって、まだ fbcon が使っていれば置く。その GPU にドライバがついていれば (nvidia は起きるのに 3 秒ほど
/// かかる)、画面はそちらのもの
pub fn init() -> bool {
    let s = *crate::efi::screen();
    if s.base == 0 || pci(&s).is_some_and(|i| crate::pci::driver(i).is_some()) {
        return false;
    }
    let Some(va) = fbcon::share(gone) else { return false };
    let native = match s.mask {
        [0xff_0000, 0xff00, 0xff] => XRGB8888,
        [0xff, 0xff00, 0xff_0000] => fourcc(b"XB24"),
        _ => 0,
    };
    *OUT.lock() = Some(Out { va, s, native });
    let dev = crate::drm::add(Box::new(Simple), |dev| modeset_init(dev, &s, native));
    println!("drm: /dev/dri/card{} (simpledrm: {}x{} at {:#x})", dev.index, s.w, s.h, s.base);
    true
}

/// GPU のドライバが画面を持った (fbcon::off から): もう書かない
fn gone() {
    *OUT.lock() = None;
}

/// 画面のある PCI の装置 (screen_info_pci_dev: 画面の置き場が BAR の中にある、表示の装置)
fn pci(s: &Screen) -> Option<usize> {
    let holds = |r: &crate::pci::Res| r.size() != 0 && r.flags & crate::pci::IORESOURCE_MEM != 0 && (r.start..=r.end).contains(&s.base);
    crate::pci::devs().iter().position(|d| d.class >> 16 == 3 && d.res.iter().any(holds))
}

/// /sys に simple-framebuffer.0 があるか (起こしていて、画面をわたしていない) と、その画面のある PCI の装置
pub fn sysfs() -> Option<Option<usize>> {
    let s = OUT.lock().as_ref()?.s;
    Some(pci(&s))
}

/// 画面のモード (drm_sysfb_mode: 60 Hz で、消えているところはない) と、96 dpi としたときの mm
fn mode(s: &Screen) -> (Mode, (u32, u32)) {
    let (w, h) = (s.w as u16, s.h as u16);
    let m = Mode {
        clock: (s.w as u64 * s.h as u64 * 60 / 1000) as u32,
        hd: w,
        hss: w,
        hse: w,
        ht: w,
        hsk: 0,
        vd: h,
        vss: h,
        vse: h,
        vt: h,
        vs: 0,
        flags: 0,
        typ: edid::TYPE_DRIVER | edid::TYPE_PREFERRED,
        ar: 0,
    };
    (m, (s.w * 254 / 960, s.h * 254 / 960))
}

fn modeset_init(dev: &'static Device, s: &Screen, native: u32) -> Kms {
    let mut k = Kms::new(dev, ((s.w, s.h), (s.w.max(MAX), s.h.max(MAX))), &[]);
    // 画面の並びのものが先 (drm_sysfb_build_fourcc_list)
    let mut formats = vec![native, XRGB8888];
    formats.retain(|&f| f != 0);
    formats.dedup();
    k.keep_blob(IN_FORMATS_BLOB, &kms::in_formats(&formats, &[0]));
    let props = [&PLANE_PROPS[..], &[kms::FB_DAMAGE_CLIPS, kms::IN_FORMATS]].concat();
    k.add_plane(Plane { id: PLANE, kind: kms::PRIMARY, crtcs: 1, formats, modifiers: vec![0], in_formats: IN_FORMATS_BLOB, props }, vec![]);
    k.add_crtc(CRTC, 0, None, &[], vec![(kms::VRR_ENABLED, 0)]);
    // DRM_MODE_ENCODER_NONE と DRM_MODE_CONNECTOR_Unknown
    k.add_enc(Encoder { id: ENCODER, typ: 0, crtcs: 1, clones: 1 });
    let props = vec![kms::DPMS, kms::LINK_STATUS, kms::NON_DESKTOP, kms::TILE, kms::CRTC_ID, kms::EDID];
    let (m, mm) = mode(s);
    k.add_conn(Connector { id: CONNECTOR, typ: 0, type_id: 1, encs: vec![0], enc: 0, connected: true, mm, modes: vec![m], edid: 0, props }, vec![]);
    k.ids_from(FIRST_ID);
    k.set_fbdev(CONSOLE, s.w, s.h, XRGB8888);
    k
}

impl crate::drm::Driver for Simple {
    fn version(&self) -> (&'static str, &'static str, &'static str, [u32; 3]) {
        ("simpledrm", "0", "DRM driver for simple-framebuffer platform devices", [1, 0, 0])
    }
    fn parent(&self) -> crate::sysfs::Parent {
        crate::sysfs::Parent::Fb
    }
    fn render(&self) -> bool {
        false
    }
    fn spec(&self, _nr: u32) -> Option<Spec> {
        None
    }
    fn ioctl(&self, _f: &DrmFile, _nr: u32, _a: &mut [u8]) -> Result<(), i64> {
        Err(-EINVAL)
    }
    fn idle(&self) {
        let dead = DEAD.get();
        while let Some(i) = dead.iter().position(|p| Rc::strong_count(p) == 1) {
            for &p in dead.swap_remove(i).iter() {
                kalloc::put(p);
            }
        }
    }
    fn open(&self) -> Option<Box<dyn Any>> {
        Some(Box::new(()))
    }
    /// 0 で埋めた RAM のページ (drm_gem_shmem_dumb_create)
    fn dumb(&self, f: &DrmFile, w: u32, h: u32, bpp: u32) -> Result<(Rc<Gem>, u32), i64> {
        let pitch = (w as usize * bpp as usize).div_ceil(8).next_multiple_of(4);
        let size = pitch.checked_mul(h as usize).filter(|&n| n > 0 && n <= BO_MAX).ok_or(-ENOMEM)?;
        let n = size.div_ceil(PGSIZE);
        let mut pages = Vec::with_capacity(n);
        for _ in 0..n {
            let Some(p) = kalloc::alloc() else {
                for p in pages {
                    kalloc::put(p);
                }
                return Err(-ENOMEM);
            };
            pages.push(p);
        }
        Ok((Gem::new(f.dev, n * PGSIZE, Box::new(Bo { pages: Rc::new(pages) })), pitch as u32))
    }
    fn kms(&self) -> &dyn kms::Driver {
        self
    }
}

impl kms::Driver for Simple {
    fn caps(&self) -> Caps {
        Caps { depth: 24, cursor: 64, modifiers: true, ..Caps::default() }
    }

    /// 映せる形で、dumb buffer の中におさまるもの (drm_gem_fb_init_with_funcs)。点は 4 バイトにそろっていること (Linux は見ない)
    fn fb(&self, k: &Kms, fb: &Fb) -> Result<Box<dyn Any>, i64> {
        let (gem, pitch, offset) = &fb.planes[0];
        if !k.planes[0].formats.contains(&fb.format) || fb.modifier != 0 || pitch % 4 != 0 || offset % 4 != 0 {
            return Err(-EINVAL);
        }
        let gem = gem.as_ref().ok_or(-2)?;
        let need = *offset as u64 + (fb.h as u64 - 1) * *pitch as u64 + fb.w as u64 * 4;
        if gem.obj::<Bo>().is_none() || need > gem.size as u64 {
            return Err(-EINVAL);
        }
        Ok(Box::new(()))
    }

    /// ファームウェアの決めた大きさだけ (drm_crtc_helper_mode_valid_fixed)
    fn mode_ok(&self, k: &Kms, _conn: usize, m: &Mode) -> bool {
        (m.hd as u32, m.vd as u32) == k.size.0
    }

    fn check(&self, k: &Kms, s: &State) -> Result<(), i64> {
        let p = &s.planes[0];
        let mode = s.crtcs[0].mode;
        if s.c_in != 0 && mode.is_some_and(|m| (m.hd as u32, m.vd as u32) != k.size.0) {
            return Err(-EINVAL);
        }
        if p.fb != 0 && s.p_in & 1 != 0 {
            // 拡大しない (ERANGE)、crtc ぜんぶ (drm_atomic_helper_check_plane_state)
            if (p.src[2], p.src[3]) != (p.dst.2 << 16, p.dst.3 << 16) {
                return Err(-ERANGE);
            }
            let m = mode.ok_or(-EINVAL)?;
            if p.dst != (0, 0, m.hd as u32, m.vd as u32) {
                return Err(-EINVAL);
            }
        }
        // モードのある crtc には primary がいる (drm_atomic_helper_check_crtc_primary_plane)
        if s.c_in != 0 && mode.is_some() && p.fb == 0 && !s.removing {
            return Err(-EINVAL);
        }
        Ok(())
    }

    fn commit(&self, k: &Kms, s: &State) -> Result<(), i64> {
        if s.p_in & 1 != 0 || s.c_in != 0 && s.needs_modeset(k, 0) {
            let (p, c) = (&s.planes[0], &s.crtcs[0]);
            match k.fbs.get(&p.fb).filter(|_| c.active && c.mode.is_some()) {
                None => {
                    fbcon::pause(true);
                    blank();
                }
                Some(fb) if fb.planes[0].0.is_none() => fbcon::pause(false),
                Some(fb) => {
                    fbcon::pause(true);
                    let (x, y) = (p.src[0] >> 16, p.src[1] >> 16);
                    show(fb, (x, y), &[(x, y, x + k.size.0.0, y + k.size.0.1)])?;
                }
            }
        }
        Ok(())
    }

    /// 変わった四角を 1 つずつ写す (drm_atomic_helper_dirtyfb と drm_atomic_for_each_plane_damage)
    fn dirty(&self, k: &Kms, id: u32, clips: &[(u32, u32, u32, u32)]) -> Result<(), i64> {
        let (p, c) = (&k.st.planes[0], &k.st.crtcs[0]);
        let Some(fb) = k.fbs.get(&id).filter(|fb| p.fb == id && c.active && c.mode.is_some() && fb.planes[0].0.is_some()) else { return Ok(()) };
        let (x, y) = (p.src[0] >> 16, p.src[1] >> 16);
        let all = [(x, y, x + k.size.0.0, y + k.size.0.1)];
        show(fb, (x, y), if clips.is_empty() { &all } else { clips })
    }
}

/// fb の中の四角 (x0, y0, x1, y1) を画面へ。画面の左上は fb の at。写すあいだは大きなロックを放す
fn show(fb: &Rc<Fb>, at: (u32, u32), rects: &[(u32, u32, u32, u32)]) -> Result<(), i64> {
    let fb = fb.clone();
    let (gem, pitch, offset) = &fb.planes[0];
    let pages = gem.as_ref().ok_or(-ENODEV)?.obj::<Bo>().ok_or(-ENODEV)?.pages.clone();
    crate::gpu::unlocked(|| {
        let g = OUT.lock();
        let Some(o) = g.as_ref() else { return };
        for r in rects {
            let (x0, y0) = (r.0.max(at.0), r.1.max(at.1));
            let (x1, y1) = (r.2.min(at.0 + o.s.w).min(fb.w), r.3.min(at.1 + o.s.h).min(fb.h));
            if x0 < x1 {
                for y in y0..y1 {
                    let from = *offset as usize + y as usize * *pitch as usize + x0 as usize * 4;
                    let to = o.va + ((y - at.1) as usize * o.s.stride as usize + (x0 - at.0) as usize) * 4;
                    line(o, &pages, from, to, (x1 - x0) as usize * 4, fb.format);
                }
            }
        }
        crate::arch::wmb();
    });
    Ok(())
}

/// 1 行: ページの並びの from から n バイトを、画面の to へ
fn line(o: &Out, pages: &[*mut u8], mut from: usize, mut to: usize, mut n: usize, format: u32) {
    while n > 0 {
        let k = (PGSIZE - from % PGSIZE).min(n);
        let Some(&p) = pages.get(from / PGSIZE) else { return };
        unsafe {
            let p = p.add(from % PGSIZE);
            if format == o.native {
                core::ptr::copy_nonoverlapping(p, to as *mut u8, k);
            } else {
                for i in 0..k / 4 {
                    (to as *mut u32).add(i).write_volatile(o.s.pixel((p as *const u32).add(i).read_volatile()));
                }
            }
        }
        (from, to, n) = (from + k, to + k, n - k);
    }
}

/// 黒に (drm_sysfb_plane_helper_atomic_disable)
fn blank() {
    if let Some(o) = OUT.lock().as_ref() {
        for y in 0..o.s.h as usize {
            unsafe { core::ptr::write_bytes((o.va + y * o.s.stride as usize * 4) as *mut u8, 0, o.s.w as usize * 4) };
        }
        crate::arch::wmb();
    }
}
