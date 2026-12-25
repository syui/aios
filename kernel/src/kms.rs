// KMS (Linux の drivers/gpu/drm の drm_mode_*、drm_crtc.c、drm_plane.c、drm_framebuffer.c、drm_connector.c、drm_property.c、
// drm_atomic*.c) の、どの GPU でも同じ部分: 画面に出す口 (/dev/dri/cardN の MODE_* の ioctl)。
//
// 画面は plane (primary、cursor、overlay) → crtc (走査) → encoder → connector (モニター) でできていて、それぞれいくつあるか、
// 番号、形、プロパティはドライバが決める (Kms を作って渡す)。いまの様子 (State) の写しにかえるところをあて、たしかめ (check)、
// ドライバが映して (commit)、いまの様子にする。古い ioctl (SETCRTC、PAGE_FLIP、SETPLANE、CURSOR、DPMS ...) も、Linux の
// drm_atomic_helper と同じく、みなこの 1 つの道を通る。
//   framebuffer   ADDFB / ADDFB2 で GEM のハンドルから作る。形 (format と modifier) はドライバの plane が受けるもの
//   できごと      PAGE_FLIP と atomic の EVENT は、ドライバが映し終えたら FLIP_COMPLETE (read で読む。vblank はないので数は 0)。
//                 すぐ映し終えるもの (virtio-gpu) はすぐ、そうでないもの (NVIDIA) は flip_done が来たとき
//   fence         IN_FENCE_FD は映す前に待ち (ドライバが自分で待てるなら渡す)、OUT_FENCE_PTR は映し終えたら終わる sync_file
//   lock          Kms は眠れるロック (Held) が守る: 映す命令は大きなロックを放して眠ることがあるので (Linux の
//                 mode_config.mutex と drm_modeset_lock)。ファイルを閉じたときの片づけは、ロックがあいてから
// atomic のプロパティ (番号 9〜23) は DRM_CLIENT_CAP_ATOMIC を言ったファイルにだけ見える。仮想の GPU のカーソルの plane は、
// CURSOR_PLANE_HOTSPOT を言わない atomic のファイルには見せない。
// まだ: vblank (WAIT_VBLANK は EOPNOTSUPP: virtio_gpu も nvidia-drm も同じ)、gamma と色の表、lease、hotplug の uevent
use crate::cell::Bkl;
use crate::drm::{le32, le64, set32, set64, Device, DrmFile, Events, Gem};
use crate::edid::{self, Mode};
use crate::syncobj::{Fence, Pend};
use alloc::boxed::Box;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::format;
use alloc::rc::Rc;
use alloc::vec;
use alloc::vec::Vec;
use core::any::Any;
use core::cell::Cell;

const ENOENT: i64 = 2;
const ENOMEM: i64 = 12;
const EFAULT: i64 = 14;
const EBUSY: i64 = 16;
const EINVAL: i64 = 22;
const ENOSPC: i64 = 28;
const ERANGE: i64 = 34;
const ENOSYS: i64 = 38;
const EPERM: i64 = 1;

const OBJ_CRTC: u32 = 0xcccc_cccc;
const OBJ_CONNECTOR: u32 = 0xc0c0_c0c0;
const OBJ_ENCODER: u32 = 0xe0e0_e0e0;
const OBJ_PROPERTY: u32 = 0xb0b0_b0b0;
const OBJ_FB: u32 = 0xfbfb_fbfb;
const OBJ_BLOB: u32 = 0xbbbb_bbbb;
const OBJ_PLANE: u32 = 0xeeee_eeee;

pub const fn fourcc(s: &[u8; 4]) -> u32 {
    s[0] as u32 | (s[1] as u32) << 8 | (s[2] as u32) << 16 | (s[3] as u32) << 24
}
pub const XRGB8888: u32 = fourcc(b"XR24");
pub const ARGB8888: u32 = fourcc(b"AR24");

// plane の種類 (type のプロパティの値)
pub const OVERLAY: u8 = 0;
pub const PRIMARY: u8 = 1;
pub const CURSOR: u8 = 2;

// プロパティの形 (DRM_MODE_PROP_*)
pub const P_RANGE: u32 = 1 << 1;
pub const P_IMMUTABLE: u32 = 1 << 2;
pub const P_ENUM: u32 = 1 << 3;
pub const P_BLOB: u32 = 1 << 4;
pub const P_BITMASK: u32 = 1 << 5;
const P_OBJECT: u32 = 1 << 6;
pub const P_SIGNED_RANGE: u32 = 2 << 6;
/// DRM_MODE_PROP_EXTENDED_TYPE (OBJECT と SIGNED_RANGE はこの中の数)
const P_EXT: u32 = 0xffc0;
/// atomic を言ったファイルにだけ見えるもの
const P_ATOMIC: u32 = 0x8000_0000;

pub struct Prop {
    pub id: u32,
    pub name: &'static str,
    pub flags: u32,
    pub values: &'static [u64],
    pub enums: &'static [(u64, &'static str)],
}

pub const I32_MIN: u64 = i32::MIN as i64 as u64;
pub const I32_MAX: u64 = i32::MAX as u64;
pub const U32_MAX: u64 = u32::MAX as u64;
const NEG1: u64 = -1i64 as u64;

// どの GPU にもあるもの (drm_mode_create_standard_properties の順で、番号も Linux と同じ)。ほかは State の extra に入れて、
// ドライバが読む
pub const EDID: u32 = 1;
pub const DPMS: u32 = 2;
pub const TILE: u32 = 4;
pub const LINK_STATUS: u32 = 5;
pub const NON_DESKTOP: u32 = 6;
const TYPE: u32 = 8;
const SRC_X: u32 = 9;
const SRC_H: u32 = 12;
const CRTC_X: u32 = 13;
const CRTC_Y: u32 = 14;
const CRTC_W: u32 = 15;
const CRTC_H: u32 = 16;
const FB_ID: u32 = 17;
const IN_FENCE_FD: u32 = 18;
const OUT_FENCE_PTR: u32 = 19;
pub const CRTC_ID: u32 = 20;
pub const FB_DAMAGE_CLIPS: u32 = 21;
const ACTIVE: u32 = 22;
const MODE_ID: u32 = 23;
pub const VRR_ENABLED: u32 = 24;
pub const IN_FORMATS: u32 = 30;
/// plane のはじめのもの (__drm_universal_plane_init の順)
pub const PLANE_PROPS: [u32; 12] = [TYPE, FB_ID, IN_FENCE_FD, CRTC_ID, CRTC_X, CRTC_Y, CRTC_W, CRTC_H, SRC_X, 10, 11, SRC_H];
/// crtc のはじめのもの (__drm_crtc_init_with_planes の順)
pub const CRTC_PROPS: [u32; 4] = [ACTIVE, MODE_ID, OUT_FENCE_PTR, VRR_ENABLED];

pub static STANDARD: [Prop; 23] = [
    Prop { id: EDID, name: "EDID", flags: P_BLOB | P_IMMUTABLE, values: &[], enums: &[] },
    Prop { id: DPMS, name: "DPMS", flags: P_ENUM, values: &[0, 1, 2, 3], enums: &[(0, "On"), (1, "Standby"), (2, "Suspend"), (3, "Off")] },
    Prop { id: TILE, name: "TILE", flags: P_BLOB | P_IMMUTABLE, values: &[], enums: &[] },
    Prop { id: LINK_STATUS, name: "link-status", flags: P_ENUM, values: &[0, 1], enums: &[(0, "Good"), (1, "Bad")] },
    Prop { id: NON_DESKTOP, name: "non-desktop", flags: P_RANGE | P_IMMUTABLE, values: &[0, 1], enums: &[] },
    Prop { id: TYPE, name: "type", flags: P_ENUM | P_IMMUTABLE, values: &[0, 1, 2], enums: &[(0, "Overlay"), (1, "Primary"), (2, "Cursor")] },
    Prop { id: SRC_X, name: "SRC_X", flags: P_ATOMIC | P_RANGE, values: &[0, U32_MAX], enums: &[] },
    Prop { id: 10, name: "SRC_Y", flags: P_ATOMIC | P_RANGE, values: &[0, U32_MAX], enums: &[] },
    Prop { id: 11, name: "SRC_W", flags: P_ATOMIC | P_RANGE, values: &[0, U32_MAX], enums: &[] },
    Prop { id: SRC_H, name: "SRC_H", flags: P_ATOMIC | P_RANGE, values: &[0, U32_MAX], enums: &[] },
    Prop { id: CRTC_X, name: "CRTC_X", flags: P_ATOMIC | P_SIGNED_RANGE, values: &[I32_MIN, I32_MAX], enums: &[] },
    Prop { id: CRTC_Y, name: "CRTC_Y", flags: P_ATOMIC | P_SIGNED_RANGE, values: &[I32_MIN, I32_MAX], enums: &[] },
    Prop { id: CRTC_W, name: "CRTC_W", flags: P_ATOMIC | P_RANGE, values: &[0, I32_MAX], enums: &[] },
    Prop { id: CRTC_H, name: "CRTC_H", flags: P_ATOMIC | P_RANGE, values: &[0, I32_MAX], enums: &[] },
    Prop { id: FB_ID, name: "FB_ID", flags: P_ATOMIC | P_OBJECT, values: &[OBJ_FB as u64], enums: &[] },
    Prop { id: IN_FENCE_FD, name: "IN_FENCE_FD", flags: P_ATOMIC | P_SIGNED_RANGE, values: &[NEG1, I32_MAX], enums: &[] },
    Prop { id: OUT_FENCE_PTR, name: "OUT_FENCE_PTR", flags: P_ATOMIC | P_RANGE, values: &[0, u64::MAX], enums: &[] },
    Prop { id: CRTC_ID, name: "CRTC_ID", flags: P_ATOMIC | P_OBJECT, values: &[OBJ_CRTC as u64], enums: &[] },
    Prop { id: FB_DAMAGE_CLIPS, name: "FB_DAMAGE_CLIPS", flags: P_ATOMIC | P_BLOB, values: &[], enums: &[] },
    Prop { id: ACTIVE, name: "ACTIVE", flags: P_ATOMIC | P_RANGE, values: &[0, 1], enums: &[] },
    Prop { id: MODE_ID, name: "MODE_ID", flags: P_ATOMIC | P_BLOB, values: &[], enums: &[] },
    Prop { id: VRR_ENABLED, name: "VRR_ENABLED", flags: P_RANGE, values: &[0, 1], enums: &[] },
    Prop { id: IN_FORMATS, name: "IN_FORMATS", flags: P_BLOB | P_IMMUTABLE, values: &[], enums: &[] },
];

/// GET_CAP の KMS のもの
#[derive(Default)]
pub struct Caps {
    /// DUMB_PREFERRED_DEPTH、DUMB_PREFER_SHADOW、ASYNC_PAGE_FLIP、ATOMIC_ASYNC_PAGE_FLIP
    pub depth: u64,
    pub shadow: bool,
    pub async_flip: bool,
    pub atomic_async: bool,
    /// CURSOR_WIDTH と CURSOR_HEIGHT (Linux は決めていなければ 64)
    pub cursor: u64,
    /// ADDFB2_MODIFIERS
    pub modifiers: bool,
    /// 仮想の GPU (DRIVER_CURSOR_HOTSPOT): カーソルの plane は、hotspot を言わない atomic のファイルには見せない
    pub virt: bool,
}

/// GPU ごとの部分 (Linux の drm_mode_config_funcs と drm_*_helper_funcs)
pub trait Driver {
    fn caps(&self) -> Caps;
    /// 映す命令が大きなロックを放して眠る (ファイルを閉じた片づけは later で)
    fn sleeps(&self) -> bool {
        false
    }
    /// 片づけ (run) を、別のスレッドで
    fn later(&self, _dev: &'static Device) {}
    /// master がいる、いなくなった
    fn master(&self, _k: &mut Kms, _on: bool) {}
    /// framebuffer のドライバの中身 (形とメモリをたしかめて)
    fn fb(&self, k: &Kms, fb: &Fb) -> Result<Box<dyn Any>, i64>;
    /// connector conn のモードとしてよいか
    fn mode_ok(&self, k: &Kms, conn: usize, m: &Mode) -> bool;
    /// connector conn のモニターを見なおす (GETCONNECTOR の count_modes が 0 のとき)
    fn detect(&self, _k: &mut Kms, _conn: usize) {}
    /// 様子 s にできるか (いまの様子は k.st)
    fn check(&self, k: &Kms, s: &State) -> Result<(), i64>;
    /// s にすると、crtc に flip_done が何回来るか
    fn flips(&self, _k: &Kms, _s: &State, _crtc: usize) -> u32 {
        0
    }
    /// IN_FENCE_FD を自分で待てる (でなければ、映す前に待つ)
    fn fences(&self) -> bool {
        false
    }
    /// 映す
    fn commit(&self, k: &Kms, s: &State) -> Result<(), i64>;
    /// DIRTYFB: framebuffer の中の変わった四角 (x0, y0, x1, y1) (なければ全部)
    fn dirty(&self, _k: &Kms, _fb: u32, _clips: &[(u32, u32, u32, u32)]) -> Result<(), i64> {
        Err(-ENOSYS)
    }
}

pub struct Plane {
    pub id: u32,
    pub kind: u8,
    /// つなげる crtc (ビット)
    pub crtcs: u32,
    pub formats: Vec<u32>,
    /// 受ける modifier (caps の modifiers がなければ見ない)
    pub modifiers: Vec<u64>,
    /// IN_FORMATS の blob (0 はなし)
    pub in_formats: u32,
    pub props: Vec<u32>,
}

pub struct Crtc {
    pub id: u32,
    pub primary: usize,
    pub cursor: Option<usize>,
    pub props: Vec<u32>,
    /// 古い MODE_CURSOR の MOVE で覚えた位置 (crtc->cursor_x / cursor_y)
    cur_pos: (i32, i32),
    /// OUT_FENCE_PTR の fence の流れ (0 はまだ) と番号
    fence: Cell<(u64, u64)>,
}

pub struct Encoder {
    pub id: u32,
    /// DRM_MODE_ENCODER_* とつなげる crtc、いっしょに映せる encoder (ビット)
    pub typ: u32,
    pub crtcs: u32,
    pub clones: u32,
}

pub struct Connector {
    pub id: u32,
    /// DRM_MODE_CONNECTOR_* と、その種類の中の番号
    pub typ: u32,
    pub type_id: u32,
    /// つなげる encoder と、いまのモニターのもの (encs の番号)
    pub encs: Vec<usize>,
    pub enc: usize,
    pub connected: bool,
    pub mm: (u32, u32),
    pub modes: Vec<Mode>,
    /// EDID の blob (0 はなし)
    pub edid: u32,
    pub props: Vec<u32>,
}

/// framebuffer (Linux の drm_framebuffer)
pub struct Fb {
    pub id: u32,
    /// 作ったファイル (0 はカーネルのもの、または CLOSEFB で手放したもの)
    owner: Cell<u32>,
    /// 作った順 (GETRESOURCES は新しいものから)
    seq: u64,
    pub w: u32,
    pub h: u32,
    pub format: u32,
    pub modifier: u64,
    /// ADDFB2 の flags に MODIFIERS があった
    #[cfg_attr(not(aios_nvidia), allow(dead_code))]
    pub explicit: bool,
    /// 面ごとの (GEM、1 行のバイト、はじまり)。GEM のないもの (None) は、ハンドルがなかったか /dev/fb0
    pub planes: Vec<(Option<Rc<Gem>>, u32, u32)>,
    pub data: Box<dyn Any>,
}

const BLOB_MAX: usize = 1 << 20;

/// 中身だけのもの (Linux の drm_property_blob)
struct Blob {
    /// 作ったファイル (0 はカーネルのもの)
    owner: u32,
    /// 使っていなくても残す (EDID、IN_FORMATS)
    keep: bool,
    data: Rc<[u8]>,
}

/// plane の様子 (atomic のプロパティの形): framebuffer、crtc (番号。0 はなし)、framebuffer の中の四角 (16.16)、crtc の中の四角
#[derive(Clone, Default)]
pub struct PlaneSt {
    pub fb: u32,
    pub crtc: u32,
    pub src: [u32; 4],
    pub dst: (i32, i32, u32, u32),
    /// ほかのプロパティ (番号, 値)
    pub extra: Vec<(u32, u64)>,
    /// IN_FENCE_FD (このコミットだけのもの)
    pub fence: Option<Fence>,
}

#[derive(Clone, Default)]
pub struct CrtcSt {
    /// DPMS の On と Off もこれをかえる (drm_atomic_helper_connector_dpms)
    pub active: bool,
    pub mode: Option<Mode>,
    /// MODE_ID の blob (0 はモードなし)
    blob: u32,
    pub extra: Vec<(u32, u64)>,
    /// OUT_FENCE_PTR (このコミットだけのもの)
    out: u64,
}

#[derive(Clone, Default)]
pub struct ConnSt {
    /// つながっている crtc (番号。0 はなし)
    pub crtc: u32,
    dpms: u64,
    link: u64,
    pub extra: Vec<(u32, u64)>,
}

/// 画面の様子 (Linux の drm_atomic_state)
#[derive(Clone, Default)]
pub struct State {
    pub planes: Vec<PlaneSt>,
    pub crtcs: Vec<CrtcSt>,
    pub conns: Vec<ConnSt>,
    /// このコミットに入っているもの (番号のビット)
    pub p_in: u64,
    pub c_in: u32,
    /// モードや crtc と connector のつなぎかえをしてよい (MODE_ATOMIC では ALLOW_MODESET のときだけ)
    modeset: bool,
    /// vblank を待たずに替える (DRM_MODE_PAGE_FLIP_ASYNC)
    pub tear: bool,
    /// framebuffer がなくなって plane を外すもの (RMFB と、閉じたファイル)
    pub removing: bool,
}

pub fn extra(v: &[(u32, u64)], prop: u32) -> Option<u64> {
    v.iter().find(|p| p.0 == prop).map(|p| p.1)
}

pub struct Kms {
    pub dev: &'static Device,
    pub planes: Vec<Plane>,
    pub crtcs: Vec<Crtc>,
    pub encs: Vec<Encoder>,
    pub conns: Vec<Connector>,
    pub props: Vec<&'static Prop>,
    pub fbs: BTreeMap<u32, Rc<Fb>>,
    blobs: BTreeMap<u32, Blob>,
    /// いまの様子
    pub st: State,
    /// framebuffer の横と縦の、いちばん小さいもの、いちばん大きいもの
    pub size: ((u32, u32), (u32, u32)),
    /// /dev/fb0 の framebuffer (だれも開いていないあいだ映す: Linux の fbdev。0 はなし)
    fbdev: u32,
    /// framebuffer と blob の番号の始まり
    first: u32,
    seq: u64,
}

impl Kms {
    /// ドライバが中身を足してから drm::add に渡す。size は framebuffer の横と縦の、いちばん小さいもの、いちばん大きいもの
    pub fn new(dev: &'static Device, size: ((u32, u32), (u32, u32)), props: &'static [Prop]) -> Kms {
        Kms {
            dev,
            planes: Vec::new(),
            crtcs: Vec::new(),
            encs: Vec::new(),
            conns: Vec::new(),
            props: STANDARD.iter().chain(props).collect(),
            fbs: BTreeMap::new(),
            blobs: BTreeMap::new(),
            st: State::default(),
            size,
            fbdev: 0,
            first: 1,
            seq: 0,
        }
    }

    pub fn add_plane(&mut self, p: Plane, extra: Vec<(u32, u64)>) -> usize {
        self.first = self.first.max(p.id + 1);
        self.planes.push(p);
        self.st.planes.push(PlaneSt { extra, ..PlaneSt::default() });
        self.planes.len() - 1
    }

    pub fn add_crtc(&mut self, id: u32, primary: usize, cursor: Option<usize>, props: &[u32], extra: Vec<(u32, u64)>) {
        self.first = self.first.max(id + 1);
        self.crtcs.push(Crtc { id, primary, cursor, props: [&CRTC_PROPS[..], props].concat(), cur_pos: (0, 0), fence: Cell::new((0, 0)) });
        self.st.crtcs.push(CrtcSt { extra, ..CrtcSt::default() });
    }

    pub fn add_enc(&mut self, e: Encoder) {
        self.first = self.first.max(e.id + 1);
        self.encs.push(e);
    }

    pub fn add_conn(&mut self, c: Connector, extra: Vec<(u32, u64)>) {
        self.first = self.first.max(c.id + 1);
        self.conns.push(c);
        self.st.conns.push(ConnSt { extra, ..ConnSt::default() });
    }

    /// 残しておくカーネルの blob (EDID、IN_FORMATS)。id が 0 なら空いた番号
    pub fn keep_blob(&mut self, id: u32, data: &[u8]) -> u32 {
        let id = if id == 0 { self.new_id() } else { id };
        self.blobs.insert(id, Blob { owner: 0, keep: true, data: data.into() });
        id
    }

    /// connector の EDID を入れかえる (空ならなし)
    #[cfg_attr(not(aios_nvidia), allow(dead_code))]
    pub fn set_edid(&mut self, conn: usize, data: &[u8]) {
        let old = self.conns[conn].edid;
        if self.blobs.get(&old).is_some_and(|b| *b.data == *data) {
            return;
        }
        self.blobs.remove(&old);
        self.conns[conn].edid = if data.is_empty() { 0 } else { self.keep_blob(0, data) };
    }

    /// 番号からあとを framebuffer と blob に使う
    pub fn ids_from(&mut self, first: u32) {
        self.first = first;
    }

    /// /dev/fb0 の framebuffer (GEM のないもの) を置いて、connector 0 のはじめのモードで映しているものとする
    pub fn set_fbdev(&mut self, id: u32, w: u32, h: u32, format: u32) {
        let fb = Fb { id, owner: Cell::new(0), seq: 0, w, h, format, modifier: 0, explicit: false, planes: vec![(None, w * 4, 0)], data: Box::new(()) };
        self.fbs.insert(id, Rc::new(fb));
        self.fbdev = id;
        self.st = self.fbdev_state();
    }

    pub fn crtc_at(&self, id: u32) -> Option<usize> {
        self.crtcs.iter().position(|c| c.id == id)
    }

    /// いちばん小さい空いた番号 (framebuffer と blob で同じ数え方: Linux の idr_alloc)
    fn new_id(&self) -> u32 {
        let mut id = self.first;
        while self.fbs.contains_key(&id) || self.blobs.contains_key(&id) {
            id += 1;
        }
        id
    }

    /// カーネルの blob を作る (MODE_ID: モードを変えたとき)
    fn mode_blob(&mut self, m: &Mode) -> u32 {
        let id = self.new_id();
        self.blobs.insert(id, Blob { owner: 0, keep: false, data: m.to_user(true).as_slice().into() });
        id
    }

    /// 手放した framebuffer (CLOSEFB) で、もう映していないものを落とす。カーネルの持ちもの (owner 0) の blob で、もう MODE_ID に
    /// 使っていないものも (Linux は参照の数で)
    fn gc(&mut self) {
        let (st, fbdev) = (&self.st, self.fbdev);
        self.fbs.retain(|&id, fb| id == fbdev || fb.owner.get() != 0 || st.planes.iter().any(|p| p.fb == id));
        self.blobs.retain(|&id, b| b.owner != 0 || b.keep || st.crtcs.iter().any(|c| c.blob == id));
    }

    /// いまの様子の写し。modeset は、モードをかえてよいか
    pub fn state(&self, modeset: bool) -> State {
        State { modeset, ..self.st.clone() }
    }

    /// /dev/fb0 を、はじめのモードで映す様子 (drm_client_modeset_commit: ほかの plane は消す)
    fn fbdev_state(&mut self) -> State {
        let mut s = self.state(true);
        let fb = self.fbs[&self.fbdev].clone();
        let mode = self.conns[0].modes.first().copied().filter(|m| m.hd as u32 <= fb.w && m.vd as u32 <= fb.h);
        self.set_mode(&mut s, 0, mode);
        for i in 0..self.planes.len() {
            s.set_plane(self, i, 0, 0, Default::default(), Default::default());
            // カーソルの HOTSPOT も、はじめのもの (0) に
            s.planes[i].extra.iter_mut().filter(|_| self.dev_virt()).for_each(|e| e.1 = 0);
        }
        s.conns[0].crtc = 0;
        if let Some(m) = mode {
            s.conns[0].crtc = self.crtcs[0].id;
            s.full(self, 0, fb.id, &m, 0, 0);
        }
        s
    }

    fn dev_virt(&self) -> bool {
        self.dev.drv.kms().caps().virt
    }

    /// crtc のモード (None はとめる): 変われば新しい MODE_ID の blob (drm_atomic_set_mode_for_crtc)
    fn set_mode(&mut self, s: &mut State, crtc: usize, mode: Option<Mode>) {
        s.c_in |= 1 << crtc;
        let c = &mut s.crtcs[crtc];
        if c.mode != mode {
            c.blob = mode.as_ref().map_or(0, |m| self.mode_blob(m));
        }
        c.mode = mode;
        c.active = mode.is_some();
    }
}

impl State {
    /// plane をつなぐ (crtc と fb が 0 なら外す)。前の crtc も、このコミットに入る (drm_atomic_get_plane_state)
    fn set_plane(&mut self, k: &Kms, i: usize, crtc: u32, fb: u32, src: [u32; 4], dst: (i32, i32, u32, u32)) {
        self.enter_plane(k, i);
        self.c_in |= k.crtc_at(crtc).map_or(0, |c| 1 << c);
        let p = &mut self.planes[i];
        (p.crtc, p.fb, p.src, p.dst) = (crtc, fb, src, dst);
    }

    fn enter_plane(&mut self, k: &Kms, i: usize) {
        self.p_in |= 1 << i;
        self.c_in |= k.crtc_at(self.planes[i].crtc).map_or(0, |c| 1 << c);
    }

    /// crtc の primary plane に、framebuffer の (x, y) からをモードの大きさで
    fn full(&mut self, k: &Kms, crtc: usize, fb: u32, m: &Mode, x: u32, y: u32) {
        let (w, h) = (m.hd as u32, m.vd as u32);
        self.set_plane(k, k.crtcs[crtc].primary, k.crtcs[crtc].id, fb, [x << 16, y << 16, w << 16, h << 16], (0, 0, w, h));
    }

    /// モードか、つながっている connector が変わるか (drm_atomic_crtc_needs_modeset)
    pub fn needs_modeset(&self, k: &Kms, crtc: usize) -> bool {
        let (a, b, id) = (&k.st.crtcs[crtc], &self.crtcs[crtc], k.crtcs[crtc].id);
        a.mode != b.mode || a.active != b.active || k.st.conns.iter().zip(&self.conns).any(|(x, y)| (x.crtc == id) != (y.crtc == id))
    }

    /// 1 つのプロパティ (drm_atomic_set_property)
    fn set(&mut self, k: &Kms, f: &DrmFile, obj: u32, prop: u32, v: u64) -> Result<(), i64> {
        // プロパティのないオブジェクト (encoder、framebuffer、blob) とないものは ENOENT
        let o = k.obj(obj).ok_or(-ENOENT)?;
        let has = k.props_of(o).ok_or(-ENOENT)?;
        if matches!(o, Obj::Plane(i) if !plane_visible(k, f, i)) || !has.contains(&prop) {
            return Err(-ENOENT);
        }
        let p = k.props.iter().find(|p| p.id == prop).ok_or(-ENOENT)?;
        if !value_ok(k, p, v) {
            return Err(-EINVAL);
        }
        match o {
            Obj::Plane(i) => {
                self.enter_plane(k, i);
                let pl = &mut self.planes[i];
                match prop {
                    FB_ID => pl.fb = v as u32,
                    CRTC_ID => {
                        pl.crtc = v as u32;
                        self.c_in |= k.crtc_at(v as u32).map_or(0, |c| 1 << c);
                    }
                    CRTC_X => pl.dst.0 = v as i64 as i32,
                    CRTC_Y => pl.dst.1 = v as i64 as i32,
                    CRTC_W => pl.dst.2 = v as u32,
                    CRTC_H => pl.dst.3 = v as u32,
                    SRC_X..=SRC_H => pl.src[(prop - SRC_X) as usize] = v as u32,
                    // 2 度はつけられない。-1 はなし
                    IN_FENCE_FD if pl.fence.is_some() => return Err(-EINVAL),
                    IN_FENCE_FD if v == NEG1 => {}
                    IN_FENCE_FD => pl.fence = Some(crate::drm::sync_file_fence(v as i64 as i32).ok_or(-EINVAL)?),
                    FB_DAMAGE_CLIPS => {}
                    _ => set_extra(&mut pl.extra, prop, v)?,
                }
            }
            Obj::Crtc(i) => {
                self.c_in |= 1 << i;
                let c = &mut self.crtcs[i];
                match prop {
                    ACTIVE => c.active = v != 0,
                    MODE_ID if v as u32 == c.blob => {}
                    MODE_ID => {
                        // モードの blob は drm_mode_modeinfo の大きさで、正しいモード (drm_atomic_set_mode_prop_for_crtc)
                        c.mode = match v {
                            0 => None,
                            _ => Some(Mode::from_user(<&[u8; 68]>::try_from(&*k.blobs.get(&(v as u32)).ok_or(-EINVAL)?.data).map_err(|_| -EINVAL)?)?),
                        };
                        c.blob = v as u32;
                    }
                    OUT_FENCE_PTR => {
                        // はじめは -1 (drm_atomic_crtc_set_property)
                        if v != 0 {
                            copy_out(v, &(-1i32).to_le_bytes())?;
                        }
                        c.out = v;
                    }
                    _ => set_extra(&mut c.extra, prop, v)?,
                }
            }
            Obj::Conn(i) => {
                let c = &mut self.conns[i];
                self.c_in |= k.crtc_at(c.crtc).map_or(0, |c| 1 << c);
                match prop {
                    CRTC_ID => {
                        c.crtc = v as u32;
                        self.c_in |= k.crtc_at(v as u32).map_or(0, |c| 1 << c);
                    }
                    // DPMS は古い道だけ (drm_atomic_connector_set_property)
                    DPMS => return Err(-EINVAL),
                    // link-status: Good からはユーザーが下げられない
                    LINK_STATUS => {
                        if c.link != 0 {
                            c.link = v;
                        }
                    }
                    _ => set_extra(&mut c.extra, prop, v)?,
                }
            }
            _ => return Err(-ENOENT),
        }
        Ok(())
    }
}

fn set_extra(e: &mut [(u32, u64)], prop: u32, v: u64) -> Result<(), i64> {
    e.iter_mut().find(|p| p.0 == prop).map(|p| p.1 = v).ok_or(-EINVAL)
}

// ---- ロックと、あとで終わるもの ----

/// ロックの外から頼まれた仕事 (ロックをとった人が、はじめにする)
enum Work {
    /// ファイルを閉じた (番号)
    Closed(u32),
    /// 最後のファイルを閉じた (drm_lastclose)
    Last,
    /// master がいる、いなくなった
    Master(bool),
}

/// 映し終わるのを待っているコミット (crtc ごとの列)
struct Flip {
    /// あと何回 flip_done が来るか
    left: u32,
    /// 知らせるもの: ファイルの列と user_data、fence
    tell: Vec<Tell>,
}

struct Tell {
    crtc: u32,
    event: Option<(Rc<Events>, u64)>,
    fence: Option<Rc<Pend>>,
}

impl Tell {
    /// 映し終わった: drm_event_vblank の FLIP_COMPLETE (2) と OUT_FENCE
    fn done(self) {
        if let Some((e, user)) = self.event {
            let now = crate::timer::uptime_ns();
            let mut b = [0u8; 32];
            set32(&mut b, 0, 2);
            set32(&mut b, 4, 32);
            set64(&mut b, 8, user);
            // tv_sec、tv_usec (CLOCK_MONOTONIC)、sequence (vblank はないので 0)、crtc_id
            set32(&mut b, 16, (now / 1_000_000_000) as u32);
            set32(&mut b, 20, (now % 1_000_000_000 / 1000) as u32);
            set32(&mut b, 28, self.crtc);
            e.push(&b);
        }
        if let Some(f) = self.fence {
            f.signal(0);
        }
    }

    /// 映せなかった: できごとの場所を返し、fence はエラーで終える
    fn cancel(self) {
        if let Some((e, _)) = self.event {
            e.cancel(32);
        }
        if let Some(f) = self.fence {
            f.signal(-EINVAL as i32);
        }
    }
}

/// Device の持つ KMS の入れもの
pub struct Slot {
    k: Bkl<Option<Kms>>,
    held: Cell<bool>,
    work: Bkl<Vec<Work>>,
    flips: Bkl<Vec<VecDeque<Flip>>>,
}

// held は大きなロックを持っているときだけ触る
unsafe impl Sync for Slot {}

/// 1 回のコミットの flip を待つ長さ (nvidia-drm の nv_drm_atomic_commit: 3 秒)
const FLIP_TIMEOUT_NS: u64 = 3_000_000_000;

impl Slot {
    pub fn new() -> Slot {
        Slot { k: Bkl::new(None), held: Cell::new(false), work: Bkl::new(Vec::new()), flips: Bkl::new(Vec::new()) }
    }

    pub fn set(&self, k: Kms) {
        *self.flips.get() = k.crtcs.iter().map(|_| VecDeque::new()).collect();
        *self.k.get() = Some(k);
    }

    fn chan(&self) -> usize {
        self as *const Slot as usize
    }

    /// Kms のロック: あくまで眠り (intr ならシグナルで EINTR)、頼まれていた仕事をしてから返る
    fn lock(&'static self, intr: bool) -> Result<Held, i64> {
        while self.held.get() {
            if intr {
                crate::proc::sleep(self.chan())?;
            } else {
                crate::proc::sleep_nointr(self.chan());
            }
        }
        self.held.set(true);
        let mut h = Held(self);
        h.work();
        Ok(h)
    }

    /// master がかわった
    pub fn master(&'static self, dev: &'static Device, on: bool) {
        if dev.drv.kms().sleeps() {
            self.work.get().push(Work::Master(on));
            self.run(dev, on);
        }
    }

    /// ファイルを閉じた。last は最後のファイル
    pub fn closed(&'static self, dev: &'static Device, id: u32, last: bool) {
        self.work.get().push(Work::Closed(id));
        if last {
            self.work.get().push(Work::Last);
        }
        self.run(dev, false);
    }

    /// 頼まれた仕事を: 眠るドライバなら別のスレッドで (now なら、ここで)、でなければロックがあいていればいま (あいていなければ、
    /// 持っている人が放すときに)
    fn run(&'static self, dev: &'static Device, now: bool) {
        if dev.drv.kms().sleeps() && !now {
            dev.drv.kms().later(dev);
        } else if now || !self.held.get() {
            drop(self.lock(false));
        }
    }

    /// ロックを持って f を (ドライバのスレッドから: モニターを見なおす)
    #[cfg_attr(not(aios_nvidia), allow(dead_code))]
    pub fn with<R>(&'static self, f: impl FnOnce(&mut Kms) -> R) -> Option<R> {
        self.lock(false).ok().map(|mut k| f(&mut k))
    }

    /// 頼まれた仕事をする (Driver::later のスレッドから)
    #[cfg_attr(not(aios_nvidia), allow(dead_code))]
    pub fn work(&'static self) {
        if !self.work.get().is_empty() {
            drop(self.lock(false));
        }
    }

    /// ハードウェアが crtc を映しかえた (大きなロックを持って。眠らない)
    pub fn flip_done(&self, crtc: usize) {
        let Some(q) = self.flips.get().get_mut(crtc) else { return };
        let Some(f) = q.front_mut() else { return };
        f.left = f.left.saturating_sub(1);
        if f.left == 0 {
            let f = q.pop_front();
            f.into_iter().flat_map(|f| f.tell).for_each(Tell::done);
            crate::proc::wakeup(self.flips.get().as_ptr() as usize);
        }
    }

    /// crtc の flip がみな終わるまで待つ (来なければ 3 秒であきらめて、終わったことに)
    fn flips_wait(&self, crtc: usize) {
        let end = crate::timer::ticks_after(FLIP_TIMEOUT_NS);
        while !self.flips.get()[crtc].is_empty() {
            if crate::timer::ticks() >= end {
                println!("drm: flip timeout on crtc {}", crtc);
                while !self.flips.get()[crtc].is_empty() {
                    self.flip_done(crtc);
                }
                return;
            }
            crate::proc::sleep_nointr_until(self.flips.get().as_ptr() as usize, end);
        }
    }
}

/// ロックを持っているあいだの Kms
pub struct Held(&'static Slot);

impl core::ops::Deref for Held {
    type Target = Kms;
    fn deref(&self) -> &Kms {
        self.0.k.get().as_ref().unwrap()
    }
}

impl core::ops::DerefMut for Held {
    fn deref_mut(&mut self) -> &mut Kms {
        self.0.k.get().as_mut().unwrap()
    }
}

impl Held {
    fn work(&mut self) {
        while !self.0.work.get().is_empty() {
            let w = self.0.work.get().remove(0);
            let k: &mut Kms = self;
            match w {
                Work::Closed(id) => file_closed(k, id),
                Work::Last => lastclose(k),
                Work::Master(on) => k.dev.drv.kms().master(k, on),
            }
        }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.work();
        self.0.held.set(false);
        crate::proc::wakeup(self.0.chan());
    }
}

/// ファイルを閉じた (drm_fb_release と、ユーザーの blob を消す)。映しているものを作ったファイルなら、plane を外す
fn file_closed(k: &mut Kms, id: u32) {
    let mine: Vec<u32> = k.fbs.values().filter(|fb| fb.owner.get() == id).map(|fb| fb.id).collect();
    for i in mine {
        remove_fb(k, i);
    }
    // ファイルの blob: MODE_ID に使っているものはカーネルのものに
    k.blobs.values_mut().filter(|b| b.owner == id).for_each(|b| b.owner = 0);
    k.gc();
}

/// 最後の DRM のファイルを閉じた (Linux の drm_lastclose → fbdev の restore): /dev/fb0 を、はじめのモードで映す
fn lastclose(k: &mut Kms) {
    if k.fbdev != 0 {
        let s = k.fbdev_state();
        let _ = commit(k, s, false, None);
        k.st.conns.iter_mut().for_each(|c| c.dpms = 0);
    }
}

/// framebuffer を手放して、映していれば plane を外す (atomic_remove_fb: crtc は動いたまま)
fn remove_fb(k: &mut Kms, id: u32) {
    let mut s = k.state(true);
    for i in 0..k.planes.len() {
        if s.planes[i].fb == id {
            s.set_plane(k, i, 0, 0, Default::default(), Default::default());
        }
    }
    if s.p_in != 0 {
        s.removing = true;
        if let Err(e) = commit(k, s, false, None) {
            println!("drm: cannot take framebuffer {} off the screen: {}", id, e);
            for p in &mut k.st.planes {
                if p.fb == id {
                    (p.fb, p.crtc) = (0, 0);
                }
            }
        }
    }
    if let Some(fb) = k.fbs.get(&id) {
        fb.owner.set(0);
    }
    k.gc();
}

/// 画面をとめる: plane をみな外し、crtc をとめて connector を外す (drm_atomic_helper_disable_all)
#[cfg_attr(not(aios_nvidia), allow(dead_code))]
pub fn disable_all(k: &mut Kms) {
    let mut s = k.state(true);
    for i in 0..k.crtcs.len() {
        if s.crtcs[i].mode.is_some() {
            k.set_mode(&mut s, i, None);
        }
    }
    for i in 0..k.planes.len() {
        if s.planes[i].fb != 0 {
            s.set_plane(k, i, 0, 0, Default::default(), Default::default());
        }
    }
    s.conns.iter_mut().for_each(|c| c.crtc = 0);
    if s.c_in != 0 && commit(k, s, false, None).is_ok() {
        k.gc();
    }
}

// ---- ioctl ----

fn copy_out(va: u64, b: &[u8]) -> Result<(), i64> {
    if b.is_empty() {
        return Ok(());
    }
    crate::proc::current().pt().copy_out(va as usize, b).ok_or(-EFAULT)
}

fn copy_in(va: u64, b: &mut [u8]) -> Result<(), i64> {
    if b.is_empty() {
        return Ok(());
    }
    crate::proc::current().pt().copy_in(b, va as usize).ok_or(-EFAULT)
}

fn bytes32(v: &[u32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

fn bytes64(v: &[u64]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

/// 番号の並びを、置き場に入るだけ (count は置き場の大きさ。Linux の put_user をくり返すもの)
fn put_ids(va: u64, count: u32, ids: &[u32]) -> Result<(), i64> {
    copy_out(va, &bytes32(&ids[..ids.len().min(count as usize)]))
}

/// 形 (fourcc) の (面の数, 面ごとのバイト, 横と縦の間引き, 深さ)。知らないものは None (drm_fourcc.c の一部)
pub fn format_info(f: u32) -> Option<(usize, [u32; 3], u32, u32, u32)> {
    let one = |cpp: u32, depth: u32| Some((1, [cpp, 0, 0], 1, 1, depth));
    match &f.to_le_bytes() {
        b"C8  " => one(1, 8),
        b"R8  " => one(1, 0),
        b"RG88" | b"GR88" => one(2, 0),
        b"RG16" | b"BG16" => one(2, 16),
        b"XR15" | b"XB15" => one(2, 15),
        b"AR15" | b"AB15" => one(2, 0),
        b"RG24" | b"BG24" => one(3, 24),
        b"XR24" | b"XB24" | b"RX24" | b"BX24" => one(4, 24),
        b"AR24" | b"AB24" | b"RA24" | b"BA24" => one(4, 32),
        b"XR30" | b"XB30" | b"AR30" | b"AB30" => one(4, 30),
        b"XB4H" | b"AB4H" | b"XR4H" | b"AR4H" | b"XB48" | b"AB48" | b"XR48" | b"AR48" => one(8, 0),
        b"YUYV" | b"YVYU" | b"UYVY" | b"VYUY" => Some((1, [2, 0, 0], 2, 1, 0)),
        b"NV12" | b"NV21" => Some((2, [1, 2, 0], 2, 2, 0)),
        b"NV16" | b"NV61" => Some((2, [1, 2, 0], 2, 1, 0)),
        b"NV24" | b"NV42" => Some((2, [1, 2, 0], 1, 1, 0)),
        b"P010" | b"P012" => Some((2, [2, 4, 0], 2, 2, 0)),
        b"P210" | b"P212" => Some((2, [2, 4, 0], 2, 1, 0)),
        b"P410" | b"P412" => Some((2, [2, 4, 0], 1, 1, 0)),
        b"YU12" | b"YV12" => Some((3, [1, 1, 1], 2, 2, 0)),
        _ => None,
    }
}

/// IN_FORMATS の blob の中身 (drm_format_modifier_blob: どの modifier でも、みなの形)
#[cfg_attr(not(aios_nvidia), allow(dead_code))]
pub fn in_formats(formats: &[u32], modifiers: &[u64]) -> Vec<u8> {
    // version、flags、count_formats、formats_offset、count_modifiers、modifiers_offset
    let at = 24 + (formats.len() * 4).next_multiple_of(8);
    let mut b = bytes32(&[1, 0, formats.len() as u32, 24, modifiers.len() as u32, at as u32]);
    b.extend(bytes32(formats));
    b.resize(at, 0);
    for &m in modifiers {
        // formats (形のビット)、offset、pad、modifier
        b.extend(bytes64(&[if formats.len() >= 64 { !0 } else { (1 << formats.len()) - 1 }, 0, m]));
    }
    b
}

/// ioctl の (カーネルの形の大きさ, 向き: bit 0 書きこみ、bit 1 読みだし, master だけか)。KMS でない番号は None
pub fn spec(nr: u32) -> Option<(usize, u8, bool)> {
    const W: u8 = 1;
    const RW: u8 = 3;
    Some(match nr {
        0xa0 => (64, RW, false),  // GETRESOURCES
        0xa1 => (104, RW, false), // GETCRTC
        0xa2 => (104, RW, true),  // SETCRTC
        0xa3 => (28, RW, true),   // CURSOR
        0xa4 => (32, RW, false),  // GETGAMMA
        0xa5 => (32, RW, true),   // SETGAMMA
        0xa6 => (20, RW, false),  // GETENCODER
        0xa7 => (80, RW, false),  // GETCONNECTOR
        0xa8 | 0xa9 => (72, RW, true), // ATTACHMODE / DETACHMODE (昔のもの: 何もしない)
        0xaa => (64, RW, false),  // GETPROPERTY
        0xab => (16, RW, true),   // SETPROPERTY
        0xac => (16, RW, false),  // GETPROPBLOB
        0xad => (28, RW, false),  // GETFB
        0xae => (28, RW, false),  // ADDFB
        0xaf => (4, RW, false),   // RMFB
        0xb0 => (24, RW, true),   // PAGE_FLIP
        0xb1 => (24, RW, true),   // DIRTYFB
        0xb2 => (32, RW, false),  // CREATE_DUMB
        0xb3 => (16, RW, false),  // MAP_DUMB
        0xb4 => (4, RW, false),   // DESTROY_DUMB
        0xb5 => (16, RW, false),  // GETPLANERESOURCES
        0xb6 => (32, RW, false),  // GETPLANE
        0xb7 => (48, RW, true),   // SETPLANE
        0xb8 => (104, RW, false), // ADDFB2
        0xb9 => (32, RW, false),  // OBJ_GETPROPERTIES
        0xba => (24, RW, true),   // OBJ_SETPROPERTY
        0xbb => (36, RW, true),   // CURSOR2
        0xbc => (56, RW, true),   // ATOMIC
        0xbd => (16, RW, false),  // CREATEPROPBLOB
        0xbe => (4, RW, false),   // DESTROYPROPBLOB
        0xce => (104, RW, false), // GETFB2
        0xd0 => (8, W, false),    // CLOSEFB
        _ => return None,
    })
}

/// KMS の ioctl (drm.rs の do_ioctl が、番号、口、master をたしかめてから)
pub fn ioctl(f: &DrmFile, nr: u32, a: &mut [u8]) -> Result<(), i64> {
    // GPU のメモリだけのもの (画面は見ない)
    match nr {
        0xa8 | 0xa9 => return Ok(()),
        0xb2 => return create_dumb(f, a),
        0xb3 => {
            set64(a, 8, f.map_offset(le32(a, 0))?);
            return Ok(());
        }
        0xb4 => return f.gem_close(le32(a, 0)),
        _ => {}
    }
    let mut held = f.dev.kms.lock(true)?;
    let k: &mut Kms = &mut held;
    match nr {
        0xa0 => getresources(k, f, a),
        0xa1 => getcrtc(k, f, a),
        0xa2 => setcrtc(k, a),
        0xa3 | 0xbb => cursor_legacy(k, f, a, nr == 0xbb),
        0xa4 | 0xa5 => {
            k.crtc_at(le32(a, 0)).ok_or(-ENOENT)?;
            // gamma の表はない (gamma_size 0)。SETGAMMA は gamma_set のない CRTC の答え
            if nr == 0xa5 {
                return Err(-ENOSYS);
            }
            if le32(a, 4) != 0 { Err(-EINVAL) } else { Ok(()) }
        }
        0xa6 => getencoder(k, a),
        0xa7 => getconnector(k, f, a),
        0xaa => getproperty(k, a),
        0xab => setprop(k, f, le32(a, 12), OBJ_CONNECTOR, le32(a, 8), le64(a, 0)),
        0xac => getpropblob(k, a),
        0xad => getfb(k, f, a),
        0xae => addfb(k, f, a),
        0xaf => rmfb(k, f, le32(a, 0), true),
        0xb0 => page_flip(k, f, a),
        0xb1 => dirtyfb(k, a),
        0xb5 => {
            let ids: Vec<u32> = (0..k.planes.len()).filter(|&i| (f.universal_planes() || k.planes[i].kind == OVERLAY) && plane_visible(k, f, i)).map(|i| k.planes[i].id).collect();
            put_ids(le64(a, 0), le32(a, 8), &ids)?;
            set32(a, 8, ids.len() as u32);
            Ok(())
        }
        0xb6 => getplane(k, a),
        0xb7 => setplane(k, a),
        0xb8 => addfb2(k, f, a),
        0xb9 => {
            let props = obj_props(k, le32(a, 20), le32(a, 24), f.atomic())?;
            put_props(a, 0, 8, 16, &props)
        }
        0xba => setprop(k, f, le32(a, 12), le32(a, 16), le32(a, 8), le64(a, 0)),
        0xbc => atomic(k, f, a),
        0xbd => {
            let len = le32(a, 8) as usize;
            if len == 0 || len > i32::MAX as usize - 64 {
                return Err(-EINVAL);
            }
            // 大きいものは断る (Linux は kvzalloc が取れるだけ。使うのはガンマの表などの数十 KiB まで)
            if len > BLOB_MAX {
                return Err(-ENOMEM);
            }
            let mut b = crate::heap::try_vec(len, false)?;
            copy_in(le64(a, 0), &mut b)?;
            let id = k.new_id();
            k.blobs.insert(id, Blob { owner: f.id(), keep: false, data: b.into() });
            set32(a, 12, id);
            Ok(())
        }
        0xbe => {
            let b = k.blobs.get_mut(&le32(a, 0)).ok_or(-ENOENT)?;
            if b.owner != f.id() {
                return Err(-EPERM);
            }
            // 使っている (MODE_ID) ものは、ファイルの持ちものでなくなるだけ (Linux は参照を持っている)
            b.owner = 0;
            k.gc();
            Ok(())
        }
        0xce => getfb2(k, f, a),
        0xd0 => {
            if le32(a, 4) != 0 {
                return Err(-EINVAL);
            }
            rmfb(k, f, le32(a, 0), false)
        }
        _ => Err(-EINVAL),
    }
}

/// GET_CAP の KMS のもの (drm_getcap)。知らないものは EINVAL
pub fn cap(k: &Caps, c: u64) -> Result<u64, i64> {
    Ok(match c {
        // DUMB_BUFFER、VBLANK_HIGH_CRTC
        1 | 2 => 1,
        // DUMB_PREFERRED_DEPTH、DUMB_PREFER_SHADOW
        3 => k.depth,
        4 => k.shadow as u64,
        7 => k.async_flip as u64,
        8 | 9 => k.cursor,
        0x10 => k.modifiers as u64,
        // PAGE_FLIP_TARGET、CRTC_IN_VBLANK_EVENT
        0x11 => 0,
        0x12 => 1,
        0x15 => k.atomic_async as u64,
        _ => return Err(-EINVAL),
    })
}

/// 番号のさすもの (Linux の drm_mode_object)
#[derive(Clone, Copy)]
enum Obj {
    Plane(usize),
    Crtc(usize),
    Enc,
    Conn(usize),
    Prop,
    Fb,
    Blob,
}

impl Kms {
    fn obj(&self, id: u32) -> Option<Obj> {
        let at = |v: Option<usize>, f: fn(usize) -> Obj| v.map(f);
        at(self.planes.iter().position(|p| p.id == id), Obj::Plane)
            .or_else(|| at(self.crtc_at(id), Obj::Crtc))
            .or_else(|| at(self.encs.iter().position(|e| e.id == id), |_| Obj::Enc))
            .or_else(|| at(self.conns.iter().position(|c| c.id == id), Obj::Conn))
            .or_else(|| self.props.iter().any(|p| p.id == id).then_some(Obj::Prop))
            .or_else(|| self.fbs.contains_key(&id).then_some(Obj::Fb))
            .or_else(|| self.blobs.contains_key(&id).then_some(Obj::Blob))
    }

    /// プロパティの並び (持たないものは None)
    fn props_of(&self, o: Obj) -> Option<&[u32]> {
        match o {
            Obj::Plane(i) => Some(&self.planes[i].props),
            Obj::Crtc(i) => Some(&self.crtcs[i].props),
            Obj::Conn(i) => Some(&self.conns[i].props),
            _ => None,
        }
    }

    /// プロパティのいまの値
    fn value(&self, o: Obj, prop: u32) -> u64 {
        match o {
            Obj::Plane(i) => {
                let (p, st) = (&self.planes[i], &self.st.planes[i]);
                match prop {
                    TYPE => p.kind as u64,
                    FB_ID => st.fb as u64,
                    IN_FENCE_FD => NEG1,
                    CRTC_ID => st.crtc as u64,
                    CRTC_X => st.dst.0 as i64 as u64,
                    CRTC_Y => st.dst.1 as i64 as u64,
                    CRTC_W => st.dst.2 as u64,
                    CRTC_H => st.dst.3 as u64,
                    SRC_X..=SRC_H => st.src[(prop - SRC_X) as usize] as u64,
                    IN_FORMATS => p.in_formats as u64,
                    _ => extra(&st.extra, prop).unwrap_or(0),
                }
            }
            Obj::Crtc(i) => {
                let st = &self.st.crtcs[i];
                match prop {
                    ACTIVE => st.active as u64,
                    MODE_ID => st.blob as u64,
                    _ => extra(&st.extra, prop).unwrap_or(0),
                }
            }
            Obj::Conn(i) => {
                let st = &self.st.conns[i];
                match prop {
                    EDID => self.conns[i].edid as u64,
                    DPMS => st.dpms,
                    LINK_STATUS => st.link,
                    CRTC_ID => st.crtc as u64,
                    _ => extra(&st.extra, prop).unwrap_or(0),
                }
            }
            _ => 0,
        }
    }
}

/// plane を見せるか: 仮想の GPU (virtio_gpu は DRIVER_CURSOR_HOTSPOT) のカーソルは、atomic のファイルには
/// CURSOR_PLANE_HOTSPOT を言ったときだけ (drm_plane の「Disable the cursor plane on atomic contexts with virtualized drivers」)
fn plane_visible(k: &Kms, f: &DrmFile, i: usize) -> bool {
    k.planes[i].kind != CURSOR || !f.atomic() || f.cursor_hotspot() || !k.dev_virt()
}

fn getresources(k: &Kms, f: &DrmFile, a: &mut [u8]) -> Result<(), i64> {
    // 自分の framebuffer (新しいものから)
    let mut mine: Vec<&Rc<Fb>> = k.fbs.values().filter(|fb| fb.owner.get() == f.id()).collect();
    mine.sort_by_key(|fb| core::cmp::Reverse(fb.seq));
    let lists = [
        mine.iter().map(|fb| fb.id).collect::<Vec<u32>>(),
        k.crtcs.iter().map(|c| c.id).collect(),
        k.conns.iter().map(|c| c.id).collect(),
        k.encs.iter().map(|e| e.id).collect(),
    ];
    for (i, ids) in lists.iter().enumerate() {
        put_ids(le64(a, i * 8), le32(a, 32 + i * 4), ids)?;
        set32(a, 32 + i * 4, ids.len() as u32);
    }
    // min_width、max_width、min_height、max_height
    for (i, v) in [k.size.0.0, k.size.1.0, k.size.0.1, k.size.1.1].into_iter().enumerate() {
        set32(a, 48 + i * 4, v);
    }
    Ok(())
}

fn getcrtc(k: &Kms, f: &DrmFile, a: &mut [u8]) -> Result<(), i64> {
    let i = k.crtc_at(le32(a, 12)).ok_or(-ENOENT)?;
    let p = &k.st.planes[k.crtcs[i].primary];
    set32(a, 28, 0);
    set32(a, 16, p.fb);
    set32(a, 20, if p.fb != 0 { p.src[0] >> 16 } else { 0 });
    set32(a, 24, if p.fb != 0 { p.src[1] >> 16 } else { 0 });
    set32(a, 32, k.st.crtcs[i].mode.is_some() as u32);
    if let Some(m) = k.st.crtcs[i].mode {
        a[36..104].copy_from_slice(&m.to_user(f.aspect_ratio()));
    }
    Ok(())
}

/// 映すものの大きさが framebuffer に入るか (drm_crtc_check_viewport)
fn viewport_ok(m: &Mode, x: u32, y: u32, fb: &Fb) -> bool {
    let (w, h) = (m.hd as u32, m.vd as u32);
    w <= fb.w && h <= fb.h && x <= fb.w - w && y <= fb.h - h
}

/// plane が framebuffer の形を受けるか (drm_plane_has_format)
fn format_ok(k: &Kms, plane: usize, fb: &Fb) -> bool {
    let p = &k.planes[plane];
    p.formats.contains(&fb.format) && (p.modifiers.is_empty() || p.modifiers.contains(&fb.modifier))
}

/// SETCRTC (drm_mode_setcrtc と drm_atomic_helper_set_config)
fn setcrtc(k: &mut Kms, a: &mut [u8]) -> Result<(), i64> {
    let (conns, nconn, crtc, fb_id, x, y, valid) = (le64(a, 0), le32(a, 8), le32(a, 12), le32(a, 16), le32(a, 20), le32(a, 24), le32(a, 32));
    if x & 0xffff_0000 != 0 || y & 0xffff_0000 != 0 {
        return Err(-ERANGE);
    }
    let i = k.crtc_at(crtc).ok_or(-ENOENT)?;
    let primary = k.crtcs[i].primary;
    let mut set = None;
    if valid != 0 {
        let id = if fb_id == u32::MAX { k.st.planes[primary].fb } else { fb_id };
        let fb = k.fbs.get(&id).cloned().ok_or(if fb_id == u32::MAX { -EINVAL } else { -ENOENT })?;
        let m = Mode::from_user(&a[36..104])?;
        if !format_ok(k, primary, &fb) {
            return Err(-EINVAL);
        }
        if !viewport_ok(&m, x, y, &fb) {
            return Err(-ENOSPC);
        }
        set = Some((m, id));
    }
    if (nconn == 0) != set.is_none() || nconn as usize > k.conns.len() {
        return Err(-EINVAL);
    }
    let mut ids = vec![0u8; nconn as usize * 4];
    copy_in(conns, &mut ids)?;
    let mut s = k.state(true);
    s.conns.iter_mut().filter(|c| c.crtc == crtc).for_each(|c| c.crtc = 0);
    for id in ids.chunks(4) {
        let c = k.conns.iter().position(|c| c.id == le32(id, 0)).ok_or(-ENOENT)?;
        s.c_in |= k.crtc_at(s.conns[c].crtc).map_or(0, |c| 1 << c);
        s.conns[c].crtc = crtc;
    }
    k.set_mode(&mut s, i, set.map(|m| m.0));
    match set {
        Some((m, fb)) => s.full(k, i, fb, &m, x, y),
        None => s.set_plane(k, primary, 0, 0, Default::default(), Default::default()),
    }
    // connector をとられた crtc はとめる (update_output_state)
    let others = s.c_in & !(1 << i);
    for j in (0..k.crtcs.len()).filter(|j| others & 1 << j != 0) {
        if !s.conns.iter().any(|c| c.crtc == k.crtcs[j].id) {
            k.set_mode(&mut s, j, None);
            s.set_plane(k, k.crtcs[j].primary, 0, 0, Default::default(), Default::default());
        }
    }
    commit(k, s, false, None)
}

fn getencoder(k: &Kms, a: &mut [u8]) -> Result<(), i64> {
    let i = k.encs.iter().position(|e| e.id == le32(a, 0)).ok_or(-ENOENT)?;
    let crtc = k.conns.iter().zip(&k.st.conns).find(|(c, s)| s.crtc != 0 && c.enc == i).map_or(0, |(_, s)| s.crtc);
    let e = &k.encs[i];
    set32(a, 4, e.typ);
    set32(a, 8, crtc);
    set32(a, 12, e.crtcs);
    set32(a, 16, e.clones);
    Ok(())
}

fn getconnector(k: &mut Kms, f: &DrmFile, a: &mut [u8]) -> Result<(), i64> {
    let i = k.conns.iter().position(|c| c.id == le32(a, 48)).ok_or(-ENOENT)?;
    // モードの数を聞かれたら、モニターを見なおす (master だけ)
    if le32(a, 32) == 0 && f.master() {
        k.dev.drv.kms().detect(k, i);
    }
    let c = &k.conns[i];
    let encs: Vec<u32> = c.encs.iter().map(|&e| k.encs[e].id).collect();
    if le32(a, 40) as usize >= encs.len() {
        put_ids(le64(a, 0), le32(a, 40), &encs)?;
    }
    set32(a, 40, encs.len() as u32);
    set32(a, 52, c.typ);
    set32(a, 56, c.type_id);
    set32(a, 64, c.mm.0);
    set32(a, 68, c.mm.1);
    // display_info.subpixel_order (SubPixelUnknown)
    set32(a, 72, 0);
    set32(a, 60, if c.connected { 1 } else { 2 });
    let ar = f.aspect_ratio();
    let list: Vec<Mode> = if ar { c.modes.clone() } else { edid::exposed(&c.modes) };
    if le32(a, 32) as usize >= list.len() && !list.is_empty() {
        let b: Vec<u8> = list.iter().flat_map(|m| m.to_user(ar)).collect();
        copy_out(le64(a, 8), &b)?;
    }
    set32(a, 32, list.len() as u32);
    set32(a, 44, if k.st.conns[i].crtc != 0 { k.encs[c.enc].id } else { 0 });
    let props = obj_props(k, c.id, OBJ_CONNECTOR, f.atomic())?;
    put_props(a, 16, 24, 36, &props)
}

/// オブジェクトのプロパティ (番号, 値)。ないものは ENOENT、プロパティを持たないもの (encoder、framebuffer、blob ...) は EINVAL。
/// atomic のファイルには atomic のものも (Linux の drm_mode_object_get_properties: DRM_MODE_PROP_ATOMIC は atomic のときだけ)
fn obj_props(k: &Kms, id: u32, typ: u32, atomic: bool) -> Result<Vec<(u32, u64)>, i64> {
    let o = k.obj(id).ok_or(-ENOENT)?;
    let t = match o {
        Obj::Plane(_) => OBJ_PLANE,
        Obj::Crtc(_) => OBJ_CRTC,
        Obj::Enc => OBJ_ENCODER,
        Obj::Conn(_) => OBJ_CONNECTOR,
        Obj::Prop => OBJ_PROPERTY,
        Obj::Fb => OBJ_FB,
        Obj::Blob => OBJ_BLOB,
    };
    if typ != 0 && typ != t {
        return Err(-ENOENT);
    }
    let shown = |p: &&u32| atomic || k.props.iter().any(|q| q.id == **p && q.flags & P_ATOMIC == 0);
    Ok(k.props_of(o).ok_or(-EINVAL)?.iter().filter(shown).map(|&p| (p, k.value(o, p))).collect())
}

/// プロパティの番号と値を置き場へ (入るだけ)、数を cnt に
fn put_props(a: &mut [u8], ids_at: usize, vals_at: usize, cnt: usize, props: &[(u32, u64)]) -> Result<(), i64> {
    let n = props.len().min(le32(a, cnt) as usize);
    let (ids, vals): (Vec<u32>, Vec<u64>) = props[..n].iter().copied().unzip();
    copy_out(le64(a, ids_at), &bytes32(&ids))?;
    copy_out(le64(a, vals_at), &bytes64(&vals))?;
    set32(a, cnt, props.len() as u32);
    Ok(())
}

fn getproperty(k: &Kms, a: &mut [u8]) -> Result<(), i64> {
    let p = k.props.iter().find(|p| p.id == le32(a, 16)).ok_or(-ENOENT)?;
    a[24..56].fill(0);
    a[24..24 + p.name.len()].copy_from_slice(p.name.as_bytes());
    set32(a, 20, p.flags);
    let n = p.values.len().min(le32(a, 56) as usize);
    copy_out(le64(a, 0), &bytes64(&p.values[..n]))?;
    set32(a, 56, p.values.len() as u32);
    if p.flags & (P_ENUM | P_BITMASK) != 0 {
        let n = p.enums.len().min(le32(a, 60) as usize);
        let mut b = Vec::with_capacity(n * 40);
        for (v, name) in &p.enums[..n] {
            let mut e = [0u8; 40];
            e[..8].copy_from_slice(&v.to_le_bytes());
            e[8..8 + name.len()].copy_from_slice(name.as_bytes());
            b.extend_from_slice(&e);
        }
        copy_out(le64(a, 8), &b)?;
        set32(a, 60, p.enums.len() as u32);
    } else if p.flags & P_BLOB != 0 {
        set32(a, 60, 0);
    }
    Ok(())
}

/// プロパティを変える (drm_mode_obj_set_property_ioctl と、atomic のドライバの set_property_atomic: それだけの atomic の
/// コミットで。モードを変えてもよい)
fn setprop(k: &mut Kms, f: &DrmFile, obj: u32, typ: u32, prop: u32, v: u64) -> Result<(), i64> {
    if !obj_props(k, obj, typ, true)?.iter().any(|p| p.0 == prop) {
        return Err(-EINVAL);
    }
    let mut s = k.state(true);
    let conn = k.conns.iter().position(|c| c.id == obj);
    let (Some(c), DPMS) = (conn, prop) else {
        s.set(k, f, obj, prop, v)?;
        return commit(k, s, false, None);
    };
    // DPMS: On のほかは Off。とめる・映すをかえる (drm_atomic_connector_commit_dpms: crtc の ACTIVE は、どれかの connector が On か)
    let (v, old) = (if v == 0 { 0 } else { 3 }, k.st.conns[c].dpms);
    if v == old {
        return Ok(());
    }
    s.conns[c].dpms = v;
    k.st.conns[c].dpms = v;
    let id = s.conns[c].crtc;
    let Some(i) = k.crtc_at(id) else { return Ok(()) };
    s.c_in |= 1 << i;
    s.crtcs[i].active = s.conns.iter().any(|c| c.crtc == id && c.dpms == 0);
    commit(k, s, false, None).inspect_err(|_| k.st.conns[c].dpms = old)
}

fn getpropblob(k: &Kms, a: &mut [u8]) -> Result<(), i64> {
    // 写すあいだに消されてもよいように、写しを
    let data = k.blobs.get(&le32(a, 0)).ok_or(-ENOENT)?.data.to_vec();
    if le32(a, 4) as usize == data.len() {
        copy_out(le64(a, 8), &data)?;
    }
    set32(a, 4, data.len() as u32);
    Ok(())
}

/// GETFB と GETFB2 のハンドル: master か CAP_SYS_ADMIN のときだけ、このファイルの新しいハンドル (Linux と同じ。ほかは 0)。
/// 面が同じ GEM なら、同じハンドル
fn fb_handles(f: &DrmFile, fb: &Fb) -> [u32; 4] {
    let mut h = [0; 4];
    if !f.master() && !crate::cred::current().capable(crate::cred::CAP_SYS_ADMIN) {
        return h;
    }
    for i in 0..fb.planes.len() {
        let Some(g) = &fb.planes[i].0 else { continue };
        h[i] = match fb.planes[..i].iter().position(|p| p.0.as_ref().is_some_and(|o| Rc::ptr_eq(o, g))) {
            Some(j) => h[j],
            None => f.new_handle(g.clone()),
        };
    }
    h
}

fn getfb(k: &Kms, f: &DrmFile, a: &mut [u8]) -> Result<(), i64> {
    let fb = k.fbs.get(&le32(a, 0)).ok_or(-ENOENT)?;
    let (planes, cpp, _, _, depth) = format_info(fb.format).ok_or(-EINVAL)?;
    if planes > 1 {
        return Err(-EINVAL);
    }
    for (o, v) in [(4, fb.w), (8, fb.h), (12, fb.planes[0].1), (16, cpp[0] * 8), (20, depth), (24, fb_handles(f, fb)[0])] {
        set32(a, o, v);
    }
    Ok(())
}

fn getfb2(k: &Kms, f: &DrmFile, a: &mut [u8]) -> Result<(), i64> {
    let fb = k.fbs.get(&le32(a, 0)).ok_or(-ENOENT)?;
    let modifiers = k.dev.drv.kms().caps().modifiers;
    for (o, v) in [(4, fb.w), (8, fb.h), (12, fb.format), (16, if modifiers { FB_MODIFIERS } else { 0 })] {
        set32(a, o, v);
    }
    a[20..104].fill(0);
    let h = fb_handles(f, fb);
    for (i, p) in fb.planes.iter().enumerate() {
        set32(a, 20 + i * 4, h[i]);
        set32(a, 36 + i * 4, p.1);
        set32(a, 52 + i * 4, p.2);
        set64(a, 72 + i * 8, if modifiers { fb.modifier } else { 0 });
    }
    Ok(())
}

/// ADDFB (昔の形: bpp と depth から形を決めて ADDFB2 へ。drm_mode_legacy_fb_format)
fn addfb(k: &mut Kms, f: &DrmFile, a: &mut [u8]) -> Result<(), i64> {
    let format = match (le32(a, 16), le32(a, 20)) {
        (8, 8) => fourcc(b"C8  "),
        (16, 15) => fourcc(b"XR15"),
        (16, 16) => fourcc(b"RG16"),
        (24, 24) => fourcc(b"RG24"),
        (32, 24) => XRGB8888,
        (32, 30) => fourcc(b"XR30"),
        (32, 32) => ARGB8888,
        _ => return Err(-EINVAL),
    };
    let mut r = [0u8; 104];
    for (o, v) in [(4, le32(a, 4)), (8, le32(a, 8)), (12, format), (20, le32(a, 24)), (36, le32(a, 12))] {
        set32(&mut r, o, v);
    }
    addfb2(k, f, &mut r)?;
    set32(a, 0, le32(&r, 0));
    Ok(())
}

const FB_INTERLACED: u32 = 1;
const FB_MODIFIERS: u32 = 2;

/// ADDFB2 (drm_mode_fb_cmd2: fb_id、width、height、pixel_format、flags、handles[4]、pitches[4]、offsets[4]、modifier[4])
fn addfb2(k: &mut Kms, f: &DrmFile, a: &mut [u8]) -> Result<(), i64> {
    let id = new_fb(k, f, a, f.id())?;
    set32(a, 0, id);
    Ok(())
}

/// framebuffer を作る (drm_internal_framebuffer_create と framebuffer_check)
fn new_fb(k: &mut Kms, f: &DrmFile, a: &[u8], owner: u32) -> Result<u32, i64> {
    let (w, h, format, flags) = (le32(a, 4), le32(a, 8), le32(a, 12), le32(a, 16));
    let handle = |i: usize| le32(a, 20 + i * 4);
    let pitch = |i: usize| le32(a, 36 + i * 4);
    let offset = |i: usize| le32(a, 52 + i * 4);
    let modifier = |i: usize| le64(a, 72 + i * 8);
    let (min, max) = k.size;
    if flags & !(FB_INTERLACED | FB_MODIFIERS) != 0 || !(min.0..=max.0).contains(&w) || !(min.1..=max.1).contains(&h) {
        return Err(-EINVAL);
    }
    let explicit = flags & FB_MODIFIERS != 0;
    if explicit && !k.dev.drv.kms().caps().modifiers {
        return Err(-EINVAL);
    }
    let (planes, cpp, hsub, vsub, _) = format_info(format).ok_or(-EINVAL)?;
    if w == 0 || h == 0 {
        return Err(-EINVAL);
    }
    for i in 0..planes {
        let (pw, ph) = if i == 0 { (w, h) } else { (w.div_ceil(hsub), h.div_ceil(vsub)) };
        if handle(i) == 0 {
            return Err(-EINVAL);
        }
        let min_pitch = pw as u64 * cpp[i] as u64;
        if min_pitch > u32::MAX as u64 || ph as u64 * pitch(i) as u64 + offset(i) as u64 > u32::MAX as u64 {
            return Err(-ERANGE);
        }
        if (pitch(i) as u64) < min_pitch || modifier(i) != if explicit { modifier(0) } else { 0 } {
            return Err(-EINVAL);
        }
    }
    if (planes..4).any(|i| modifier(i) != 0 || explicit && (handle(i) | pitch(i) | offset(i)) != 0) {
        return Err(-EINVAL);
    }
    let id = k.new_id();
    k.seq += 1;
    let planes = (0..planes).map(|i| (f.gem(handle(i)), pitch(i), offset(i))).collect();
    let mut fb = Fb { id, owner: Cell::new(owner), seq: k.seq, w, h, format, modifier: modifier(0), explicit, planes, data: Box::new(()) };
    fb.data = k.dev.drv.kms().fb(k, &fb)?;
    k.fbs.insert(id, Rc::new(fb));
    Ok(id)
}

/// RMFB と CLOSEFB: 自分の framebuffer だけ (ほかは ENOENT)。RMFB は映していれば外す (drm_framebuffer_remove)
fn rmfb(k: &mut Kms, f: &DrmFile, id: u32, remove: bool) -> Result<(), i64> {
    let fb = k.fbs.get(&id).filter(|fb| fb.owner.get() == f.id()).ok_or(-ENOENT)?;
    if remove {
        remove_fb(k, id);
    } else {
        fb.owner.set(0);
        k.gc();
    }
    Ok(())
}

/// PAGE_FLIP (drm_mode_page_flip_ioctl と drm_atomic_helper_page_flip)
fn page_flip(k: &mut Kms, f: &DrmFile, a: &mut [u8]) -> Result<(), i64> {
    const TARGET: u32 = 4 | 8;
    let (crtc, fb_id, flags, seq, user) = (le32(a, 0), le32(a, 4), le32(a, 8), le32(a, 12), le64(a, 16));
    if flags & !(EVENT | ASYNC | TARGET) != 0 || (seq != 0 && flags & TARGET == 0) || flags & TARGET == TARGET {
        return Err(-EINVAL);
    }
    // vblank を待たずに替えられるのは、ドライバができるときだけ
    if flags & ASYNC != 0 && !k.dev.drv.kms().caps().async_flip {
        return Err(-EINVAL);
    }
    let i = k.crtc_at(crtc).ok_or(-ENOENT)?;
    // vblank を選ぶことはできない
    if flags & TARGET != 0 {
        return Err(-EINVAL);
    }
    let primary = k.crtcs[i].primary;
    let now = k.st.planes[primary].clone();
    if now.fb == 0 {
        return Err(-EBUSY);
    }
    let new = k.fbs.get(&fb_id).ok_or(-ENOENT)?;
    if !src_ok(&now.src, new) {
        return Err(-ENOSPC);
    }
    if new.format != k.fbs[&now.fb].format {
        return Err(-EINVAL);
    }
    let event = (flags & EVENT != 0).then(|| (f.events.clone(), user));
    if event.is_some() && !f.events.reserve(32) {
        return Err(-ENOMEM);
    }
    let mut s = k.state(false);
    s.tear = flags & ASYNC != 0;
    s.set_plane(k, primary, now.crtc, fb_id, now.src, now.dst);
    let r = if k.st.crtcs[i].active { commit(k, s, true, event.clone().map(|e| (i, e))) } else { Err(-EINVAL) };
    if let (Err(_), Some((e, _))) = (r, event) {
        e.cancel(32);
    }
    r
}

/// DIRTYFB: 変わった四角を画面へ (drm_mode_dirtyfb_ioctl)
fn dirtyfb(k: &mut Kms, a: &mut [u8]) -> Result<(), i64> {
    const ANNOTATE_COPY: u32 = 1;
    const FLAGS: u32 = 3;
    let (id, flags, n, clips) = (le32(a, 0), le32(a, 4) & FLAGS, le32(a, 12) as usize, le64(a, 16));
    if !k.fbs.contains_key(&id) {
        return Err(-ENOENT);
    }
    if (n == 0) != (clips == 0) || (flags & ANNOTATE_COPY != 0 && n % 2 != 0) || n > 256 {
        return Err(-EINVAL);
    }
    let mut c = vec![0u8; n * 8];
    copy_in(clips, &mut c)?;
    let v = |c: &[u8], o: usize| u16::from_le_bytes([c[o], c[o + 1]]) as u32;
    let clips: Vec<_> = c.chunks(8).map(|c| (v(c, 0), v(c, 2), v(c, 4), v(c, 6))).collect();
    k.dev.drv.kms().dirty(k, id, &clips)
}

fn create_dumb(f: &DrmFile, a: &mut [u8]) -> Result<(), i64> {
    let (h, w, bpp) = (le32(a, 0), le32(a, 4), le32(a, 8));
    if w == 0 || h == 0 || bpp == 0 || bpp > u32::MAX - 8 {
        return Err(-EINVAL);
    }
    let cpp = bpp.div_ceil(8);
    if cpp > u32::MAX / w {
        return Err(-EINVAL);
    }
    let stride = cpp * w;
    if h > u32::MAX / stride || (h * stride).checked_add(4095).is_none() {
        return Err(-EINVAL);
    }
    set32(a, 16, 0);
    set32(a, 20, 0);
    set64(a, 24, 0);
    let (gem, pitch) = f.dev.drv.dumb(f, w, h, bpp)?;
    let size = gem.size as u64;
    set32(a, 16, f.new_handle(gem));
    set32(a, 20, pitch);
    set64(a, 24, size);
    Ok(())
}

fn getplane(k: &Kms, a: &mut [u8]) -> Result<(), i64> {
    let i = k.planes.iter().position(|p| p.id == le32(a, 0)).ok_or(-ENOENT)?;
    let (p, st) = (&k.planes[i], &k.st.planes[i]);
    set32(a, 4, st.crtc);
    set32(a, 8, st.fb);
    set32(a, 12, p.crtcs);
    set32(a, 16, 0);
    if le32(a, 20) as usize >= p.formats.len() {
        copy_out(le64(a, 24), &bytes32(&p.formats))?;
    }
    set32(a, 20, p.formats.len() as u32);
    Ok(())
}

/// framebuffer の中の四角 (16.16) が入るか (drm_framebuffer_check_src_coords)
fn src_ok(src: &[u32; 4], fb: &Fb) -> bool {
    let (fw, fh) = ((fb.w as u64) << 16, (fb.h as u64) << 16);
    let [x, y, w, h] = src.map(|v| v as u64);
    w <= fw && x <= fw - w && h <= fh && y <= fh - h
}

/// crtc の中の四角が数におさまるか
fn dst_ok(d: &(i32, i32, u32, u32)) -> bool {
    let max = i32::MAX as i64;
    d.2 as i64 <= max && d.3 as i64 <= max && d.0 as i64 <= max - d.2 as i64 && d.1 as i64 <= max - d.3 as i64
}

/// SETPLANE (drm_mode_setplane と drm_atomic_helper_update_plane / disable_plane)
fn setplane(k: &mut Kms, a: &mut [u8]) -> Result<(), i64> {
    let (plane, crtc, fb) = (le32(a, 0), le32(a, 4), le32(a, 8));
    let dst = (le32(a, 16) as i32, le32(a, 20) as i32, le32(a, 24), le32(a, 28));
    let src = [le32(a, 32), le32(a, 36), le32(a, 44), le32(a, 40)];
    let i = k.planes.iter().position(|p| p.id == plane).ok_or(-ENOENT)?;
    if fb != 0 && (!k.fbs.contains_key(&fb) || k.crtc_at(crtc).is_none()) {
        return Err(-ENOENT);
    }
    place(k, i, crtc, fb, src, dst)
}

/// plane を置く (fb が 0 なら外す)
fn place(k: &mut Kms, i: usize, crtc: u32, fb: u32, src: [u32; 4], dst: (i32, i32, u32, u32)) -> Result<(), i64> {
    let mut s = k.state(true);
    if fb == 0 {
        s.set_plane(k, i, 0, 0, Default::default(), Default::default());
    } else {
        let f = &k.fbs[&fb];
        if k.planes[i].crtcs & k.crtc_at(crtc).map_or(0, |c| 1 << c) == 0 || !format_ok(k, i, f) {
            return Err(-EINVAL);
        }
        if !dst_ok(&dst) {
            return Err(-ERANGE);
        }
        if !src_ok(&src, f) {
            return Err(-ENOSPC);
        }
        s.set_plane(k, i, crtc, fb, src, dst);
    }
    commit(k, s, false, None)
}

/// MODE_CURSOR と CURSOR2 (drm_mode_cursor_common と drm_mode_cursor_universal): GEM から AR24 の framebuffer を作って
/// カーソルの plane に。GEM がなければ消す。MOVE がなければ前の位置
fn cursor_legacy(k: &mut Kms, f: &DrmFile, a: &mut [u8], v2: bool) -> Result<(), i64> {
    const BO: u32 = 1;
    const MOVE: u32 = 2;
    let flags = le32(a, 0);
    if flags == 0 || flags & !(BO | MOVE) != 0 {
        return Err(-EINVAL);
    }
    let i = k.crtc_at(le32(a, 4)).ok_or(-ENOENT)?;
    let cursor = k.crtcs[i].cursor.ok_or(-6)?;
    let (x, y, w, h, handle) = (le32(a, 8) as i32, le32(a, 12) as i32, le32(a, 16), le32(a, 20), le32(a, 24));
    let mut fb = k.st.planes[cursor].fb;
    if flags & BO != 0 {
        fb = 0;
        if handle != 0 {
            let mut r = [0u8; 104];
            for (o, v) in [(4, w), (8, h), (12, ARGB8888), (20, handle), (36, w.wrapping_mul(4))] {
                set32(&mut r, o, v);
            }
            fb = new_fb(k, f, &r, 0)?;
            // hotspot は、仮想の GPU の plane だけにある (HOTSPOT_X、HOTSPOT_Y)
            if k.dev_virt() {
                let hot = if v2 { [le32(a, 28), le32(a, 32)] } else { [0, 0] };
                k.st.planes[cursor].extra.iter_mut().zip(hot).for_each(|(e, v)| e.1 = v as i32 as i64 as u64);
            }
        }
    }
    let (cx, cy) = if flags & MOVE != 0 { (x, y) } else { k.crtcs[i].cur_pos };
    let (w, h) = k.fbs.get(&fb).map_or((0, 0), |f| (f.w, f.h));
    let r = place(k, cursor, k.crtcs[i].id, fb, [0, 0, w << 16, h << 16], (cx, cy, w, h));
    if r.is_ok() && flags & MOVE != 0 {
        k.crtcs[i].cur_pos = (x, y);
    }
    k.gc();
    r
}

// ---- atomic (drm_atomic_uapi.c、drm_atomic.c、drm_atomic_helper.c) ----

const EVENT: u32 = 1;
const ASYNC: u32 = 2;
const TEST_ONLY: u32 = 0x100;
const NONBLOCK: u32 = 0x200;
const ALLOW_MODESET: u32 = 0x400;

/// プロパティの値としてよいか (drm_property_change_valid_get)
fn value_ok(k: &Kms, p: &Prop, v: u64) -> bool {
    if p.flags & P_IMMUTABLE != 0 {
        return false;
    }
    if p.flags & P_RANGE != 0 {
        return v >= p.values[0] && v <= p.values[1];
    }
    if p.flags & P_EXT == P_SIGNED_RANGE {
        return v as i64 >= p.values[0] as i64 && v as i64 <= p.values[1] as i64;
    }
    if p.flags & P_BITMASK != 0 {
        return v & !p.values.iter().fold(0, |m, b| m | 1 << b) == 0;
    }
    if p.flags & P_ENUM != 0 {
        return p.values.contains(&v);
    }
    let o = if v <= U32_MAX { k.obj(v as u32) } else { None };
    if p.flags & P_BLOB != 0 {
        return v == 0 || matches!(o, Some(Obj::Blob));
    }
    if p.flags & P_EXT == P_OBJECT {
        return v == 0 || matches!((p.values[0] as u32, o), (OBJ_FB, Some(Obj::Fb)) | (OBJ_CRTC, Some(Obj::Crtc(_))));
    }
    false
}

/// たしかめる (drm_atomic_check_only と drm_atomic_helper_check_modeset、ドライバの check)
fn check(k: &Kms, s: &mut State) -> Result<(), i64> {
    let planes = |s: &State| (0..k.planes.len()).filter(|i| s.p_in & 1 << i != 0).collect::<Vec<_>>();
    // plane: crtc と framebuffer はいっしょに、crtc と形、四角 (drm_atomic_plane_check)
    for i in planes(s) {
        let p = &s.planes[i];
        if (p.crtc != 0) != (p.fb != 0) {
            return Err(-EINVAL);
        }
        if p.fb == 0 {
            continue;
        }
        let fb = k.fbs.get(&p.fb).ok_or(-EINVAL)?;
        if k.planes[i].crtcs & 1 << k.crtc_at(p.crtc).ok_or(-EINVAL)? == 0 || !format_ok(k, i, fb) {
            return Err(-EINVAL);
        }
        if !dst_ok(&p.dst) {
            return Err(-ERANGE);
        }
        if !src_ok(&p.src, fb) {
            return Err(-ENOSPC);
        }
    }
    let mut modeset = false;
    for i in (0..k.crtcs.len()).filter(|i| s.c_in & 1 << i != 0).collect::<Vec<_>>() {
        // ACTIVE にはモードが、モードのある crtc には connector がいる
        let (c, id) = (&s.crtcs[i], k.crtcs[i].id);
        if c.active && c.mode.is_none() {
            return Err(-EINVAL);
        }
        let conns: Vec<usize> = (0..k.conns.len()).filter(|&j| s.conns[j].crtc == id).collect();
        if c.mode.is_some() == conns.is_empty() {
            return Err(-EINVAL);
        }
        if !s.needs_modeset(k, i) {
            continue;
        }
        modeset = true;
        for j in conns {
            if k.encs[k.conns[j].enc].crtcs & 1 << i == 0 {
                return Err(-EINVAL);
            }
            if let Some(m) = &c.mode
                && !k.dev.drv.kms().mode_ok(k, j, m)
            {
                return Err(-EINVAL);
            }
        }
        // モードの変わる crtc の plane は、みなこのコミットに入る (drm_atomic_add_affected_planes)
        for j in 0..k.planes.len() {
            if k.st.planes[j].crtc == id {
                s.p_in |= 1 << j;
            }
        }
    }
    k.dev.drv.kms().check(k, s)?;
    if modeset && !s.modeset { Err(-EINVAL) } else { Ok(()) }
}

/// コミット (drm_atomic_commit と drm_atomic_nonblocking_commit): たしかめて、映して、いまの様子にする。nonblock は、前のものが
/// まだ映し終わっていなければ EBUSY、でなければ映し終わるまで待つ。event は (crtc, できごと) で、場所はもうとってある
/// (しくじったら呼ぶ側が返す)
fn commit(k: &mut Kms, s: State, nonblock: bool, event: Option<(usize, (Rc<Events>, u64))>) -> Result<(), i64> {
    let tell = event.into_iter().map(|(i, e)| (i, Tell { crtc: k.crtcs[i].id, event: Some(e), fence: None })).collect();
    commit_tell(k, s, nonblock, tell).map_err(|(e, _)| e)
}

/// tell は (crtc, 知らせるもの)。しくじったら、そのまま返す
fn commit_tell(k: &mut Kms, mut s: State, nonblock: bool, tell: Vec<(usize, Tell)>) -> Result<(), (i64, Vec<Tell>)> {
    let drv = k.dev.drv.kms();
    let slot = &k.dev.kms;
    let crtcs: Vec<usize> = (0..k.crtcs.len()).filter(|i| s.c_in & 1 << i != 0).collect();
    let back = |t: Vec<(usize, Tell)>| t.into_iter().map(|t| t.1).collect();
    if let Err(e) = check(k, &mut s) {
        return Err((e, back(tell)));
    }
    if nonblock && crtcs.iter().any(|&i| !slot.flips.get()[i].is_empty()) {
        return Err((-EBUSY, back(tell)));
    }
    // ドライバが待てなければ、前の fence をここで待つ (drm_atomic_helper_wait_for_fences)
    if !drv.fences() {
        for p in &s.planes {
            if let Some(f) = &p.fence
                && let Err(e) = f.wait()
            {
                return Err((e, back(tell)));
            }
        }
    }
    // 映す前に列に入れる (映しているあいだに flip_done が来る)
    let mut now = Vec::new();
    let mut queued = Vec::new();
    let mut tell: Vec<Option<(usize, Tell)>> = tell.into_iter().map(Some).collect();
    for &i in &crtcs {
        let t: Vec<Tell> = tell.iter_mut().filter_map(|t| t.take_if(|t| t.0 == i)).map(|t| t.1).collect();
        match drv.flips(k, &s, i) {
            0 => now.push((i, t)),
            left => {
                slot.flips.get()[i].push_back(Flip { left, tell: t });
                queued.push(i);
            }
        }
    }
    if let Err(e) = drv.commit(k, &s) {
        let mut t: Vec<Tell> = now.into_iter().flat_map(|n| n.1).collect();
        for i in queued {
            t.extend(slot.flips.get()[i].pop_back().into_iter().flat_map(|f| f.tell));
        }
        return Err((e, t));
    }
    for (i, t) in now {
        // すぐ映し終わったもの。前の flip がまだなら、そのあとで (できごとの順)
        match slot.flips.get()[i].back_mut() {
            Some(f) => f.tell.extend(t),
            None => t.into_iter().for_each(Tell::done),
        }
    }
    // DPMS は ACTIVE についていく (drm_atomic_helper_update_legacy_modeset_state)
    for j in 0..k.conns.len() {
        match k.crtc_at(s.conns[j].crtc) {
            Some(c) if s.c_in & 1 << c != 0 && s.needs_modeset(k, c) => s.conns[j].dpms = if s.crtcs[c].active { 0 } else { 3 },
            None if k.st.conns[j].crtc != 0 => s.conns[j].dpms = 3,
            _ => {}
        }
    }
    // このコミットだけのものは残さない
    s.planes.iter_mut().for_each(|p| p.fence = None);
    s.crtcs.iter_mut().for_each(|c| c.out = 0);
    (s.p_in, s.c_in, s.removing, s.tear) = (0, 0, false, false);
    k.st = s;
    k.gc();
    if !nonblock {
        crtcs.iter().for_each(|&i| slot.flips_wait(i));
    }
    Ok(())
}

/// MODE_ATOMIC (drm_mode_atomic_ioctl)
fn atomic(k: &mut Kms, f: &DrmFile, a: &mut [u8]) -> Result<(), i64> {
    const FLAGS: u32 = EVENT | ASYNC | TEST_ONLY | NONBLOCK | ALLOW_MODESET;
    let (flags, nobj) = (le32(a, 0), le32(a, 4));
    let (objs, counts, props, vals, reserved, user) = (le64(a, 8), le64(a, 16), le64(a, 24), le64(a, 32), le64(a, 40), le64(a, 48));
    if !f.atomic() {
        return Err(-EINVAL);
    }
    if flags & !FLAGS != 0 || reserved != 0 {
        return Err(-EINVAL);
    }
    if flags & ASYNC != 0 && !k.dev.drv.kms().caps().atomic_async {
        return Err(-EINVAL);
    }
    let test = flags & TEST_ONLY != 0;
    if test && flags & EVENT != 0 {
        return Err(-EINVAL);
    }
    let mut s = k.state(flags & ALLOW_MODESET != 0);
    s.tear = flags & ASYNC != 0;
    let mut at = 0u64;
    for i in 0..nobj as u64 {
        let mut b = [0u8; 4];
        copy_in(objs.wrapping_add(i * 4), &mut b)?;
        let obj = u32::from_le_bytes(b);
        copy_in(counts.wrapping_add(i * 4), &mut b)?;
        let n = u32::from_le_bytes(b);
        k.obj(obj).and_then(|o| k.props_of(o)).ok_or(-ENOENT)?;
        for _ in 0..n {
            let mut pb = [0u8; 4];
            let mut vb = [0u8; 8];
            copy_in(props.wrapping_add(at * 4), &mut pb)?;
            copy_in(vals.wrapping_add(at * 8), &mut vb)?;
            at += 1;
            s.set(k, f, obj, u32::from_le_bytes(pb), u64::from_le_bytes(vb))?;
        }
    }
    if test {
        return check(k, &mut s);
    }
    // できごとを待つのに、それを出す crtc がない
    if flags & EVENT != 0 && s.c_in == 0 {
        return Err(-EINVAL);
    }
    // できごとと OUT_FENCE_PTR を用意する (prepare_signaling)
    let mut tell: Vec<(usize, Tell)> = Vec::new();
    let mut fds = Vec::new();
    let mut r = Ok(());
    for i in (0..k.crtcs.len()).filter(|i| s.c_in & 1 << i != 0) {
        let mut t = Tell { crtc: k.crtcs[i].id, event: None, fence: None };
        if flags & EVENT != 0 {
            if !f.events.reserve(32) {
                r = Err(-ENOMEM);
                break;
            }
            t.event = Some((f.events.clone(), user));
        }
        let out = s.crtcs[i].out;
        if out != 0 {
            let p = out_fence(k, i);
            match crate::drm::sync_file_fd(Fence::Pend(p.clone())) {
                Ok(fd) => {
                    fds.push(fd);
                    t.fence = Some(p);
                    r = copy_out(out, &(fd as i32).to_le_bytes());
                }
                Err(e) => r = Err(e),
            }
        }
        tell.push((i, t));
        if r.is_err() {
            break;
        }
    }
    let r = match r {
        Ok(()) => commit_tell(k, s, flags & NONBLOCK != 0, tell),
        Err(e) => Err((e, tell.into_iter().map(|t| t.1).collect())),
    };
    let Err((e, tell)) = r else { return Ok(()) };
    tell.into_iter().for_each(Tell::cancel);
    for fd in fds {
        let _ = crate::sysfile::close(fd as u64);
    }
    Err(e)
}

/// crtc の OUT_FENCE (drm_crtc_create_fence: 流れの名前は CRTC:番号-crtc-N)
fn out_fence(k: &Kms, i: usize) -> Rc<Pend> {
    let c = &k.crtcs[i];
    let (mut ctx, seq) = c.fence.get();
    if ctx == 0 {
        ctx = crate::syncobj::new_ctx();
    }
    c.fence.set((ctx, seq + 1));
    Pend::new(k.dev.drv.version().0, format!("CRTC:{}-crtc-{}", c.id, i), ctx, seq + 1)
}
