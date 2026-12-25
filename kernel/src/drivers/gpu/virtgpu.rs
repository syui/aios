// virtio-gpu の DRM (Linux の drivers/gpu/drm/virtio): drm.rs と kms.rs の、virtio-gpu だけの部分。デバイスへ送るのは gpu.rs
//
// virtio-gpu があれば置く (Linux と同じ)。3D (virgl: QEMU の virtio-gpu-gl-device) があれば、Mesa の virgl は renderD128 を開いて、
//   GETPARAM と GET_CAPS     ホストの力 (capset: ホストの GL が何をできるか) を聞く
//   RESOURCE_CREATE          GPU のメモリ (BO: GEM のもの) を作る。中身はカーネルのページで、ホストにも渡す (ATTACH_BACKING)
//   MAP と mmap              BO のページをそのままユーザーに見せる (MAP の答えのオフセットで DRM の fd を mmap)
//   EXECBUFFER               virgl の命令の列 (シェーダー、描く、写す) をホストへ (SUBMIT_3D)。終わりの印 (sync_file) を返す
//   WAIT                     BO を使う命令が終わるまで待つ
// を使う (Linux の virtgpu_ioctl.c、virtgpu_submit.c と同じ番号と形。test/drm-linux.sh の答え)。
// 命令はどれも、ホストが終えて答えるまで待つ (SUBMIT_3D には fence の印をつけるので、答えはホストが描き終えたとき)。
// だから返ったときには印 (sync_file) は終わっていて、WAIT は待たない (Linux は待たずに返して、あとで fence で知らせる:
// 速さはちがうが、見える答えは同じ)。長い SUBMIT_3D は大きなロックを放して待つ (gpu::unlocked)。
// 3D のない virtio-gpu (QEMU のふつうの virtio-gpu-device) では Linux の virtio_gpu の 2D のきまり: コンテキストは作らず、
// GETPARAM の 3D_FEATURES は 0、GET_CAPS と EXECBUFFER と TRANSFER_FROM_HOST は ENOSYS、RESOURCE_CREATE は 2D の形 (target 2、
// depth・array_size・last_level・nr_samples が 1 まで) だけで RESOURCE_CREATE_2D、TRANSFER_TO_HOST は TRANSFER_TO_HOST_2D
// (stride は見ない)。Mesa の virgl はここであきらめて llvmpipe で描く (test/drm-linux.sh の LINUX_GPU=2d の答え)
//
// 画面 0 は、Linux 6.18 の virtio_gpu と同じ番号のもので見せる: plane 33 (primary: XR24) と 34 (cursor: AR24)、crtc 37、
// connector 38 (Virtual-1)、encoder 39、EDID の blob 40、/dev/fb0 の framebuffer 41 (Linux の fbdev のもの)、HOTSPOT_X 35 と
// HOTSPOT_Y 36。モードは EDID から (edid.rs)。
//   primary     crtc 全体に、大きさをかえずに (SET_SCANOUT と RESOURCE_FLUSH)。dumb (CREATE_DUMB: 2D の資源、B8G8R8X8) は、
//               映すときと DIRTYFB でホストへ写す
//   cursor      AR24、拡大なし、どこへでも: virtio-gpu のカーソルのキューへ (UPDATE_CURSOR / MOVE_CURSOR)
// 映す命令もホストが終えるまで待つので、page flip の終わりもすぐ。はじめは /dev/fb0 を映していて (fb 41)、card0 の最後の
// ファイルを閉じると /dev/fb0 にもどす
use crate::cell::Bkl;
use crate::drm::{id_alloc, id_free, le32, le64, set32, set64, sync_file_fd, sync_file_fence, Device, DrmFile, Gem, GemObj, Spec};
use crate::edid::{self, Mode};
use crate::gpu;
use crate::kalloc;
use crate::kms::{self, Caps, Connector, Encoder, Fb, Kms, Plane, Prop, State, ARGB8888, I32_MAX, I32_MIN, PLANE_PROPS, P_SIGNED_RANGE, XRGB8888};
use crate::memlayout::{v2p, PGSIZE};
use crate::syncobj::{Fence, Pend};
use alloc::boxed::Box;
use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;
use core::any::Any;
use core::cell::Cell;

const ENOENT: i64 = 2;
const ENOMEM: i64 = 12;
const EFAULT: i64 = 14;
const ENODEV: i64 = 19;
const EINVAL: i64 = 22;
const ERANGE: i64 = 34;
const ENOSYS: i64 = 38;

// virtio-gpu の 3D の命令 (virtio_gpu.h)
const RESOURCE_UNREF: u32 = 0x0102;
const RESOURCE_ATTACH_BACKING: u32 = 0x0106;
const GET_CAPSET: u32 = 0x0109;
const CTX_CREATE: u32 = 0x0200;
const CTX_DESTROY: u32 = 0x0201;
const CTX_ATTACH_RESOURCE: u32 = 0x0202;
const CTX_DETACH_RESOURCE: u32 = 0x0203;
const RESOURCE_CREATE_3D: u32 = 0x0204;
const TRANSFER_TO_HOST_3D: u32 = 0x0205;
const TRANSFER_FROM_HOST_3D: u32 = 0x0206;
const SUBMIT_3D: u32 = 0x0207;
const RESP_OK_CAPSET: u32 = 0x1103;

// ioctl の番号 (virtgpu_drm.h)
const NR_MAP: u32 = 0x41;
const NR_EXECBUFFER: u32 = 0x42;
const NR_GETPARAM: u32 = 0x43;
const NR_RESOURCE_CREATE: u32 = 0x44;
const NR_RESOURCE_INFO: u32 = 0x45;
const NR_TRANSFER_FROM_HOST: u32 = 0x46;
const NR_TRANSFER_TO_HOST: u32 = 0x47;
const NR_WAIT: u32 = 0x48;
const NR_GET_CAPS: u32 = 0x49;
const NR_RESOURCE_CREATE_BLOB: u32 = 0x4a;
const NR_CONTEXT_INIT: u32 = 0x4b;

/// GEM の中身: ホストの資源と、そのページ
struct Bo {
    /// ホストの資源の番号
    res: u32,
    pages: Rc<Vec<*mut u8>>,
    /// dumb (CREATE_DUMB: ホストの 2D の資源。映すときにゲストのページから写す)
    dumb: bool,
}

impl GemObj for Bo {
    fn pages(&self) -> Result<(Rc<Vec<*mut u8>>, u64), i64> {
        Ok((self.pages.clone(), 0))
    }
}

impl Drop for Bo {
    /// 写し (mmap) がページを持っていることがあるので、すぐには返さない: idle が、だれも持たなくなってから返す
    fn drop(&mut self) {
        DEV.get().dead.push((self.res, self.pages.clone()));
    }
}

struct Dev {
    /// 使っている資源の番号 (1 は画面: gpu.rs)
    res: Vec<u32>,
    /// 使っているコンテキストの番号
    ctx: Vec<u32>,
    /// 次の fence の番号
    fence: u64,
    /// capset の中身 (id, 版, 中身): GET_CAPS で聞いたもの (Linux の capset の cache)
    caps: Vec<(u32, u32, Vec<u8>)>,
    /// 落ちた BO (資源の番号、ページ)
    dead: Vec<(u32, Rc<Vec<*mut u8>>)>,
}

static DEV: Bkl<Dev> = Bkl::new(Dev { res: Vec::new(), ctx: Vec::new(), fence: 0, caps: Vec::new(), dead: Vec::new() });

/// ファイルのコンテキストの番号 (開いたときに決め、はじめて使うときにホストに作る: Linux の virtio_gpu_create_context)
struct Ctx {
    id: u32,
    made: Cell<bool>,
}

struct Virtio {
    /// virtioN の N
    vdev: usize,
}

fn put32(b: &mut Vec<u8>, v: u32) {
    b.extend_from_slice(&v.to_le_bytes());
}

fn gpu() -> Result<&'static mut gpu::Gpu, i64> {
    gpu::get().ok_or(-ENODEV)
}

/// 答えのいらない命令 (答えの型は見ない: Linux もエラーの答えは dmesg に出すだけ)
fn send(req: &[u8]) -> Result<(), i64> {
    let mut r = [0u8; 24];
    gpu()?.call(req, &[], 0, 24, &mut r);
    Ok(())
}

/// BO を作る: size バイトのページ、create (資源の番号から作る命令) をホストへ、ページの並びを ATTACH_BACKING
/// (Linux の virtio_gpu_object_create)
fn alloc_bo(dev: &'static Device, size: usize, dumb: bool, create: impl FnOnce(u32) -> Vec<u8>) -> Result<Rc<Gem>, i64> {
    let g = gpu()?;
    let n = size.div_ceil(PGSIZE);
    // 1 ページに 256 項目の並びを、キューに入るだけ
    if n.div_ceil(PGSIZE / 16) + 2 > 256 {
        return Err(-ENOMEM);
    }
    let mut pages = Vec::with_capacity(n);
    for _ in 0..n {
        match kalloc::alloc() {
            Some(p) => pages.push(p),
            None => {
                for p in pages {
                    kalloc::put(p);
                }
                return Err(-ENOMEM);
            }
        }
    }
    let res = id_alloc(&mut DEV.get().res, 2);
    let _ = send(&create(res));
    // ページの並びをホストへ (ATTACH_BACKING: 項目は addr u64、len u32、padding u32)
    let mut lists = Vec::new();
    for chunk in pages.chunks(PGSIZE / 16) {
        let Some(l) = kalloc::alloc() else { break };
        let b = unsafe { core::slice::from_raw_parts_mut(l, PGSIZE) };
        for (k, &p) in chunk.iter().enumerate() {
            set64(b, k * 16, v2p(p as usize) as u64);
            set32(b, k * 16 + 8, PGSIZE as u32);
        }
        lists.push(l);
    }
    let bo = Bo { res, pages: Rc::new(pages), dumb };
    if lists.len() != n.div_ceil(PGSIZE / 16) {
        for l in lists {
            kalloc::put(l);
        }
        return Err(-ENOMEM);
    }
    let mut q = gpu::hdr3d(RESOURCE_ATTACH_BACKING, 0, 0, 0);
    put32(&mut q, res);
    put32(&mut q, n as u32);
    let mut r = [0u8; 24];
    g.call(&q, &lists, n * 16, 24, &mut r);
    for l in lists {
        kalloc::put(l);
    }
    Ok(Gem::new(dev, n * PGSIZE, Box::new(bo)))
}

/// /dev/dri を置く (gpu.rs が virtio-gpu を見つけたとき)。/sys の card0 と renderD128 は、その virtio の装置 (vdev:
/// virtioN の N) の下の drm/
pub fn init(g: &gpu::Gpu) {
    crate::fbcon::off("virtio_gpu");
    let dev = crate::drm::add(Box::new(Virtio { vdev: g.vdev }), |dev| modeset_init(dev, g));
    println!("drm: /dev/dri/card{} and renderD{} (virtio_gpu: {})", dev.index, 128 + dev.index, if g.virgl { "virgl" } else { "2D" });
}

/// 命令の列を写したカーネルのページ (落としたら返す)
struct Pages(Vec<*mut u8>);

impl Drop for Pages {
    fn drop(&mut self) {
        for &p in &self.0 {
            kalloc::put(p);
        }
    }
}

fn bo(f: &DrmFile, h: u32) -> Option<Rc<Gem>> {
    f.gem(h).filter(|g| g.obj::<Bo>().is_some())
}

fn res(g: &Gem) -> u32 {
    g.obj::<Bo>().map_or(0, |b| b.res)
}

/// ホストにこのファイルのコンテキストを作る (はじめて使うとき。名前はプロセスの名前: Linux と同じ)
fn context(f: &DrmFile) -> Result<u32, i64> {
    let c = f.data::<Ctx>();
    if !c.made.get() {
        let name = crate::proc::current().comm().as_bytes().to_vec();
        let mut q = gpu::hdr3d(CTX_CREATE, 0, 0, c.id);
        put32(&mut q, name.len().min(64) as u32);
        put32(&mut q, 0);
        let mut dbg = [0u8; 64];
        let n = name.len().min(64);
        dbg[..n].copy_from_slice(&name[..n]);
        q.extend_from_slice(&dbg);
        send(&q)?;
        c.made.set(true);
    }
    Ok(c.id)
}

fn ctx_resource(f: &DrmFile, typ: u32, g: &Gem) {
    let c = f.data::<Ctx>();
    if c.made.get() {
        let mut q = gpu::hdr3d(typ, 0, 0, c.id);
        put32(&mut q, res(g));
        put32(&mut q, 0);
        let _ = send(&q);
    }
}

impl crate::drm::Driver for Virtio {
    fn version(&self) -> (&'static str, &'static str, &'static str, [u32; 3]) {
        ("virtio_gpu", "0", "virtio GPU", [0, 1, 0])
    }
    fn parent(&self) -> crate::sysfs::Parent {
        crate::sysfs::Parent::Virtio(self.vdev)
    }
    fn spec(&self, nr: u32) -> Option<Spec> {
        Some((
            match nr {
                NR_MAP | NR_GETPARAM | NR_RESOURCE_INFO | NR_CONTEXT_INIT => 16,
                NR_EXECBUFFER => 64,
                NR_RESOURCE_CREATE => 56,
                NR_TRANSFER_FROM_HOST | NR_TRANSFER_TO_HOST => 44,
                NR_WAIT => 8,
                NR_GET_CAPS => 24,
                NR_RESOURCE_CREATE_BLOB => 48,
                _ => return None,
            },
            3,
            true,
            false,
        ))
    }
    fn ioctl(&self, f: &DrmFile, nr: u32, a: &mut [u8]) -> Result<(), i64> {
        match nr {
            NR_GETPARAM => getparam(a),
            NR_GET_CAPS => get_caps(a),
            NR_RESOURCE_CREATE => resource_create(f, a),
            NR_RESOURCE_INFO => {
                let g = bo(f, le32(a, 0)).ok_or(-ENOENT)?;
                set32(a, 4, res(&g));
                set32(a, 8, g.size as u32);
                set32(a, 12, 0);
                Ok(())
            }
            NR_MAP => {
                set64(a, 0, f.map_offset(le32(a, 8))?);
                Ok(())
            }
            NR_EXECBUFFER => execbuffer(f, a),
            NR_TRANSFER_FROM_HOST => transfer(f, a, TRANSFER_FROM_HOST_3D),
            NR_TRANSFER_TO_HOST => transfer(f, a, TRANSFER_TO_HOST_3D),
            // 命令はホストが終えてから返るので、待つものはない (NOWAIT でも EBUSY にならない)。flags は見ない (Linux 6.18 も)
            NR_WAIT => bo(f, le32(a, 0)).map(|_| ()).ok_or(-ENOENT),
            // blob の資源と、capset をえらんで作るコンテキストは、デバイスにない (RESOURCE_BLOB、CONTEXT_INIT が 0)
            _ => Err(-EINVAL),
        }
    }
    /// 落ちた BO のうち、写しもないものをホストから外してページを返す (Linux の virtio_gpu_cleanup_object)
    fn idle(&self) {
        let d = DEV.get();
        let mut i = 0;
        while i < d.dead.len() {
            if Rc::strong_count(&d.dead[i].1) > 1 {
                i += 1;
                continue;
            }
            let (res, pages) = d.dead.swap_remove(i);
            let mut q = gpu::hdr3d(RESOURCE_UNREF, 0, 0, 0);
            put32(&mut q, res);
            put32(&mut q, 0);
            let _ = send(&q);
            for &p in pages.iter() {
                kalloc::put(p);
            }
            id_free(&mut d.res, res);
        }
    }
    fn open(&self) -> Option<Box<dyn Any>> {
        Some(Box::new(Ctx { id: id_alloc(&mut DEV.get().ctx, 1), made: Cell::new(false) }))
    }
    fn close(&self, f: &DrmFile) {
        let c = f.data::<Ctx>();
        if c.made.get() {
            let _ = send(&gpu::hdr3d(CTX_DESTROY, 0, 0, c.id));
        }
        id_free(&mut DEV.get().ctx, c.id);
    }
    fn attach(&self, f: &DrmFile, g: &Gem) {
        ctx_resource(f, CTX_ATTACH_RESOURCE, g);
    }
    fn detach(&self, f: &DrmFile, g: &Gem) {
        ctx_resource(f, CTX_DETACH_RESOURCE, g);
    }
    /// 2D の資源 (B8G8R8X8)。32 bpp だけ (virtio_gpu_mode_dumb_create)
    fn dumb(&self, f: &DrmFile, w: u32, h: u32, bpp: u32) -> Result<(Rc<Gem>, u32), i64> {
        if bpp != 32 {
            return Err(-EINVAL);
        }
        if gpu()?.virgl {
            context(f)?;
        }
        let gem = alloc_bo(f.dev, w as usize * 4 * h as usize, true, |res| {
            let mut q = gpu::hdr3d(gpu::RESOURCE_CREATE_2D, 0, 0, 0);
            for v in [res, gpu::FORMAT_XRGB, w, h] {
                put32(&mut q, v);
            }
            q
        })?;
        Ok((gem, w * 4))
    }
    fn kms(&self) -> &dyn kms::Driver {
        self
    }
}

/// RESOURCE_CREATE (drm_virtgpu_resource_create): target, format, bind, width, height, depth, array_size, last_level,
/// nr_samples, flags, bo_handle (答え), res_handle (答え), size, stride
fn resource_create(f: &DrmFile, a: &mut [u8]) -> Result<(), i64> {
    let size = match le32(a, 48) as usize {
        0 => PGSIZE,
        n => n,
    };
    // 3D がなければ 2D の資源だけ (virtio_gpu_resource_create_ioctl: target 2 = PIPE_TEXTURE_2D)
    if !gpu()?.virgl {
        if le32(a, 20) > 1 || le32(a, 32) > 1 || le32(a, 28) > 1 || le32(a, 0) != 2 || le32(a, 24) > 1 {
            return Err(-EINVAL);
        }
        let (format, w, h) = (le32(a, 4), le32(a, 12), le32(a, 16));
        let bo = alloc_bo(f.dev, size, false, |res| {
            let mut q = gpu::hdr3d(gpu::RESOURCE_CREATE_2D, 0, 0, 0);
            for v in [res, format, w, h] {
                put32(&mut q, v);
            }
            q
        })?;
        let res = res(&bo);
        let h = f.new_handle(bo);
        set32(a, 40, h);
        set32(a, 44, res);
        return Ok(());
    }
    let ctx = context(f)?;
    let bo = alloc_bo(f.dev, size, false, |res| {
        let mut q = gpu::hdr3d(RESOURCE_CREATE_3D, 0, 0, ctx);
        put32(&mut q, res);
        for i in 0..9 {
            put32(&mut q, le32(a, i * 4));
        }
        // flags と padding
        put32(&mut q, le32(a, 36));
        put32(&mut q, 0);
        q
    })?;
    let res = res(&bo);
    let h = f.new_handle(bo);
    set32(a, 40, h);
    set32(a, 44, res);
    Ok(())
}

/// EXECBUFFER (drm_virtgpu_execbuffer): flags, size, command, bo_handles, num_bo_handles, fence_fd, ring_idx,
/// syncobj_stride, num_in_syncobjs, num_out_syncobjs, in_syncobjs, out_syncobjs
fn execbuffer(f: &DrmFile, a: &mut [u8]) -> Result<(), i64> {
    const FENCE_FD_IN: u32 = 1;
    const FENCE_FD_OUT: u32 = 2;
    const RING_IDX: u32 = 4;
    // 3D がなければ何も見ずに ENOSYS (virtio_gpu_execbuffer_ioctl)
    if !gpu()?.virgl {
        return Err(-ENOSYS);
    }
    let flags = le32(a, 0);
    let size = le32(a, 4) as usize;
    let (cmd, handles, nh) = (le64(a, 8) as usize, le64(a, 16) as usize, le32(a, 24) as usize);
    let fence_fd = le32(a, 28) as i32;
    if flags & !(FENCE_FD_IN | FENCE_FD_OUT | RING_IDX) != 0 {
        return Err(-EINVAL);
    }
    // ring はコンテキストを capset で作ったときだけ (CONTEXT_INIT がないので、ない)
    if flags & RING_IDX != 0 {
        return Err(-EINVAL);
    }
    let ctx = context(f)?;
    let me = crate::proc::current();
    // ここから Linux の virtio_gpu_init_submit と同じ順: 命令が使う BO (ホストが終えるまで落とさない)
    if nh > crate::syncobj::EXEC_MAX as usize {
        return Err(-ENOMEM);
    }
    let mut hb = vec![0u8; nh * 4];
    if nh > 0 {
        me.pt().copy_in(&mut hb, handles).ok_or(-EFAULT)?;
    }
    let mut bos = Vec::with_capacity(nh);
    for i in 0..nh {
        bos.push(bo(f, le32(&hb, i * 4)).ok_or(-ENOENT)?);
    }
    // 命令の列をカーネルのページへ
    let n = size.div_ceil(PGSIZE);
    if n + 2 > 256 {
        return Err(-ENOMEM);
    }
    let mut pages = Pages(Vec::with_capacity(n));
    for i in 0..n {
        let p = kalloc::alloc_dirty().ok_or(-ENOMEM)?;
        pages.0.push(p);
        let len = (size - i * PGSIZE).min(PGSIZE);
        let b = unsafe { core::slice::from_raw_parts_mut(p, len) };
        me.pt().copy_in(b, cmd + i * PGSIZE).ok_or(-EFAULT)?;
    }
    // 終わりの印の fd は先に作っておく (fd が足りなければ出さない: Linux の get_unused_fd_flags)。しくじったら閉じる
    let d = DEV.get();
    d.fence += 1;
    let fence = d.fence;
    let done = Pend::new("virtio_gpu", "controlq".into(), 1, fence);
    let out_fd = if flags & FENCE_FD_OUT != 0 { Some(sync_file_fd(Fence::Pend(done.clone()))?) } else { None };
    let undo = |e: i64| {
        if let Some(fd) = out_fd {
            drop(crate::proc::current().files().set(fd, None));
        }
        e
    };
    // syncobj (out: parse_post_deps、in: parse_deps)
    let (stride, n_in, n_out) = (le32(a, 36), le32(a, 40), le32(a, 44));
    let post = crate::syncobj::exec_out(&f.syncobjs, le64(a, 56), stride, n_out).map_err(undo)?;
    let reset = crate::syncobj::exec_in(&f.syncobjs, le64(a, 48), stride, n_in).map_err(undo)?;
    // 前の印 (sync_file) が終わるまで待つ
    if flags & FENCE_FD_IN != 0 {
        sync_file_fence(fence_fd).ok_or(-EINVAL).and_then(|f| f.wait()).map_err(undo)?;
    }
    let mut q = gpu::hdr3d(SUBMIT_3D, gpu::FLAG_FENCE, fence, ctx);
    put32(&mut q, size as u32);
    put32(&mut q, 0);
    let g = gpu()?;
    let mut r = [0u8; 24];
    // ホストが描き終えるまで (fence の答え)。大きなロックは放す
    gpu::unlocked(|| g.call(&q, &pages.0, size, 24, &mut r));
    done.signal(0);
    drop(pages);
    drop(bos);
    if let Some(fd) = out_fd {
        set32(a, 28, fd as u32);
    }
    // out の syncobj に終わった fence を (点があれば timeline に)、それから in の RESET のものを空に (Linux の
    // process_post_deps と cleanup_submit の順)
    let done = Fence::Pend(done);
    for (s, point) in post {
        if point != 0 { s.add_point(done.clone(), point) } else { s.replace(Some(done.clone())) }
    }
    for s in reset {
        s.replace(None);
    }
    Ok(())
}

/// TRANSFER_FROM_HOST / TO_HOST (drm_virtgpu_3d_transfer_*): bo_handle, box (x, y, z, w, h, d), level, offset, stride,
/// layer_stride。blob でない資源では stride と layer_stride は 0 (Linux と同じく、ほかは EINVAL)
fn transfer(f: &DrmFile, a: &mut [u8], typ: u32) -> Result<(), i64> {
    // 3D がなければ、ホストからは読めない (ENOSYS)。ホストへは TRANSFER_TO_HOST_2D (box の x, y, w, h と offset)
    if !gpu()?.virgl {
        if typ == TRANSFER_FROM_HOST_3D {
            return Err(-ENOSYS);
        }
        let bo = bo(f, le32(a, 0)).ok_or(-ENOENT)?;
        gpu()?.transfer_2d(res(&bo), le32(a, 4), le32(a, 8), le32(a, 16), le32(a, 20), le32(a, 32) as u64);
        return Ok(());
    }
    let ctx = context(f)?;
    let bo = bo(f, le32(a, 0)).ok_or(-ENOENT)?;
    if le32(a, 36) != 0 || le32(a, 40) != 0 {
        return Err(-EINVAL);
    }
    let d = DEV.get();
    d.fence += 1;
    let mut q = gpu::hdr3d(typ, gpu::FLAG_FENCE, d.fence, ctx);
    for i in 0..6 {
        put32(&mut q, le32(a, 4 + i * 4));
    }
    q.extend_from_slice(&(le32(a, 32) as u64).to_le_bytes());
    put32(&mut q, res(&bo));
    put32(&mut q, le32(a, 28));
    put32(&mut q, 0);
    put32(&mut q, 0);
    let g = gpu()?;
    let mut r = [0u8; 24];
    gpu::unlocked(|| g.call(&q, &[], 0, 24, &mut r));
    Ok(())
}

/// GETPARAM (drm_virtgpu_getparam): param と、答えの int を書く場所
fn getparam(a: &mut [u8]) -> Result<(), i64> {
    let g = gpu()?;
    let v: u32 = match le64(a, 0) {
        // 3D_FEATURES
        1 => g.virgl as u32,
        // CAPSET_QUERY_FIX
        2 => 1,
        // RESOURCE_BLOB、HOST_VISIBLE、CROSS_DEVICE、CONTEXT_INIT: デバイスにない (feature をえらんでいない)
        3..=6 => 0,
        // SUPPORTED_CAPSET_IDs
        7 => g.capsets.iter().fold(0, |m, c| if c.0 < 32 { m | 1 << c.0 } else { m }),
        // EXPLICIT_DEBUG_NAME (CONTEXT_INIT があるときだけ)
        8 => 0,
        _ => return Err(-EINVAL),
    };
    crate::proc::current().pt().copy_out(le64(a, 8) as usize, &v.to_le_bytes()).ok_or(-EFAULT)?;
    Ok(())
}

/// GET_CAPS (drm_virtgpu_get_caps): cap_set_id、cap_set_ver、addr、size。ホストの capset を、小さいほうの大きさだけ写す
fn get_caps(a: &mut [u8]) -> Result<(), i64> {
    let g = gpu()?;
    let (id, ver, addr, size) = (le32(a, 0), le32(a, 4), le64(a, 8) as usize, le32(a, 16) as usize);
    if g.capsets.is_empty() {
        return Err(-ENOSYS);
    }
    if size == 0 {
        return Err(-EINVAL);
    }
    let &(_, _, max) = g.capsets.iter().find(|c| c.0 == id && c.1 >= ver).ok_or(-EINVAL)?;
    let d = DEV.get();
    if !d.caps.iter().any(|c| c.0 == id && c.1 == ver) {
        let mut q = gpu::hdr3d(GET_CAPSET, 0, 0, 0);
        put32(&mut q, id);
        put32(&mut q, ver);
        let len = 24 + max as usize;
        let mut r = vec![0u8; len];
        if g.call(&q, &[], 0, len, &mut r) != RESP_OK_CAPSET {
            return Err(-EINVAL);
        }
        d.caps.push((id, ver, r[24..].to_vec()));
    }
    // 写しを渡す (フォルトで眠るあいだに、ほかの人が caps に足すと動く)
    let c = d.caps.iter().find(|c| c.0 == id && c.1 == ver).unwrap().2.clone();
    crate::proc::current().pt().copy_out(addr, &c[..size.min(c.len())]).ok_or(-EFAULT)?;
    Ok(())
}

// ---- 画面 (virtgpu_display.c、virtgpu_plane.c) ----

const PLANE_PRIMARY: u32 = 33;
const PLANE_CURSOR: u32 = 34;
const HOTSPOT_X: u32 = 35;
const HOTSPOT_Y: u32 = 36;
const CRTC: u32 = 37;
const CONNECTOR: u32 = 38;
const ENCODER: u32 = 39;
const EDID_BLOB: u32 = 40;
const FBDEV: u32 = 41;
/// ユーザーの framebuffer と blob の番号の始まり
const FIRST_ID: u32 = 42;

static PROPS: [Prop; 2] = [
    Prop { id: HOTSPOT_X, name: "HOTSPOT_X", flags: P_SIGNED_RANGE, values: &[I32_MIN, I32_MAX], enums: &[] },
    Prop { id: HOTSPOT_Y, name: "HOTSPOT_Y", flags: P_SIGNED_RANGE, values: &[I32_MIN, I32_MAX], enums: &[] },
];

/// 画面 1 つ分 (virtio_gpu_modeset_init): はじめは /dev/fb0 を映している
fn modeset_init(dev: &'static Device, g: &gpu::Gpu) -> Kms {
    let mut k = Kms::new(dev, ((32, 32), (edid::MAX, edid::MAX)), &PROPS);
    for (id, kind, format, more) in [(PLANE_PRIMARY, kms::PRIMARY, XRGB8888, &[kms::FB_DAMAGE_CLIPS][..]), (PLANE_CURSOR, kms::CURSOR, ARGB8888, &[HOTSPOT_X, HOTSPOT_Y])] {
        let extra = more.iter().filter(|&&p| p >= HOTSPOT_X).map(|&p| (p, 0)).collect();
        let props = [&PLANE_PROPS[..], more].concat();
        k.add_plane(Plane { id, kind, crtcs: 1, formats: vec![format], modifiers: vec![], in_formats: 0, props }, extra);
    }
    k.add_crtc(CRTC, 0, Some(1), &[], vec![(kms::VRR_ENABLED, 0)]);
    // DRM_MODE_ENCODER_VIRTUAL (5) と DRM_MODE_CONNECTOR_VIRTUAL (15) の 1 番 (Virtual-1)
    k.add_enc(Encoder { id: ENCODER, typ: 5, crtcs: 1, clones: 1 });
    let edid = if g.edid.is_empty() { 0 } else { k.keep_blob(EDID_BLOB, &g.edid) };
    let props = vec![kms::DPMS, kms::LINK_STATUS, kms::NON_DESKTOP, kms::TILE, kms::CRTC_ID, kms::EDID];
    let modes = edid::modes(&g.edid, g.info.0, g.info.1);
    k.add_conn(Connector { id: CONNECTOR, typ: 15, type_id: 1, encs: vec![0], enc: 0, connected: true, mm: edid::size_mm(&g.edid), modes, edid, props }, vec![]);
    k.ids_from(FIRST_ID);
    k.set_fbdev(FBDEV, g.width, g.height, XRGB8888);
    k
}

impl kms::Driver for Virtio {
    fn caps(&self) -> Caps {
        Caps { cursor: 64, virt: true, ..Caps::default() }
    }

    /// XRGB8888 と ARGB8888 だけ、ハンドルがなければ EINVAL (virtio_gpu_user_framebuffer_create)
    fn fb(&self, _k: &Kms, fb: &Fb) -> Result<Box<dyn Any>, i64> {
        if fb.format != XRGB8888 && fb.format != ARGB8888 {
            return Err(-ENOENT);
        }
        fb.planes[0].0.as_ref().ok_or(-EINVAL)?;
        Ok(Box::new(()))
    }

    /// preferred のモードは画面の大きさの 16 以内 (virtio_gpu_conn_mode_valid)
    fn mode_ok(&self, _k: &Kms, _conn: usize, m: &Mode) -> bool {
        if m.typ & edid::TYPE_PREFERRED == 0 || (m.hd, m.vd) == (1024, 768) {
            return true;
        }
        let (w, h) = gpu::get().map_or((0, 0), |g| g.info);
        m.hd as u32 <= w && m.hd as u32 + 16 >= w && m.vd as u32 <= h && m.vd as u32 + 16 >= h
    }

    fn check(&self, _k: &Kms, s: &State) -> Result<(), i64> {
        // 拡大はしない (ERANGE)、primary は crtc 全体 (virtio_gpu_plane_atomic_check)
        for (i, p) in s.planes.iter().enumerate() {
            if p.fb == 0 || s.p_in & 1 << i == 0 {
                continue;
            }
            if p.src[2] >> 16 != p.dst.2 || p.src[3] >> 16 != p.dst.3 || p.src[2] & 0xffff != 0 || p.src[3] & 0xffff != 0 {
                return Err(-ERANGE);
            }
            if i == 0 {
                let m = s.crtcs[0].mode.ok_or(-EINVAL)?;
                if p.dst != (0, 0, m.hd as u32, m.vd as u32) {
                    return Err(-EINVAL);
                }
            }
        }
        // モードのある crtc には primary がいる (drm_atomic_helper_check_crtc_primary_plane)
        if s.c_in != 0 && s.crtcs[0].mode.is_some() && s.planes[0].fb == 0 && !s.removing {
            return Err(-EINVAL);
        }
        Ok(())
    }

    fn commit(&self, k: &Kms, s: &State) -> Result<(), i64> {
        if s.p_in & 1 != 0 || s.c_in != 0 && s.needs_modeset(k, 0) {
            present(k, s, None);
        }
        cursor_update(k, s);
        Ok(())
    }

    /// 変わった四角を画面へ (drm_atomic_helper_dirtyfb: 四角はまとめて 1 つの外枠に)
    fn dirty(&self, k: &Kms, fb: u32, clips: &[(u32, u32, u32, u32)]) -> Result<(), i64> {
        let (p, c) = (&k.st.planes[0], &k.st.crtcs[0]);
        let Some(m) = c.mode.filter(|_| p.fb == fb) else { return Ok(()) };
        if clips.is_empty() {
            present(k, &k.st, None);
            return Ok(());
        }
        let (x0, y0) = (p.src[0] >> 16, p.src[1] >> 16);
        let (x1, y1) = (x0 + m.hd as u32, y0 + m.vd as u32);
        let inside = clips.iter().map(|c| (c.0.max(x0), c.1.max(y0), c.2.min(x1), c.3.min(y1))).filter(|c| c.0 < c.2 && c.1 < c.3);
        if let Some((a, b, c, d)) = inside.reduce(|p, q| (p.0.min(q.0), p.1.min(q.1), p.2.max(q.2), p.3.max(q.3))) {
            present(k, &k.st, Some((a, b, c - a, d - b)));
        }
        Ok(())
    }
}

/// s の primary plane を画面へ (virtio_gpu_primary_plane_update)。dirty は framebuffer の中の変わった四角 (なければ全部)
fn present(k: &Kms, s: &State, dirty: Option<(u32, u32, u32, u32)>) {
    let Some(g) = gpu::get() else { return };
    let (p, c) = (&s.planes[0], &s.crtcs[0]);
    let (Some(m), Some(fb), true) = (c.mode, k.fbs.get(&p.fb), c.active) else {
        g.scanout(0, 0, 0, 0, 0);
        return;
    };
    let (w, h) = (m.hd as u32, m.vd as u32);
    let (px, py) = (p.src[0] >> 16, p.src[1] >> 16);
    let (x, y, dw, dh) = dirty.unwrap_or((px, py, w, h));
    let (gem, pitch, offset) = &fb.planes[0];
    let Some(bo) = gem.as_ref().and_then(|g| g.obj::<Bo>()) else {
        // /dev/fb0 (資源 1): ページはもうホストへ写してある
        g.scanout(1, px, py, w, h);
        g.flush_all();
        return;
    };
    if bo.dumb {
        // dumb (2D の資源) は、ゲストのページからホストへ写す
        g.transfer_2d(bo.res, x, y, dw, dh, *offset as u64 + y as u64 * *pitch as u64 + x as u64 * 4);
    }
    g.scanout(bo.res, px, py, w, h);
    g.flush_res(bo.res, x, y, dw, dh);
}

/// カーソルをホストへ (virtio_gpu_cursor_plane_update): 絵がかわれば資源を写して UPDATE_CURSOR、位置だけなら MOVE_CURSOR
fn cursor_update(k: &Kms, s: &State) {
    let Some(g) = gpu::get() else { return };
    let (c, old) = (&s.planes[1], &k.st.planes[1]);
    let (x, y, w, h) = c.dst;
    if c.fb != old.fb {
        let mut res = 0;
        if let Some(fb) = k.fbs.get(&c.fb)
            && let Some(bo) = fb.planes[0].0.as_ref().and_then(|g| g.obj::<Bo>())
        {
            if bo.dumb {
                g.transfer_2d(bo.res, 0, 0, w.min(fb.w), h.min(fb.h), fb.planes[0].2 as u64);
            }
            res = bo.res;
        }
        let hot = |p| kms::extra(&c.extra, p).unwrap_or(0) as u32;
        g.cursor(true, res, x, y, (hot(HOTSPOT_X), hot(HOTSPOT_Y)));
    } else if c.fb != 0 && (x, y) != (old.dst.0, old.dst.1) {
        g.cursor(false, 0, x, y, (0, 0));
    }
}
